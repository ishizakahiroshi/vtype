import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createSpeechRecognizer } from "vtype-core";
import { translate } from "../src/shared/i18n";
import { RETRY_FIRST_MS, SETUP_CLOSE_MS, createSpeechPage, socketUrl, type SocketLike, type SpeechPage } from "../src/speech/speech";
import { FakeSpeechRecognition, flush } from "./fake-chrome";

// The desktop app's speech page with the real offscreen session logic and vtype-core recognizer
// over a fake SpeechRecognition; the desktop app is a fake WebSocket.

class FakeSocket implements SocketLike {
  static all: FakeSocket[] = [];
  readyState = 0;
  readonly sent: Array<Record<string, unknown>> = [];
  onopen: ((ev: unknown) => void) | null = null;
  onmessage: ((ev: { data: unknown }) => void) | null = null;
  onclose: ((ev: unknown) => void) | null = null;
  onerror: ((ev: unknown) => void) | null = null;
  constructor(readonly url: string) {
    FakeSocket.all.push(this);
  }
  send(data: string): void {
    this.sent.push(JSON.parse(data) as Record<string, unknown>);
  }
  close(): void {
    this.readyState = 3;
  }
  open(): void {
    this.readyState = 1;
    this.onopen?.({});
  }
  receive(message: unknown): void {
    this.onmessage?.({ data: JSON.stringify(message) });
  }
  drop(): void {
    this.readyState = 3;
    this.onclose?.({});
  }
  ofType(type: string): Array<Record<string, unknown>> {
    return this.sent.filter((m) => m.type === type);
  }
  events(): Array<Record<string, unknown>> {
    return this.ofType("session").map((m) => m.event as Record<string, unknown>);
  }
}

const PAGE = "http://127.0.0.1:47200/t/synthetic-token/speech";
const HELLO = { type: "hello", nativeVersion: "0.1.0", os: "windows" };
const SAVED = { type: "consent-saved", ok: true };
const getUserMedia = vi.fn(async () => ({ getTracks: () => [{ stop: () => undefined }] }) as unknown as MediaStream);

let page: SpeechPage;
let closed = 0;

function socket(): FakeSocket {
  const s = FakeSocket.all.at(-1);
  if (s === undefined) throw new Error("no socket");
  return s;
}

function makePage(
  href = `${PAGE}?consent=1`,
  mic = "granted",
  doc: Document | null = null,
  connect = (url: string) => new FakeSocket(url),
): SpeechPage {
  return createSpeechPage({
    href,
    doc,
    // Tests still use the old URL spelling to say which flow they mean; production
    // receives this state only in the server's in-memory bootstrap.
    consented: new URL(href).searchParams.get("consent") === "1",
    language: "ja",
    connect,
    queryMicrophone: async () => mic,
    getUserMedia,
    createRecognizer: (lang, removeJapaneseSpaces) =>
      createSpeechRecognizer({
        lang,
        removeJapaneseSpaces,
        SpeechRecognition: FakeSpeechRecognition as never,
        isChromium: true,
      }),
    baseLang: () => "ja-JP",
    closeWindow: () => {
      closed += 1;
    },
  });
}

async function connected(): Promise<FakeSocket> {
  const s = socket();
  s.open();
  s.receive(HELLO);
  await flush(vi);
  return s;
}

async function started(s: FakeSocket): Promise<FakeSpeechRecognition> {
  s.receive({ type: "start" });
  await flush(vi);
  const sr = FakeSpeechRecognition.started();
  sr.fireStart();
  await flush(vi);
  return sr;
}

beforeEach(() => {
  vi.useFakeTimers();
  FakeSpeechRecognition.reset();
  getUserMedia.mockClear();
  FakeSocket.all = [];
  closed = 0;
});

afterEach(() => {
  vi.useRealTimers();
});

describe("the speech page and the desktop app", () => {
  it("opens the WebSocket next to the page, token included", () => {
    expect(socketUrl(`${PAGE}?consent=1`)).toBe("ws://127.0.0.1:47200/t/synthetic-token/ws");
    page = makePage();
    expect(socket().url).toBe("ws://127.0.0.1:47200/t/synthetic-token/ws");
  });

  it("says hello first", async () => {
    page = makePage();
    const s = socket();
    s.open();
    await flush(vi);
    expect(s.sent[0]).toMatchObject({ type: "hello", extensionVersion: "desktop-page" });
  });

  it("start -> interim and final results go out as session events, with the state", async () => {
    page = makePage();
    const s = await connected();
    const sr = await started(s);
    sr.fireResult("こんに", false);
    sr.fireResult("こんにちは", true);
    await flush(vi);
    expect(s.events()).toEqual([
      { kind: "started" },
      { kind: "interim", text: "こんに" },
      { kind: "final", text: "こんにちは" },
    ]);
    expect(s.ofType("state").at(-1)).toEqual({ type: "state", mode: "normal", recording: true });
  });

  it("the recognizer's activity goes out too, for the ripple around the desktop app's mic", async () => {
    page = makePage();
    const s = await connected();
    const sr = await started(s);
    sr.onspeechstart?.({});
    await flush(vi);
    expect(s.events()).toContainEqual({ kind: "activity", activity: "speechstart" });
    sr.fireResult("hello", true);
    await flush(vi);
    const activity = s.ofType("session").find((m) => (m.event as Record<string, unknown>).kind === "activity");
    const final = s.ofType("session").find((m) => (m.event as Record<string, unknown>).kind === "final");
    expect(activity?.recognitionId).toEqual(expect.any(Number));
    expect(activity?.recognitionId).toBe(final?.recognitionId);
  });

  it("keeps source cycle numbers when an older recognition delivers a late final", async () => {
    page = makePage();
    const s = await connected();
    const first = await started(s);
    first.fireResult("segment-a", true);
    first.fireEnd();
    await flush(vi);
    const second = FakeSpeechRecognition.started();
    second.fireStart();
    second.fireResult("segment-c", true);
    first.fireResult("segment-b", true);
    await flush(vi);

    const finals = s.ofType("session").filter((m) => (m.event as Record<string, unknown>).kind === "final");
    expect(finals.map((m) => (m.event as Record<string, unknown>).text)).toEqual([
      "segment-a", "segment-c", "segment-b",
    ]);
    expect(finals[0]!.recognitionId).toEqual(expect.any(Number));
    expect(finals[1]!.recognitionId as number).toBeGreaterThan(finals[0]!.recognitionId as number);
    expect(finals[2]!.recognitionId).toBe(finals[0]!.recognitionId);
    expect(finals.map((m) => m.isCurrent)).toEqual([true, true, false]);
  });

  it("stop ends the session with ended:user and reports not recording", async () => {
    page = makePage();
    const s = await connected();
    const sr = await started(s);
    sr.fireResult("done", true);
    await flush(vi);
    s.receive({ type: "stop" });
    await flush(vi);
    expect(s.events().at(-1)).toEqual({ kind: "ended", reason: "user" });
    expect(s.ofType("state").at(-1)).toEqual({ type: "state", mode: "normal", recording: false });
    expect(page.offscreen.sessionId).toBeNull();
  });

  it("the desktop app's replacement table is applied to what is recognised", async () => {
    page = makePage();
    const s = await connected();
    s.receive({
      type: "native-config",
      config: {
        hotkey: null,
        icon: { visible: true, x: null, y: null, hideOnFullscreen: true },
        inject: "auto",
        besideField: { enabled: false, trigger: "focus" },
        extraExtensionIds: [],
        replacements: [{ from: "ブイタイプ", to: "vtype" }],
      },
    });
    const sr = await started(s);
    sr.fireResult("ブイタイプで入力", true);
    await flush(vi);
    expect(s.events().at(-1)).toEqual({ kind: "final", text: "vtypeで入力" });
  });

  it("[Issue #5] removes the spaces between Japanese words unless the desktop app's config switches it off", async () => {
    page = makePage();
    const s = await connected();
    const config = {
      hotkey: null,
      icon: { visible: true, x: null, y: null, hideOnFullscreen: true },
      inject: "auto",
      besideField: { enabled: false, trigger: "focus" },
      extraExtensionIds: [],
      replacements: [{ from: "ブイ タイプ", to: "vtype" }],
    };
    // An older desktop app says nothing about it: on.
    s.receive({ type: "native-config", config });
    let sr = await started(s);
    sr.fireResult("ブイ タイプ で 音声 入力", false);
    sr.fireResult("ブイ タイプ で 音声 入力 する", true);
    s.receive({ type: "stop" });
    await flush(vi);
    expect(s.events().filter((e) => e.kind === "interim" || e.kind === "final")).toEqual([
      { kind: "interim", text: "vtypeで音声入力" },
      { kind: "final", text: "vtypeで音声入力する" },
    ]);

    s.receive({ type: "native-config", config: { ...config, removeJapaneseSpaces: false } });
    sr = await started(s);
    sr.fireResult("ブイ タイプ で 音声 入力", true);
    await flush(vi);
    expect(s.events().at(-1)).toEqual({ kind: "final", text: "vtype で 音声 入力" });
  });

  it("set-mode is used by the next start", async () => {
    page = makePage();
    const s = await connected();
    s.receive({ type: "set-mode", mode: "en" });
    await flush(vi);
    expect(s.ofType("state").at(-1)).toMatchObject({ mode: "en" });
    const sr = await started(s);
    expect(sr.lang).toBe("en-US");
  });

  it("ignores messages that are not the desktop app's vocabulary", async () => {
    page = makePage();
    const s = await connected();
    const before = s.sent.length;
    s.receive({ type: "session", event: { kind: "started" } });
    s.receive({ type: "start", mode: "shouting" });
    s.onmessage?.({ data: "not json" });
    await flush(vi);
    expect(s.sent.length).toBe(before);
    expect(FakeSpeechRecognition.instances.some((i) => i.startCalls > 0)).toBe(false);
  });

  it("closes a superseded launch without retrying or starting recognition", async () => {
    page = makePage(`${PAGE}?setup=1`, "prompt");
    const s = FakeSocket.all[0]!;
    s.open();
    s.onclose?.({ code: 4001 });
    await flush(vi, RETRY_FIRST_MS * 2);
    expect(closed).toBe(1);
    expect(FakeSocket.all).toHaveLength(1);
    expect(vi.getTimerCount()).toBe(0);
    expect(page.offscreen.sessionId).toBeNull();
  });

  it("a lost connection stops the recording and is retried", async () => {
    page = makePage();
    const s = await connected();
    await started(s);
    s.drop();
    await flush(vi);
    expect(page.offscreen.sessionId).toBeNull();
    expect(FakeSocket.all).toHaveLength(1);
    await flush(vi, RETRY_FIRST_MS);
    expect(FakeSocket.all).toHaveLength(2);
  });

  it("accepts a fresh start on reconnect without the old interim's late final", async () => {
    page = makePage("https://speech.example.com/speech?consent=1");
    const first = await connected();
    const old = await started(first);
    old.fireResult("仮", false);
    await flush(vi);
    first.drop();
    await flush(vi, RETRY_FIRST_MS);
    const second = await connected();
    const next = await started(second);
    old.fireResult("前回", true);
    next.fireResult("同文", true);
    next.fireEnd();
    await flush(vi);
    const again = FakeSpeechRecognition.started();
    again.fireStart();
    again.fireResult("同文", true);
    second.receive({ type: "stop" });
    await flush(vi);
    expect(second.events()).toEqual([
      { kind: "started" },
      { kind: "final", text: "同文" },
      { kind: "final", text: "同文" },
      { kind: "ended", reason: "user" },
    ]);
  });

  it("does not put the session logic here (createOffscreen owns it)", () => {
    const here = dirname(fileURLToPath(import.meta.url));
    const source = readFileSync(join(here, "..", "src", "speech", "speech.ts"), "utf8");
    expect(source).not.toMatch(/SILENT_CYCLE_LIMIT|STOP_GRACE_MS/);
  });
});

/** The real speech.html in the test's document, without its script. */
function mountPage(): void {
  document.body.innerHTML = readFileSync(
    join(dirname(fileURLToPath(import.meta.url)), "..", "src", "speech", "speech.html"),
    "utf8",
  ).replace(/<script[^>]*><\/script>/, "");
}

describe("the connection notice", () => {
  const setup = `${PAGE}?setup=1`;
  const warning = translate("speech_disconnected", "ja");
  const notice = () => document.getElementById("connection")!.textContent;

  beforeEach(mountPage);

  it("stays quiet during startup and cancels the warning on hello", async () => {
    page = makePage(setup, "prompt", document);
    expect(notice()).toBe("");
    await vi.advanceTimersByTimeAsync(5_000);
    expect(notice()).toBe("");
    const s = socket();
    s.open();
    await vi.advanceTimersByTimeAsync(4_999);
    expect(notice()).toBe("");
    s.receive(HELLO);
    expect(vi.getTimerCount()).toBe(0);
    await vi.advanceTimersByTimeAsync(10_000);
    expect(notice()).toBe("");
  });

  it.each([false, true])("warns after 10 seconds without a valid hello (open: %s)", async (open) => {
    page = makePage(setup, "prompt", document);
    const s = socket();
    if (open) {
      s.open();
      s.receive({ type: "hello" });
    }
    await vi.advanceTimersByTimeAsync(9_999);
    expect(notice()).toBe("");
    await vi.advanceTimersByTimeAsync(1);
    expect(notice()).toBe(warning);
    expect(FakeSocket.all).toHaveLength(1);
    if (!open) s.open();
    s.receive(HELLO);
    expect(notice()).toBe("");
    expect(page.step).toBe("consent");
  });

  it("reports a failed connection attempt and clears the notice on recovery", async () => {
    const connect = vi.fn((url: string) => new FakeSocket(url)).mockImplementationOnce(() => {
      throw new Error("unavailable");
    });
    page = makePage(setup, "prompt", document, connect);
    expect(notice()).toBe(warning);
    await flush(vi, RETRY_FIRST_MS);
    await connected();
    await vi.advanceTimersByTimeAsync(10_000);
    expect(notice()).toBe("");
    expect(connect).toHaveBeenCalledTimes(2);
  });

  it("reports a disconnect immediately and waits for the new socket's hello", async () => {
    page = makePage(setup, "prompt", document);
    const first = await connected();
    first.drop();
    expect(notice()).toBe(warning);
    await flush(vi, RETRY_FIRST_MS);
    const next = socket();
    next.open();
    first.open();
    first.receive(HELLO);
    expect(notice()).toBe(warning);
    next.receive(HELLO);
    expect(notice()).toBe("");
    await vi.advanceTimersByTimeAsync(10_000);
    expect(notice()).toBe("");
  });
});

describe("first run", () => {
  it("before consent a start is refused and nothing is recognised", async () => {
    page = makePage(PAGE, "prompt");
    const s = await connected();
    s.receive({ type: "start" });
    await flush(vi);
    expect(FakeSpeechRecognition.instances.some((i) => i.startCalls > 0)).toBe(false);
    expect(s.events()).toEqual([{ kind: "ended", reason: "error", code: "consent-required" }]);
    expect(page.step).toBe("consent");
  });

  it.each([false, true])("keeps autostart=%s until the current desktop app confirms it", async (autostart) => {
    mountPage();
    page = makePage(`${PAGE}?setup=1`, "prompt", document);
    const first = socket();
    const box = document.querySelector<HTMLInputElement>("#consent-autostart")!;
    const button = document.querySelector<HTMLButtonElement>("#consent-button")!;
    box.checked = autostart;
    button.click();
    button.click();
    expect(button.disabled && box.disabled).toBe(true);
    expect(document.getElementById("consent-status")?.textContent).toBe(translate("speech_consent_saving", "ja"));
    first.open();
    first.receive(SAVED);
    first.receive({ type: "hello" });
    expect(first.ofType("consent")).toEqual([]);
    expect(page.step).toBe("consent");
    first.receive(HELLO);
    first.receive(HELLO);
    await page.consent();
    const choice = [{ type: "consent", autostart }];
    expect(first.ofType("consent")).toEqual(choice);
    first.receive({ type: "consent-saved", ok: "true" });
    first.receive({ type: "start" });
    await flush(vi, SETUP_CLOSE_MS * 2);
    expect(page.offscreen.sessionId).toBeNull();
    expect(first.ofType("page-state").some((m) => m.consented)).toBe(false);
    expect(document.getElementById("ready-step")?.hidden).toBe(true);
    expect(closed).toBe(0);

    first.drop();
    await flush(vi, RETRY_FIRST_MS);
    const next = await connected();
    expect(next.ofType("consent")).toEqual(choice);
    first.open(); // A queued event from the old socket must not complete the new request.
    first.receive(SAVED);
    expect(page.step).toBe("consent");
    next.receive(SAVED);
    next.receive(SAVED);
    await page.consent();
    expect(next.ofType("consent")).toEqual(choice);
    expect(next.ofType("page-state").at(-1)).toMatchObject({ consented: true, micGranted: false });
    expect(page.step).toBe("ready");
    await flush(vi, SETUP_CLOSE_MS);
    expect(closed).toBe(1);
    expect(getUserMedia).not.toHaveBeenCalled();
  });

  it("lets the user retry a failed save or a lost reply without changing the choice", async () => {
    mountPage();
    page = makePage(`${PAGE}?setup=1`, "granted", document);
    const s = await connected();
    const box = document.querySelector<HTMLInputElement>("#consent-autostart")!;
    const button = document.querySelector<HTMLButtonElement>("#consent-button")!;
    s.receive(SAVED);
    box.checked = false;
    button.click();
    s.receive({ type: "consent-saved", ok: false });
    s.receive(SAVED);
    expect(box.disabled).toBe(false);
    for (let attempts = 1; attempts <= 2; attempts++) {
      await flush(vi, 15_000);
      expect(s.ofType("consent")).toHaveLength(attempts);
      expect(page.step).toBe("consent");
      expect(closed).toBe(0);
      expect(box.checked).toBe(false);
      expect(button.disabled).toBe(false);
      expect(document.getElementById("consent-status")?.textContent).toBe(translate("speech_consent_retry", "ja"));
      button.click();
      button.click();
    }
    expect(s.ofType("consent").map((m) => m.autostart)).toEqual([false, false, false]);
    s.receive({ type: "consent-saved", ok: false }); // One of the two outstanding writes failed.
    expect(box.disabled).toBe(true);
    s.receive(SAVED);
    expect(page.step).toBe("ready");
  });

  it("does not trust a consent query parameter or a reply to a failed send", async () => {
    const base = "http://127.0.0.1:1/b/synthetic/";
    page = createSpeechPage({
      href: base + "speech?setup=1&consent=1",
      sessionKey: "synthetic-key",
      doc: null,
      connect: (url) => new FakeSocket(url),
      queryMicrophone: () => new Promise<string>(() => undefined),
      getUserMedia,
      closeWindow: () => { closed += 1; },
      createRecognizer: () => ({ on: () => () => undefined, getRecognitionId: () => 0 }) as never,
    });
    const s = await connected();
    vi.spyOn(s, "send").mockImplementationOnce(() => { throw new Error("closed"); });
    await page.consent();
    s.receive(SAVED);
    expect(page.step).toBe("consent");
    s.drop();
    await flush(vi, RETRY_FIRST_MS);
    const next = await connected();
    expect(next.url).toBe("ws://127.0.0.1:1/b/synthetic/ws?session=synthetic-key");
    expect(next.ofType("consent")).toEqual([{ type: "consent", autostart: true }]);
    next.receive(SAVED);
    await flush(vi, SETUP_CLOSE_MS);
    expect(closed).toBe(1); // Setup does not need to wait for the microphone query.
    expect(next.ofType("page-state")).toEqual([]);
  });

  it("a window that stays waits for the save, then for a microphone click", async () => {
    mountPage();
    page = makePage(`${PAGE}?stay=1`, "prompt", document);
    const s = await connected();
    expect(document.getElementById("consent-lead")?.textContent).toContain("Google へ送られ");
    expect(document.getElementById("consent-step")?.hidden).toBe(false);
    document.getElementById("consent-button")?.click();
    await flush(vi);
    // Starting at sign-in is ticked unless the user unticks it.
    expect(s.ofType("consent")).toEqual([{ type: "consent", autostart: true }]);
    expect(page.step).toBe("consent");
    await page.requestMicrophone();
    s.receive(SAVED);
    await flush(vi);
    expect(page.step).toBe("microphone");
    s.receive({ type: "start" });
    expect(page.offscreen.sessionId).toBeNull();
    expect(getUserMedia).not.toHaveBeenCalled();
    document.getElementById("microphone-button")?.click();
    await flush(vi, SETUP_CLOSE_MS);
    expect(getUserMedia).toHaveBeenCalledOnce();
    expect(closed).toBe(0);
    expect(s.ofType("page-state").at(-1)).toEqual({ type: "page-state", consented: true, micGranted: true });
    expect(page.step).toBe("ready");
    expect(document.getElementById("ready-step")?.hidden).toBe(false);
    expect(document.getElementById("consent-step")?.hidden).toBe(true);
    s.drop();
    await flush(vi, RETRY_FIRST_MS);
    expect((await connected()).ofType("consent")).toEqual([]);
    expect(getUserMedia).toHaveBeenCalledOnce();
  });

  it("the consent step asks to start vtype at sign-in, ticked, and an unticked box goes with consent", async () => {
    mountPage();
    page = makePage(`${PAGE}?setup=1`, "prompt", document);
    const s = await connected();
    const box = document.getElementById("consent-autostart") as HTMLInputElement;
    expect(box.checked).toBe(true);
    expect(document.getElementById("consent-autostart-label")?.textContent).toBe(translate("settings_autostart", "ja"));
    box.checked = false;
    document.getElementById("consent-button")?.click();
    await flush(vi);
    expect(s.ofType("consent")).toEqual([{ type: "consent", autostart: false }]);
  });

  it("without the page's box (no document), consent says to start at sign-in", async () => {
    page = makePage(`${PAGE}?setup=1`, "prompt");
    const s = await connected();
    await page.consent();
    expect(s.ofType("consent")).toEqual([{ type: "consent", autostart: true }]);
  });

  it("with consent in the URL and the microphone granted, the page is ready at once", async () => {
    page = makePage();
    const s = await connected();
    expect(page.step).toBe("ready");
    expect(s.ofType("page-state").at(-1)).toEqual({ type: "page-state", consented: true, micGranted: true });
    expect(s.ofType("consent")).toHaveLength(0);
  });
});

describe("the window", () => {
  it("an off-screen page missing consent only closes for the visible setup", async () => {
    page = makePage(PAGE, "prompt");
    await page.consent();
    const s = await connected();
    await flush(vi, 500);
    expect(s.ofType("consent")).toEqual([]);
    expect(s.ofType("page-state").at(-1)).toMatchObject({ consented: false });
    expect(closed).toBe(1);
  });

  it("the first-run window closes only after the desktop app saved consent", async () => {
    page = makePage(`${PAGE}?setup=1`, "prompt");
    const s = await connected();
    await page.consent();
    await flush(vi, SETUP_CLOSE_MS);
    expect(page.step).toBe("consent");
    expect(closed).toBe(0);
    s.receive(SAVED);
    expect(page.step).toBe("ready");
    expect(closed).toBe(0);
    await flush(vi, SETUP_CLOSE_MS);
    expect(closed).toBe(1);
  });

  it("the first-run window stays while the user has not agreed", async () => {
    page = makePage(`${PAGE}?setup=1`, "prompt");
    await connected();
    await flush(vi, SETUP_CLOSE_MS * 2);
    expect(closed).toBe(0);
  });

  it("an off-screen page that lost the microphone closes itself so it can come back on screen", async () => {
    page = makePage(`${PAGE}?consent=1`, "prompt");
    const s = await connected();
    expect(s.ofType("page-state").at(-1)).toEqual({ type: "page-state", consented: true, micGranted: false });
    await flush(vi, 500);
    expect(closed).toBe(1);
  });

  it("a window that stays never closes itself, even without the microphone", async () => {
    page = makePage(`${PAGE}?consent=1&stay=1`, "prompt");
    await connected();
    await flush(vi, SETUP_CLOSE_MS * 2);
    expect(page.step).toBe("microphone");
    expect(closed).toBe(0);
  });

  it("an off-screen page that is ready stays", async () => {
    page = makePage();
    await connected();
    await flush(vi, SETUP_CLOSE_MS * 2);
    expect(closed).toBe(0);
  });

  it("reports the page state only once the microphone was read", async () => {
    let answer: (state: string) => void = () => undefined;
    page = createSpeechPage({
      href: `${PAGE}?consent=1`,
      consented: true,
      doc: null,
      connect: (url) => new FakeSocket(url),
      queryMicrophone: () => new Promise((resolve) => (answer = resolve)),
      closeWindow: () => undefined,
      createRecognizer: (lang) =>
        createSpeechRecognizer({ lang, SpeechRecognition: FakeSpeechRecognition as never, isChromium: true }),
    });
    const s = await connected();
    expect(s.ofType("page-state")).toEqual([]);
    answer("granted");
    await flush(vi);
    expect(s.ofType("page-state")).toEqual([{ type: "page-state", consented: true, micGranted: true }]);
  });

  function pageWithWindow(href: string): EventTarget {
    const win = new EventTarget();
    page = createSpeechPage({
      href,
      consented: new URL(href).searchParams.get("consent") === "1",
      doc: null,
      win,
      connect: (url) => new FakeSocket(url),
      queryMicrophone: async () => "granted",
      closeWindow: () => undefined,
      createRecognizer: (lang) =>
        createSpeechRecognizer({ lang, SpeechRecognition: FakeSpeechRecognition as never, isChromium: true }),
    });
    return win;
  }

  it("a click on the off-screen window's taskbar button asks for the settings", async () => {
    const win = pageWithWindow(`${PAGE}?consent=1`);
    const s = await connected();
    // Chrome may focus the window when it starts it: that is not the user.
    win.dispatchEvent(new Event("focus"));
    expect(s.ofType("open-settings")).toEqual([]);
    win.dispatchEvent(new Event("blur"));
    win.dispatchEvent(new Event("focus"));
    expect(s.ofType("open-settings")).toEqual([{ type: "open-settings" }]);
  });

  it("the on-screen windows do not open the settings when focused", async () => {
    for (const href of [`${PAGE}?setup=1`, `${PAGE}?consent=1&stay=1`]) {
      FakeSocket.all = [];
      const win = pageWithWindow(href);
      const s = await connected();
      win.dispatchEvent(new Event("blur"));
      win.dispatchEvent(new Event("focus"));
      expect(s.ofType("open-settings")).toEqual([]);
    }
  });

  it("an off-screen window without a taskbar button does not open the settings when it gets the focus", async () => {
    // Windows takes the button away, and hands this window the focus when the one in front closes.
    const win = pageWithWindow(`${PAGE}?consent=1&taskbar=0`);
    const s = await connected();
    win.dispatchEvent(new Event("blur"));
    win.dispatchEvent(new Event("focus"));
    expect(s.ofType("open-settings")).toEqual([]);
  });
});
