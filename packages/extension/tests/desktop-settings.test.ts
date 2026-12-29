// The desktop app's settings page (standalone plan C5): reads and writes the desktop app's config
// through `api/config` next to the page.

import { readFileSync } from "node:fs";
import { join } from "node:path";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { apiUrl, initSettingsPage, templateFromHref } from "../src/desktop-settings/settings";
import { translate } from "../src/shared/i18n";

const PAGE = "http://127.0.0.1:47213/t/0123456789abcdef0123456789abcdef/settings";
const API = "http://127.0.0.1:47213/t/0123456789abcdef0123456789abcdef/api/config";
const ABOUT_API = "http://127.0.0.1:47213/t/0123456789abcdef0123456789abcdef/api/about";
const OPEN_API = "http://127.0.0.1:47213/t/0123456789abcdef0123456789abcdef/api/open";
const AUTOSTART_API = "http://127.0.0.1:47213/t/0123456789abcdef0123456789abcdef/api/autostart";

const CONFIG = {
  hotkey: null,
  icon: { visible: true, x: 10, y: 20, hideOnFullscreen: true },
  inject: "auto",
  besideField: { enabled: false, trigger: "focus" },
  extraExtensionIds: [],
  inputMode: "normal",
  replacements: [{ from: "ぶいたいぷ", to: "vtype" }],
};

type Call = { url: string; method: string; body: unknown };

type Autostart = { enabled: boolean; canChange: boolean };

/**
 * A desktop app that stores what it is sent and answers with it (or fails). "About vtype" is
 * answered aside: its version, and the links it was asked to open in `opened`, not in `calls`.
 * So is starting at sign-in: `os.autostart` is the OS's state, and what the page asked to switch
 * (answered or not) is in `switched`. A locked one (`canChange: false`, the Store build) stays.
 */
function fakeApp(initial: unknown = CONFIG, startup: Autostart = { enabled: true, canChange: true }) {
  let stored: unknown = structuredClone(initial);
  const calls: Call[] = [];
  const opened: unknown[] = [];
  const switched: unknown[] = [];
  const sessionHeaders: Array<string | undefined> = [];
  const configValidators: Array<{ method: string; ifMatch: string | undefined }> = [];
  const os = { autostart: { ...startup } };
  let failing = false;
  let failureStatus = 500;
  let autostartFailing = false;
  let revision = 1;
  let sendEtags = true;
  const nextConfigFailures: number[] = [];
  const reply = (ok: boolean, value: unknown, status = ok ? 200 : failureStatus) => ({
    ok,
    status,
    headers: (() => {
      const etag = `\"${revision}\"`;
      return { get: (name: string) => sendEtags && name.toLowerCase() === "etag" ? etag : null };
    })(),
    json: async () => structuredClone(value),
  });
  const fetch = async (url: string, init?: { method?: string; headers?: Record<string, string>; body?: string }) => {
    sessionHeaders.push(init?.headers?.["X-Vtype-Session"]);
    const method = init?.method ?? "GET";
    const body = init?.body === undefined ? undefined : (JSON.parse(init.body) as unknown);
    if (url === ABOUT_API) return reply(!failing, { version: "9.8.7" });
    if (url === OPEN_API) {
      if (!failing) opened.push(body);
      return reply(!failing, {});
    }
    if (url === AUTOSTART_API) {
      if (method === "POST") switched.push(body);
      if (failing || autostartFailing) return reply(false, {});
      if (method === "POST" && os.autostart.canChange) os.autostart.enabled = (body as Autostart).enabled;
      return reply(true, { ...os.autostart });
    }
    calls.push({ url, method, body });
    configValidators.push({ method, ifMatch: init?.headers?.["If-Match"] });
    if (failing) return reply(false, {});
    if (method === "POST") {
      const status = nextConfigFailures.shift();
      if (status !== undefined) return reply(false, {}, status);
      if (init?.headers?.["If-Match"] !== undefined && init.headers["If-Match"] !== `\"${revision}\"`) {
        return reply(false, {}, 412);
      }
      stored = body;
      revision += 1;
    }
    return reply(true, stored);
  };
  return {
    fetch,
    calls,
    opened,
    switched,
    sessionHeaders,
    configValidators,
    os,
    /** The desktop app changes its settings itself (the mic's menu, the tray). */
    changeElsewhere: (part: object) => {
      stored = { ...(stored as object), ...part };
      revision += 1;
    },
    fail: (enabled = true, status = 500) => {
      failing = enabled;
      failureStatus = status;
    },
    failNextConfigPost: (status = 500) => {
      nextConfigFailures.push(status);
    },
    withoutEtags: () => {
      sendEtags = false;
    },
    failAutostart: () => {
      autostartFailing = true;
    },
  };
}

function settingsBody(): string {
  const html = readFileSync(join(__dirname, "..", "src", "desktop-settings", "settings.html"), "utf8");
  return html.slice(html.indexOf("<body>") + 6, html.indexOf("<script"));
}

function mount(): void {
  document.body.innerHTML = settingsBody();
}

/** Another settings window's document. */
function secondWindow(): Document {
  const doc = document.implementation.createHTMLDocument("");
  doc.body.innerHTML = settingsBody();
  return doc;
}

function isolatedWindowDocument(): { doc: Document; win: EventTarget } {
  const doc = secondWindow();
  const win = new EventTarget();
  Object.defineProperty(doc, "defaultView", { configurable: true, value: win });
  return { doc, win };
}

type Listener = (event: { data: unknown }) => void;

/** BroadcastChannel as settings windows see it: a message reaches every other window, later. */
function channels() {
  const all: Listener[][] = [];
  return () => {
    const mine: Listener[] = [];
    all.push(mine);
    return {
      postMessage(message: unknown) {
        const data = structuredClone(message);
        for (const other of all) if (other !== mine) for (const l of other) setTimeout(() => l({ data }), 0);
      },
      addEventListener(_type: "message", listener: Listener) {
        mine.push(listener);
      },
    };
  };
}

const $ = <T extends HTMLElement>(id: string): T => document.getElementById(id) as T;
const flush = () => new Promise((r) => setTimeout(r, 0));
/** What the page saved, in order (each save reads the config as it is now first). */
const posts = (app: { calls: Call[] }) => app.calls.filter((c) => c.method === "POST");

/** Pause before the app processes a write, without relying on timing or a real OS. */
function holdPost(app: ReturnType<typeof fakeApp>, endpoint = API, nth = 1) {
  let arrived!: () => void;
  let release!: () => void;
  const started = new Promise<void>((resolve) => { arrived = resolve; });
  const gate = new Promise<void>((resolve) => { release = resolve; });
  const fetch: typeof app.fetch = async (url, init) => {
    if (url === endpoint && init?.method === "POST" && --nth === 0) {
      arrived();
      await gate;
    }
    return app.fetch(url, init);
  };
  return { fetch, started, release };
}

function templateAction(index: number, action: string, doc = document): void {
  const row = doc.querySelectorAll("#tpl-list li")[index]!;
  [...row.querySelectorAll("button")].find((b) => b.textContent === translate(action, "en"))!.click();
}

const editor = (doc = document) => doc.querySelector<HTMLTextAreaElement>("#tpl-list .tpl-edit")!;

beforeEach(mount);

describe("settings layout and save feedback", () => {
  function luminance(hex: string): number {
    const digits = hex.length === 4 ? hex.slice(1).replace(/./g, "$&$&") : hex.slice(1);
    const channel = (at: number) => {
      const c = Number.parseInt(digits.slice(at, at + 2), 16) / 255;
      return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
    };
    return 0.2126 * channel(0) + 0.7152 * channel(2) + 0.0722 * channel(4);
  }

  it.each([false, true])("lets fields shrink and keeps status text visible at 4.5:1 (dark: %s)", (dark) => {
    const html = readFileSync(join(__dirname, "..", "src", "desktop-settings", "settings.html"), "utf8");
    const style = document.createElement("style");
    style.textContent = /<style>([\s\S]+)<\/style>/.exec(html)![1]!
      .replace("(prefers-color-scheme: dark)", dark ? "all" : "not all");
    document.head.append(style);
    try {
      const css = (element: Element) => getComputedStyle(element);
      expect(css($("nc-form").querySelector("fieldset")!).minInlineSize).toBe("0");
      expect(css($("nc-inject")).maxWidth).toBe("100%");
      expect(css($("nc-hotkey")).boxSizing).toBe("border-box");
      expect(css($("tpl-add").parentElement!).flexWrap).toBe("wrap");
      expect(css($("tpl-list")).paddingLeft).toBe("4ch");
      const status = $("status");
      expect($("nc-save").getAttribute("aria-describedby")).toBe(status.id);
      expect(status.getAttribute("role")).toBe("status");
      expect(css(status).position).toBe("sticky");
      const background = luminance(css(document.body).backgroundColor);
      for (const name of ["ok", "err"]) {
        status.className = name;
        const text = luminance(css(status).color);
        expect((Math.max(text, background) + 0.05) / (Math.min(text, background) + 0.05)).toBeGreaterThanOrEqual(4.5);
      }
    } finally {
      style.remove();
    }
  });
});

describe("apiUrl", () => {
  it("sits next to the page, under the same token", () => {
    expect(apiUrl(PAGE)).toBe(API);
    expect(apiUrl(`${PAGE}?x=1#y`)).toBe(API);
  });
});

describe("the desktop settings page credentials", () => {
  it("sends the in-memory session key on every API request", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en", sessionKey: "session-key" }).loaded;
    expect(app.sessionHeaders.length).toBeGreaterThan(0);
    expect(app.sessionHeaders.every((key) => key === "session-key")).toBe(true);
  });

  it("uses the GET ETag for each config POST and keeps the session key", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en", sessionKey: "session-key" }).loaded;
    const kana = $<HTMLInputElement>("mode-kana");
    kana.checked = true;
    kana.dispatchEvent(new Event("change"));
    await flush();
    expect(app.configValidators).toEqual([
      { method: "GET", ifMatch: undefined },
      { method: "GET", ifMatch: undefined },
      { method: "POST", ifMatch: '"1"' },
    ]);
    expect(app.sessionHeaders.every((key) => key === "session-key")).toBe(true);
  });

  it("ignores a settings-window draft that does not carry this start's channel key", async () => {
    const app = fakeApp();
    const channel = channels();
    const ch1 = channel();
    const second = secondWindow();
    let openedId = "";
    ch1.addEventListener("message", (e: any) => {
      if (e.data?.type === "opened") openedId = e.data.id;
    });
    await initSettingsPage({ doc: second, href: PAGE, fetch: app.fetch, language: "en", channel: channel(), openedAt: 2, channelKey: "right-key" }).loaded;
    await flush();
    ch1.postMessage({ type: "draft", to: openedId, key: "wrong-key", draft: { native: { "nc-hotkey": "Ctrl+Shift+F9" } } });
    ch1.postMessage({ type: "draft", to: openedId, key: "right-key", draft: { native: { "nc-hotkey": "Ctrl+Alt+F9" } } });
    await flush();
    expect((second.getElementById("nc-hotkey") as HTMLInputElement).value).toBe("Ctrl+Alt+F9");
  });
});

describe("the desktop settings page", () => {
  it("shows the desktop app's settings", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    expect(app.calls).toEqual([{ url: API, method: "GET", body: undefined }]);
    expect($<HTMLInputElement>("mode-normal").checked).toBe(true);
    expect($<HTMLTextAreaElement>("repl-text").value).toBe("ぶいたいぷ => vtype");
    expect($<HTMLInputElement>("nc-icon-visible").checked).toBe(true);
    expect($<HTMLSelectElement>("nc-inject").value).toBe("auto");
    expect($("title").textContent).toBe(translate("optionsTitle", "en"));
    expect(document.title).toBe(translate("optionsTitle", "en"));
  });

  it("[Issue #5] ticks Japanese spaces for a config without the setting, and saves it switched off at once", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "ja" }).loaded;
    const box = $<HTMLInputElement>("ja-spaces");
    expect(box.checked).toBe(true);
    expect($("ja-spaces-label").textContent).toBe(translate("optionsJaSpacesLabel", "ja"));
    box.checked = false;
    box.dispatchEvent(new Event("change"));
    await flush();
    expect(posts(app)[0]).toMatchObject({ url: API, method: "POST", body: { ...CONFIG, removeJapaneseSpaces: false } });
    expect($("status").textContent).toBe(translate("optionsSaved", "ja"));
  });

  it("[Issue #5] shows Japanese spaces switched off as the desktop app has it", async () => {
    const app = fakeApp({ ...CONFIG, removeJapaneseSpaces: false });
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    expect($<HTMLInputElement>("ja-spaces").checked).toBe(false);
  });

  it("saves the input mode when a mode is chosen", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    const kana = $<HTMLInputElement>("mode-kana");
    kana.checked = true;
    kana.dispatchEvent(new Event("change"));
    await flush();
    expect(posts(app)[0]).toMatchObject({ url: API, method: "POST", body: { ...CONFIG, inputMode: "kana" } });
    expect($("status").textContent).toBe(translate("optionsSaved", "en"));
  });

  it.each([200, 412, 500])("saves a return to the original choices during a delayed %i", async (status) => {
    const app = fakeApp({ ...CONFIG, terminalNewlines: "block" });
    const hold = holdPost(app);
    await initSettingsPage({ href: PAGE, fetch: hold.fetch }).loaded;
    const form = $("nc-form");
    const choices = Object.entries({
      "nc-hotkey": "Ctrl+Alt+V", "nc-terminal-newlines": "allow", "nc-inject": "paste",
      "nc-send-key": "ctrl-enter", "nc-silence-stop": "8", "nc-beside-trigger": "hover",
    }).map(([id, value]) => {
      const field = $<HTMLInputElement | HTMLSelectElement>(id);
      return { field, value, original: field.value };
    });
    const boxes = ["nc-icon-visible", "nc-icon-fullscreen", "nc-beside", "nc-beside-chrome", "nc-autostart"];
    const toggle = () => boxes.forEach((id) => {
      const box = $<HTMLInputElement>(id);
      box.checked = !box.checked;
    });
    for (const { field, value } of choices) field.value = value;
    toggle();
    form.dispatchEvent(new Event("submit", { cancelable: true }));
    await hold.started;
    for (const { field, original } of choices) field.value = original;
    toggle();
    form.dispatchEvent(new Event("submit", { cancelable: true }));
    if (status === 412) app.changeElsewhere({ icon: { ...CONFIG.icon, scale: 137, x: 72 } });
    if (status === 500) app.failNextConfigPost();
    hold.release();
    await flush();
    const writes = posts(app);
    expect(writes).toHaveLength(status === 412 ? 3 : 2);
    expect(writes[0]!.body).toMatchObject({ terminalNewlines: "allow", inject: "paste" });
    expect(writes.at(-1)!.body).toMatchObject({
      ...CONFIG, terminalNewlines: "block", sendKey: "enter", silenceStopSec: 3,
      besideField: { ...CONFIG.besideField, inChrome: true },
      icon: status === 412 ? { ...CONFIG.icon, scale: 137, x: 72 } : CONFIG.icon,
    });
    expect($<HTMLSelectElement>("nc-terminal-newlines").value).toBe("block");
    expect(app.os.autostart.enabled).toBe(true);
    expect($("status").className).toBe(status === 500 ? "err" : "ok");
  });

  it("reports a failed final save and shows what is still in effect", async () => {
    const app = fakeApp();
    const hold = holdPost(app, API, 2);
    await initSettingsPage({ href: PAGE, fetch: hold.fetch }).loaded;
    const select = $<HTMLSelectElement>("nc-terminal-newlines");
    for (const value of ["allow", "block"]) {
      select.value = value;
      $("nc-form").dispatchEvent(new Event("submit", { cancelable: true }));
    }
    await hold.started;
    expect(select.value).toBe("block");
    expect($("status").className).not.toBe("ok");
    app.failNextConfigPost();
    hold.release();
    await flush();
    expect(posts(app)[1]!.body).toMatchObject({ terminalNewlines: "block" });
    expect(select.value).toBe("allow");
    expect($("status").className).toBe("err");
  });

  it("waits for sign-in and keeps its failure visible through a queued success", async () => {
    const app = fakeApp();
    const hold = holdPost(app, AUTOSTART_API);
    await initSettingsPage({ href: PAGE, fetch: hold.fetch, language: "en" }).loaded;
    $<HTMLInputElement>("nc-autostart").checked = false;
    $("nc-form").dispatchEvent(new Event("submit", { cancelable: true }));
    await hold.started;
    expect($("status").className).not.toBe("ok");
    $("ja-spaces").click();
    app.failAutostart();
    hold.release();
    await flush();
    expect($("status").textContent).toBe(translate("settings_autostartFailed", "en"));
    expect($("status").className).toBe("err");
    expect(posts(app).at(-1)!.body).toMatchObject({ removeJapaneseSpaces: false });
  });

  it("keeps mode, Japanese spaces and mic size when all three change before a save returns", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch }).loaded;
    const kana = $<HTMLInputElement>("mode-kana");
    const spaces = $<HTMLInputElement>("ja-spaces");
    const size = $<HTMLInputElement>("nc-icon-scale");
    kana.checked = true;
    kana.dispatchEvent(new Event("change"));
    spaces.checked = false;
    spaces.dispatchEvent(new Event("change"));
    size.value = "175";
    size.dispatchEvent(new Event("change"));
    await flush();
    expect(posts(app).at(-1)!.body).toMatchObject({
      inputMode: "kana", removeJapaneseSpaces: false, icon: { scale: 175 },
    });
    expect([kana.checked, spaces.checked, size.value]).toEqual([true, false, "175"]);
  });

  it("does not overwrite a tray change if the fresh config cannot be read, and can save again", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch }).loaded;
    app.changeElsewhere({ icon: { ...CONFIG.icon, scale: 175 } });
    app.fail();
    const kana = $<HTMLInputElement>("mode-kana");
    kana.checked = true;
    kana.dispatchEvent(new Event("change"));
    await flush();
    expect(posts(app)).toHaveLength(0);
    expect($("status").className).toBe("err");
    app.fail(false);
    kana.checked = true;
    kana.dispatchEvent(new Event("change"));
    await flush();
    expect(posts(app).at(-1)!.body).toMatchObject({ inputMode: "kana", icon: { scale: 175 } });
  });

  it("saves the form as submitted and keeps typing that starts before the reply", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch }).loaded;
    const hotkey = $<HTMLInputElement>("nc-hotkey");
    hotkey.value = "Ctrl+Alt+V";
    $("nc-form").dispatchEvent(new Event("submit", { cancelable: true }));
    hotkey.value = "Ctrl+Alt+B";
    await flush();
    expect(posts(app).at(-1)!.body).toMatchObject({ hotkey: "Ctrl+Alt+V" });
    expect(hotkey.value).toBe("Ctrl+Alt+B");
  });

  it("does not flash an earlier mode or size while the latest choice is still being saved", async () => {
    const app = fakeApp();
    let release!: () => void;
    const blocked = new Promise<void>((resolve) => { release = resolve; });
    const fetch: typeof app.fetch = async (url, init) => {
      if (init?.method === "POST" && posts(app).length === 1) await blocked;
      return app.fetch(url, init);
    };
    const doc = secondWindow();
    await initSettingsPage({ doc, href: PAGE, fetch }).loaded;
    const en = doc.querySelector<HTMLInputElement>("#mode-en")!;
    const kana = doc.querySelector<HTMLInputElement>("#mode-kana")!;
    const number = doc.querySelector<HTMLInputElement>("#nc-icon-scale")!;
    kana.checked = true;
    kana.dispatchEvent(new Event("change"));
    en.checked = true;
    en.dispatchEvent(new Event("change"));
    number.value = "175";
    number.dispatchEvent(new Event("change"));
    await flush();
    try {
      expect(posts(app)).toHaveLength(1);
      expect([en.checked, number.value]).toEqual([true, "175"]);
    } finally {
      release();
      await flush();
    }
    expect(posts(app).at(-1)!.body).toMatchObject({ inputMode: "en", icon: { scale: 175 } });
  });

  it("re-reads once after a tray change between GET and POST, then reapplies the local setting", async () => {
    const app = fakeApp();
    let configGets = 0;
    const fetch: typeof app.fetch = async (url, init) => {
      const response = await app.fetch(url, init);
      if (url === API && (init?.method ?? "GET") === "GET" && ++configGets === 2) {
        // This happens after the page got its validator but before its POST.
        app.changeElsewhere({ icon: { ...CONFIG.icon, scale: 175, visible: false } });
      }
      return response;
    };
    await initSettingsPage({ href: PAGE, fetch }).loaded;
    const kana = $<HTMLInputElement>("mode-kana");
    kana.checked = true;
    kana.dispatchEvent(new Event("change"));
    for (let i = 0; i < 5; i++) await flush();
    expect(app.configValidators.filter((r) => r.method === "POST").map((r) => r.ifMatch)).toEqual(['"1"', '"2"']);
    expect(app.calls.filter((c) => c.method === "POST")).toHaveLength(2);
    expect(app.calls.at(-1)!.body).toMatchObject({ inputMode: "kana", icon: { scale: 175, visible: false } });
    expect($<HTMLInputElement>("nc-icon-visible").checked).toBe(false);
  });

  it("does not roll back tray icon settings when the form submits an unrelated field", async () => {
    const app = fakeApp();
    let configGets = 0;
    const fetch: typeof app.fetch = async (url, init) => {
      const response = await app.fetch(url, init);
      if (url === API && (init?.method ?? "GET") === "GET" && ++configGets === 2) {
        app.changeElsewhere({ icon: { ...CONFIG.icon, scale: 175, visible: false, hideOnFullscreen: false } });
      }
      return response;
    };
    await initSettingsPage({ href: PAGE, fetch }).loaded;
    $<HTMLInputElement>("nc-hotkey").value = "Ctrl+Alt+V";
    $("nc-form").dispatchEvent(new Event("submit", { cancelable: true }));
    for (let i = 0; i < 5; i++) await flush();
    expect(app.calls.filter((c) => c.method === "POST")).toHaveLength(2);
    expect(app.calls.at(-1)!.body).toMatchObject({
      hotkey: "Ctrl+Alt+V",
      icon: { scale: 175, visible: false, hideOnFullscreen: false },
    });
    expect($<HTMLInputElement>("nc-icon-visible").checked).toBe(false);
    expect($<HTMLInputElement>("nc-icon-fullscreen").checked).toBe(false);
  });

  it("retries a 412 only once, and reports a later conflict without saving", async () => {
    const app = fakeApp();
    let configGets = 0;
    const fetch: typeof app.fetch = async (url, init) => {
      const response = await app.fetch(url, init);
      if (url === API && (init?.method ?? "GET") === "GET" && ++configGets > 1) {
        app.changeElsewhere({ icon: { ...CONFIG.icon, scale: 125 + configGets } });
      }
      return response;
    };
    await initSettingsPage({ href: PAGE, fetch, language: "en" }).loaded;
    const kana = $<HTMLInputElement>("mode-kana");
    kana.checked = true;
    kana.dispatchEvent(new Event("change"));
    for (let i = 0; i < 5; i++) await flush();
    expect(app.calls.filter((c) => c.method === "GET")).toHaveLength(3);
    expect(app.calls.filter((c) => c.method === "POST")).toHaveLength(2);
    expect($("status").className).toBe("err");
    expect($("status").textContent).toBe(translate("settings_saveFailed", "en"));
  });

  it("does not retry a non-412 failure", async () => {
    for (const status of [409, 500]) {
      mount();
      const app = fakeApp();
      await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
      app.failNextConfigPost(status);
      const kana = $<HTMLInputElement>("mode-kana");
      kana.checked = true;
      kana.dispatchEvent(new Event("change"));
      for (let i = 0; i < 5; i++) await flush();
      expect(app.calls.filter((c) => c.method === "GET")).toHaveLength(2);
      expect(app.calls.filter((c) => c.method === "POST")).toHaveLength(1);
      expect($("status").className).toBe("err");
      expect($("status").textContent).toBe(translate("settings_saveFailed", "en"));
    }
  });

  it("does not POST when a real config GET has no ETag", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    app.withoutEtags();
    const kana = $<HTMLInputElement>("mode-kana");
    kana.checked = true;
    kana.dispatchEvent(new Event("change"));
    for (let i = 0; i < 5; i++) await flush();
    expect(app.calls.filter((c) => c.method === "POST")).toHaveLength(0);
    expect($("status").className).toBe("err");
    expect($("status").textContent).toBe(translate("settings_saveFailed", "en"));
  });

  it("sends an explicit 100 percent reset even when the saved size is already 100", async () => {
    const app = fakeApp({ ...CONFIG, icon: { ...CONFIG.icon, scale: 100 } });
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    $("nc-icon-scale-reset").click();
    for (let i = 0; i < 5; i++) await flush();
    expect(app.calls.filter((c) => c.method === "POST")).toHaveLength(1);
    expect(app.calls.at(-1)!.body).toMatchObject({ icon: { scale: 100 } });
  });

  it("releases a slider edit when it returns to its original value before change fires", async () => {
    const app = fakeApp({ ...CONFIG, icon: { ...CONFIG.icon, scale: 100 } });
    const { doc, win } = isolatedWindowDocument();
    await initSettingsPage({ doc, href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    const range = doc.querySelector<HTMLInputElement>("#nc-icon-scale-range")!;
    range.value = "150";
    range.dispatchEvent(new Event("input"));
    range.value = "100";
    range.dispatchEvent(new Event("input"));
    range.dispatchEvent(new Event("pointerup"));
    expect(app.calls.filter((c) => c.method === "POST")).toHaveLength(0);

    app.changeElsewhere({ icon: { ...CONFIG.icon, scale: 175 } });
    win.dispatchEvent(new Event("focus"));
    for (let i = 0; i < 5; i++) await flush();
    expect(doc.querySelector<HTMLInputElement>("#nc-icon-scale")!.value).toBe("175");
    expect(range.value).toBe("175");
  });

  it("keeps an earlier save error through queued successes until a new action succeeds", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    app.failNextConfigPost(500);
    const kana = $<HTMLInputElement>("mode-kana");
    kana.checked = true;
    kana.dispatchEvent(new Event("change"));
    const spaces = $<HTMLInputElement>("ja-spaces");
    spaces.checked = false;
    spaces.dispatchEvent(new Event("change"));
    for (let i = 0; i < 5; i++) await flush();
    expect(app.calls.filter((c) => c.method === "POST")).toHaveLength(2);
    expect($("status").className).toBe("err");
    expect($("status").textContent).toBe(translate("settings_saveFailed", "en"));

    kana.checked = true;
    kana.dispatchEvent(new Event("change"));
    for (let i = 0; i < 5; i++) await flush();
    expect($("status").className).toBe("ok");
    expect(app.calls.at(-1)!.body).toMatchObject({ inputMode: "kana", removeJapaneseSpaces: false });
  });

  it("saves the replacement table only after all lines are valid", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    $<HTMLTextAreaElement>("repl-text").value = "a => b\nno arrow\n  c=>d  ";
    $("repl-save").click();
    await flush();
    expect(posts(app)).toHaveLength(0);
    expect($("repl-bad").hidden).toBe(false);
    expect($("repl-bad").textContent).toContain("2");
    expect($("status").className).toBe("err");
    $<HTMLTextAreaElement>("repl-text").value = "a => b\n  c=>d  ";
    $("repl-save").click();
    await flush();
    expect(posts(app)[0]!.body).toMatchObject({ replacements: [{ from: "a", to: "b" }, { from: "c", to: "d" }] });
    expect($("repl-bad").hidden).toBe(true);
    expect($("repl-count").textContent).toBe(translate("optionsReplCount", "en", { count: 2 }));
  });

  it.each(["en", "ja"])("reports duplicates and overflow in %s while keeping every line", async (language) => {
    const app = fakeApp({ ...CONFIG, replacements: [{ from: "old", to: "kept" }] });
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language }).loaded;
    const area = $<HTMLTextAreaElement>("repl-text");
    const draft = ["test => a", "Test => b", ...Array.from({ length: 200 }, (_, i) => i + " =>")].join("\n");
    area.value = draft;
    $("repl-save").click();
    await flush();
    expect(posts(app)).toHaveLength(0);
    expect(area.value).toBe(draft);
    expect(area.getAttribute("aria-invalid")).toBe("true");
    expect($("repl-bad").textContent).toContain(translate("optionsReplDuplicateLines", language, { lines: "2" }));
    expect($("repl-bad").textContent).toContain(translate("optionsReplTooMany", language, { max: 200 }));
    expect($("repl-count").textContent).toBe(translate("optionsReplCount", language, { count: 1 }));
    expect($("status").textContent).toBe(translate("optionsReplNotSaved", language));
  });

  it("keeps the lines it could not read in the box, where the message points at them", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    const typed = "a => b\nno arrow\nc => d";
    $<HTMLTextAreaElement>("repl-text").value = typed;
    $("repl-save").click();
    await flush();
    expect($("repl-bad").textContent).toContain("2");
    expect($<HTMLTextAreaElement>("repl-text").value).toBe(typed);
  });

  it("keeps edits not saved yet when something else on the page is saved", async () => {
    const app = fakeApp({ ...CONFIG, templates: ["one", "two"] });
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    // Edited, not saved: the table, two of the desktop app's own settings, and a template.
    $<HTMLTextAreaElement>("repl-text").value = "a => b";
    $<HTMLInputElement>("nc-icon-visible").checked = false;
    $<HTMLSelectElement>("nc-inject").value = "paste";
    [...document.querySelectorAll("#tpl-list li")[1]!.querySelectorAll("button")]
      .find((b) => b.textContent === translate("settings_templatesEdit", "en"))!
      .click();
    document.querySelector<HTMLTextAreaElement>("#tpl-list .tpl-edit")!.value = "TWO";
    // Meanwhile the first template goes away in the mic's menu, and the send key is changed.
    app.changeElsewhere({ templates: ["two"], sendKey: "ctrl-enter" });
    // The size is saved at once.
    const range = $<HTMLInputElement>("nc-icon-scale-range");
    range.value = "150";
    range.dispatchEvent(new Event("change"));
    await flush();
    expect(posts(app)).toHaveLength(1);
    expect(posts(app)[0]!.body).toMatchObject({ replacements: CONFIG.replacements ?? [], icon: { visible: true, scale: 150 } });
    expect($<HTMLTextAreaElement>("repl-text").value).toBe("a => b");
    expect($<HTMLInputElement>("nc-icon-visible").checked).toBe(false);
    expect($<HTMLSelectElement>("nc-inject").value).toBe("paste");
    expect(document.querySelector<HTMLTextAreaElement>("#tpl-list .tpl-edit")!.value).toBe("TWO");
    // What was not edited shows what the desktop app has now.
    expect($<HTMLSelectElement>("nc-send-key").value).toBe("ctrl-enter");
    expect(document.querySelectorAll("#tpl-list li")).toHaveLength(1);
    // And the edits are still what the save buttons save.
    $("repl-save").click();
    await flush();
    expect(posts(app)[1]!.body).toMatchObject({ replacements: [{ from: "a", to: "b" }], icon: { visible: true } });
    expect($<HTMLInputElement>("nc-icon-visible").checked).toBe(false);
    $("nc-form").dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();
    expect(posts(app)[2]!.body).toMatchObject({ inject: "paste", sendKey: "ctrl-enter", icon: { visible: false } });
  });

  it("keeps each edit and its selection through a switch, reorder, deletion and save until cancelled", async () => {
    const app = fakeApp({ ...CONFIG, templates: ["one", "two", "three"] });
    await initSettingsPage({ href: PAGE + "#template-0", fetch: app.fetch, language: "en" }).loaded;
    editor().value = "One 🎤";
    editor().setSelectionRange(1, 4, "backward");
    templateAction(1, "settings_templatesEdit");
    editor().value = "Two!";
    editor().setSelectionRange(2, 2);
    templateAction(0, "settings_templatesEdit");
    expect(editor().value).toBe("One 🎤");
    editor().focus();
    const live = editor();
    $("ja-spaces").click();
    await flush();
    expect(editor()).toBe(live);
    expect(document.activeElement).toBe(live);
    templateAction(1, "settings_templatesUp");
    await flush();
    templateAction(2, "settings_templatesDelete");
    await flush();
    expect(posts(app).at(-1)!.body).toMatchObject({ templates: ["two", "one"] });
    expect([editor().value, editor().selectionStart, editor().selectionEnd, editor().selectionDirection])
      .toEqual(["One 🎤", 1, 4, "backward"]);
    templateAction(1, "settings_templatesCancel");
    templateAction(1, "settings_templatesEdit");
    expect(editor().value).toBe("one");
    templateAction(0, "settings_templatesEdit");
    expect([editor().value, editor().selectionStart]).toEqual(["Two!", 2]);
  });

  it("hands off all drafts by original text while keeping the requested template open", async () => {
    const app = fakeApp({ ...CONFIG, templates: ["one", "two", "three"] });
    const channel = channels();
    const first = { language: "en", fetch: app.fetch, channelKey: "same-session" };
    await initSettingsPage({ ...first, href: PAGE + "#template-0", channel: channel(), openedAt: 1, close: () => {} }).loaded;
    editor().value = "ONE!";
    editor().setSelectionRange(1, 3);
    templateAction(1, "settings_templatesEdit");
    editor().value = "TWO!";
    editor().setSelectionRange(2, 2);
    $<HTMLInputElement>("nc-hotkey").value = "Ctrl+Alt+V";
    const add = $<HTMLTextAreaElement>("tpl-new");
    add.value = "new draft";
    add.setSelectionRange(1, 5);
    app.changeElsewhere({ templates: ["two", "three", "one"], icon: { ...CONFIG.icon, visible: false, scale: 137 } });
    const doc = secondWindow();
    await initSettingsPage({ ...first, doc, href: PAGE + "#template-1", channel: channel(), openedAt: 2 }).loaded;
    await flush();
    await flush();
    const draft = doc.querySelector<HTMLTextAreaElement>("#tpl-new")!;
    expect([draft.value, draft.selectionStart, draft.selectionEnd]).toEqual(["new draft", 1, 5]);
    expect(doc.querySelector<HTMLInputElement>("#nc-hotkey")!.value).toBe("Ctrl+Alt+V");
    expect(doc.querySelector<HTMLInputElement>("#nc-icon-visible")!.checked).toBe(false);
    expect(doc.querySelector<HTMLInputElement>("#nc-icon-scale")!.value).toBe("137");
    expect(editor(doc).value).toBe("three");
    templateAction(0, "settings_templatesEdit", doc);
    expect([editor(doc).value, editor(doc).selectionStart]).toEqual(["TWO!", 2]);
    templateAction(2, "settings_templatesEdit", doc);
    expect([editor(doc).value, editor(doc).selectionStart, editor(doc).selectionEnd]).toEqual(["ONE!", 1, 3]);
    expect(posts(app)).toEqual([]);
  });

  it("refreshes the list around the same draft when the mic menu reordered it", async () => {
    const app = fakeApp({ ...CONFIG, templates: ["one", "two"] });
    const { doc, win } = isolatedWindowDocument();
    await initSettingsPage({ doc, href: PAGE + "#template-0", fetch: app.fetch, language: "en" }).loaded;
    editor(doc).value = "editing";
    editor(doc).setSelectionRange(2, 5);
    app.changeElsewhere({ templates: ["two", "one"] });
    win.dispatchEvent(new Event("focus"));
    await flush();
    expect(doc.querySelector("#tpl-list li:last-child .tpl-edit")).toBe(editor(doc));
    expect([editor(doc).value, editor(doc).selectionStart, editor(doc).selectionEnd]).toEqual(["editing", 2, 5]);
    expect(posts(app)).toEqual([]);
  });

  it("rejects duplicate edits and oversized Unicode text without posting or losing the draft", async () => {
    const app = fakeApp({ ...CONFIG, templates: ["one", "two"] });
    await initSettingsPage({ href: PAGE + "#template-0", fetch: app.fetch, language: "en" }).loaded;
    const add = $<HTMLTextAreaElement>("tpl-new");
    const limit = "🎤".repeat(8000);
    const duplicate = translate("settings_templatesDuplicate", "en");
    const length = translate("settings_templatesLength", "en", { max: 8000 });
    for (const [value, error] of [
      ["  two  ", duplicate], ["\u0085two", duplicate], [limit + "あ", length], [" \n ", length], ["\ud800", length],
    ] as const) {
      editor().value = value;
      editor().setSelectionRange(1, 2);
      templateAction(0, "settings_templatesDone");
      await flush();
      expect(posts(app)).toEqual([]);
      expect([editor().value, editor().selectionStart, editor().selectionEnd]).toEqual([value, 1, Math.min(2, value.length)]);
      expect($("status").className).toBe("err");
      expect($("status").textContent).toBe(error);
      add.value = value;
      $("tpl-add").click();
      await flush();
      expect(posts(app)).toEqual([]);
      expect(add.value).toBe(value);
      expect($("status").className).toBe("err");
      expect($("status").textContent).toBe(error);
    }
    editor().value = limit;
    templateAction(0, "settings_templatesDone");
    await flush();
    expect(posts(app)[0]!.body).toMatchObject({ templates: [limit, "two"] });
  });

  it.each([false, true])("checks queued additions against the latest list (full: %s)", async (full) => {
    const templates = Array.from({ length: full ? 99 : 1 }, (_, i) => String(i));
    const app = fakeApp({ ...CONFIG, templates });
    const hold = holdPost(app);
    await initSettingsPage({ href: PAGE, fetch: hold.fetch, language: "en" }).loaded;
    const add = $<HTMLTextAreaElement>("tpl-new");
    add.value = "next";
    $("tpl-add").click();
    await hold.started;
    const second = full ? "extra" : "next";
    add.value = second;
    $("tpl-add").click();
    hold.release();
    await flush();
    expect(posts(app)).toHaveLength(1);
    expect(posts(app)[0]!.body).toMatchObject({ templates: [...templates, "next"] });
    expect(add.value).toBe(second);
    expect($("status").textContent).toBe(translate(full ? "settings_templatesFull" : "settings_templatesDuplicate", "en"));
    expect($("status").className).toBe("err");
  });

  it("keeps a removed draft separate when a 412 fills the list before an edit can be saved", async () => {
    const app = fakeApp({ ...CONFIG, templates: ["one"] });
    const hold = holdPost(app);
    await initSettingsPage({ href: PAGE + "#template-0", fetch: hold.fetch, language: "en" }).loaded;
    const add = $<HTMLTextAreaElement>("tpl-new");
    add.value = "another draft";
    editor().value = "edited";
    templateAction(0, "settings_templatesDone");
    await hold.started;
    app.changeElsewhere({ templates: Array.from({ length: 100 }, (_, i) => String(i)) });
    hold.release();
    await flush();
    expect(posts(app)).toHaveLength(1);
    expect($("status").textContent).toBe(translate("settings_templatesFull", "en"));
    expect(add.value).toBe("another draft");
    expect(editor().value).toBe("edited");
    templateAction(100, "settings_templatesCancel");
    expect(editor()).toBeNull();
    templateAction(0, "settings_templatesEdit");
    editor().value = "changed";
    templateAction(0, "settings_templatesDone");
    await flush();
    expect((posts(app)[1]!.body as { templates: string[] }).templates).toHaveLength(100);
    expect($("status").className).toBe("ok");
  });

  it("keeps a draft that returns to the old text before a rename finishes", async () => {
    const app = fakeApp({ ...CONFIG, templates: ["one"] });
    const hold = holdPost(app);
    await initSettingsPage({ href: PAGE + "#template-0", fetch: hold.fetch, language: "en" }).loaded;
    editor().value = "renamed";
    templateAction(0, "settings_templatesDone");
    editor().value = "one";
    editor().setSelectionRange(1, 2);
    await hold.started;
    hold.release();
    await flush();
    expect(posts(app)[0]!.body).toMatchObject({ templates: ["renamed"] });
    expect(editor()?.value).toBe("one");
    expect([editor().selectionStart, editor().selectionEnd]).toEqual([1, 2]);
  });

  it("retargets a queued edit after a rename and keeps typing after the second save", async () => {
    const app = fakeApp({ ...CONFIG, templates: ["one", "two"] });
    const hold = holdPost(app);
    await initSettingsPage({ href: PAGE + "#template-0", fetch: hold.fetch, language: "en" }).loaded;
    for (const text of ["first", "second"]) {
      editor().value = text;
      templateAction(0, "settings_templatesDone");
    }
    editor().value = "still editing";
    await hold.started;
    hold.release();
    await flush();
    expect(posts(app)[1]!.body).toMatchObject({ templates: ["second", "two"] });
    expect(editor().value).toBe("still editing");
  });

  it.each(["Down", "Delete"])("applies %s to the right row when a rename is pending", async (action) => {
    const app = fakeApp({ ...CONFIG, templates: ["one", "two"] });
    const hold = holdPost(app);
    await initSettingsPage({ href: PAGE + "#template-0", fetch: hold.fetch, language: "en" }).loaded;
    editor().value = "renamed";
    templateAction(0, "settings_templatesDone");
    templateAction(1, "settings_templatesEdit");
    editor().value = "keep";
    templateAction(0, "settings_templates" + action);
    await hold.started;
    hold.release();
    await flush();
    expect(posts(app)[1]!.body).toMatchObject({ templates: action === "Down" ? ["two", "renamed"] : ["two"] });
    expect(editor().value).toBe("keep");
  });

  it("adds, edits, moves and deletes templates, and saves the send-right-away switch", async () => {
    const app = fakeApp({ ...CONFIG, templates: ["one", "two"], templateSendImmediate: false });
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    const items = () => [...document.querySelectorAll("#tpl-list .tpl-text")].map((e) => e.textContent);
    const buttons = (i: number) => [...document.querySelectorAll("#tpl-list li")][i]!.querySelectorAll("button");
    const click = (i: number, label: string) =>
      [...buttons(i)].find((b) => b.textContent === translate(label, "en"))!.click();
    const last = () => app.calls.at(-1)!.body as { templates: string[]; templateSendImmediate: boolean };
    expect(items()).toEqual(["one", "two"]);
    expect($("tpl-empty").hidden).toBe(true);

    // Add (trimmed, line breaks kept); a duplicate is refused without saving.
    $<HTMLTextAreaElement>("tpl-new").value = "  three\nlines  ";
    $("tpl-add").click();
    await flush();
    expect(last().templates).toEqual(["one", "two", "three\nlines"]);
    expect($<HTMLTextAreaElement>("tpl-new").value).toBe("");
    const saves = app.calls.length;
    $<HTMLTextAreaElement>("tpl-new").value = "one";
    $("tpl-add").click();
    await flush();
    expect(app.calls.length).toBe(saves);
    expect($("status").textContent).toBe(translate("settings_templatesDuplicate", "en"));

    // Move the last one up, edit the first, delete the second.
    click(2, "settings_templatesUp");
    await flush();
    expect(last().templates).toEqual(["one", "three\nlines", "two"]);
    click(0, "settings_templatesEdit");
    document.querySelector<HTMLTextAreaElement>("#tpl-list .tpl-edit")!.value = "ONE";
    click(0, "settings_templatesDone");
    await flush();
    expect(items()).toEqual(["ONE", "three\nlines", "two"]);
    click(1, "settings_templatesDelete");
    await flush();
    expect(last().templates).toEqual(["ONE", "two"]);
    expect($("tpl-count").textContent).toBe(translate("settings_templatesCount", "en", { count: 2, max: 100 }));

    const send = $<HTMLInputElement>("tpl-send");
    send.checked = true;
    send.dispatchEvent(new Event("change"));
    await flush();
    expect(last().templateSendImmediate).toBe(true);
  });

  it("opens the template the templates menu's Edit chose, ready to type in", async () => {
    expect(templateFromHref(`${PAGE}#template-1`)).toBe(1);
    expect(templateFromHref(PAGE)).toBeNull();
    const app = fakeApp({ ...CONFIG, templates: ["one", "two"] });
    await initSettingsPage({ href: `${PAGE}#template-1`, fetch: app.fetch, language: "en" }).loaded;
    expect(apiUrl(`${PAGE}#template-1`)).toBe(API);
    const area = document.querySelector<HTMLTextAreaElement>("#tpl-list .tpl-edit");
    expect(area?.value).toBe("two");
    expect(document.activeElement).toBe(area);
    // A template that is gone by now: the list as usual.
    mount();
    await initSettingsPage({ href: `${PAGE}#template-5`, fetch: fakeApp({ ...CONFIG, templates: ["one"] }).fetch }).loaded;
    expect(document.querySelector("#tpl-list .tpl-edit")).toBeNull();
  });

  it("says so when there are no templates yet", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    expect($("tpl-empty").hidden).toBe(false);
    expect($<HTMLInputElement>("tpl-send").checked).toBe(false);
  });

  it("saves the desktop app's own settings from the form", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    $<HTMLInputElement>("nc-hotkey").value = " Ctrl+Alt+V ";
    $<HTMLSelectElement>("nc-inject").value = "paste";
    // A config without sendKey (an older desktop app) shows Enter.
    expect($<HTMLSelectElement>("nc-send-key").value).toBe("enter");
    $<HTMLSelectElement>("nc-send-key").value = "ctrl-enter";
    // A config without silenceStopSec (an older desktop app) shows 3 s.
    expect($<HTMLSelectElement>("nc-silence-stop").value).toBe("3");
    $<HTMLSelectElement>("nc-silence-stop").value = "0";
    $<HTMLInputElement>("nc-beside").checked = true;
    $("nc-form").dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();
    expect(posts(app)[0]!.body).toEqual({
      ...CONFIG,
      hotkey: "Ctrl+Alt+V",
      // A config without scale (an older desktop app) is 100 %.
      icon: { ...CONFIG.icon, scale: 100 },
      inject: "paste",
      terminalNewlines: "block",
      sendKey: "ctrl-enter",
      silenceStopSec: 0,
      // A config without inChrome (an older desktop app) shows the Chrome switch on.
      besideField: { enabled: true, trigger: "focus", inChrome: true },
    });
  });

  it("shows the Chrome switch of the mic beside fields as saved and saves it off", async () => {
    const app = fakeApp({ ...CONFIG, besideField: { enabled: true, trigger: "focus", inChrome: true } });
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "ja" }).loaded;
    expect($("nc-beside-chrome-label").textContent).toBe(translate("optionsNativeBesideChrome", "ja"));
    expect($("nc-beside-chrome-hint").textContent).toBe(translate("optionsNativeBesideChromeHint", "ja"));
    expect($<HTMLInputElement>("nc-beside-chrome").checked).toBe(true);
    $<HTMLInputElement>("nc-beside-chrome").checked = false;
    $("nc-form").dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();
    expect((posts(app)[0]!.body as typeof CONFIG).besideField).toEqual({ enabled: true, trigger: "focus", inChrome: false });
    expect($<HTMLInputElement>("nc-beside-chrome").checked).toBe(false);
  });

  it.each([["ja", true], ["en", "true"]] as const)("explains Auto in %s and only locks a confirmed Wayland session", async (language, isWayland) => {
    const app = fakeApp({ ...CONFIG, inject: "type" });
    vi.stubGlobal("__VTYPE_BOOTSTRAP__", { isWayland });
    try {
      await initSettingsPage({ href: PAGE, fetch: app.fetch, language }).loaded;
    } finally {
      vi.unstubAllGlobals();
    }
    const choice = $<HTMLSelectElement>("nc-inject");
    expect(choice.disabled).toBe(isWayland === true);
    expect(choice.getAttribute("aria-describedby")).toBe("nc-inject-hint");
    expect($("nc-inject-auto").textContent).toBe(translate("settings_injectAuto", language));
    expect($("nc-inject-paste").textContent).toBe(translate("settings_injectPaste", language));
    const hint = $("nc-inject-hint").textContent;
    for (const name of ["Windows", "Wayland", "X11", "macOS", translate("optionsNativeInjectAuto", language)]) {
      expect(hint).toContain(name);
    }
    choice.value = "paste";
    $("nc-form").dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();
    expect(posts(app)[0]!.body).toMatchObject({ inject: isWayland === true ? "type" : "paste" });
  });

  it("shows terminal line breaks blocked for an older config and saves allowing them", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    const select = $<HTMLSelectElement>("nc-terminal-newlines");
    expect(select.value).toBe("block");
    expect($("nc-terminal-newlines-label").textContent).toBe(translate("settings_terminalNewlines", "en"));
    expect($("nc-terminal-newlines-hint").textContent).toBe(translate("settings_terminalNewlinesHint", "en"));
    select.value = "allow";
    $("nc-form").dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();
    expect(app.calls.at(-1)!.body).toMatchObject({ terminalNewlines: "allow" });
    expect(select.value).toBe("allow");
  });

  it("offers off and 1-10 s to stop after speaking, shows the saved one and saves the chosen one", async () => {
    const app = fakeApp({ ...CONFIG, silenceStopSec: 7 });
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    const select = $<HTMLSelectElement>("nc-silence-stop");
    expect(select.value).toBe("7");
    const choices = [...select.options].map((o) => [o.value, o.textContent]);
    expect(choices).toEqual([
      ["0", translate("settings_silenceStopOff", "en")],
      ...Array.from({ length: 10 }, (_, i) => [String(i + 1), translate("settings_silenceStopSeconds", "en", { sec: i + 1 })]),
    ]);
    expect(choices[3]![1]).not.toContain("{");
    expect($("nc-silence-stop-label").textContent).toBe(translate("settings_silenceStop", "en"));
    expect($("nc-silence-stop-hint").textContent).toBe(translate("settings_silenceStopHint", "en"));

    select.value = "10";
    $("nc-form").dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();
    expect(app.calls.at(-1)!.body).toMatchObject({ silenceStopSec: 10 });
    expect(select.value).toBe("10");
  });

  it("puts mic size first and focuses the percentage only when opened from the size menu", async () => {
    const app = fakeApp({ ...CONFIG, icon: { ...CONFIG.icon, scale: 175 } });
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    expect(document.activeElement).not.toBe($("nc-icon-scale"));
    expect(document.querySelector("fieldset input")).toBe($("nc-icon-scale-range"));
    expect($("resident-hint").textContent).toContain(translate("native_trayQuit", "en"));

    mount();
    await initSettingsPage({ href: PAGE + "#nc-icon-scale", fetch: app.fetch, language: "ja" }).loaded;
    const number = $<HTMLInputElement>("nc-icon-scale");
    expect(document.activeElement).toBe(number);
    expect(number.value).toBe("175");
    expect($("resident-hint").textContent).toContain(translate("native_trayQuit", "ja"));
    expect(posts(app)).toEqual([]);
  });

  it("keeps a size chosen from the tray when saving an unrelated field without a focus change", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch }).loaded;
    app.changeElsewhere({ icon: { ...CONFIG.icon, scale: 200, x: 24 } });
    $<HTMLInputElement>("nc-hotkey").value = "Ctrl+Alt+V";
    $("nc-form").dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();
    expect(posts(app)[0]!.body).toMatchObject({ hotkey: "Ctrl+Alt+V", icon: { scale: 200, x: 24 } });
    expect($<HTMLInputElement>("nc-icon-scale").value).toBe("200");
  });

  it("saves the mic's size at once, within 50-500 %, and puts it back to 100 %", async () => {
    const app = fakeApp({ ...CONFIG, icon: { ...CONFIG.icon, scale: 120 } });
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    const number = $<HTMLInputElement>("nc-icon-scale");
    const range = $<HTMLInputElement>("nc-icon-scale-range");
    const scale = () => (app.calls.at(-1)!.body as { icon: { scale: number } }).icon.scale;
    expect(number.value).toBe("120");
    expect(range.value).toBe("120");
    expect($("nc-icon-scale-hint").textContent).toBe(translate("settings_iconScaleHint", "en", { min: 50, max: 500 }));

    number.value = "137.4";
    number.dispatchEvent(new Event("change"));
    await flush();
    expect(scale()).toBe(137);
    expect([number.value, range.value, range.step]).toEqual(["137", "137", "1"]);
    number.value = "900";
    number.dispatchEvent(new Event("change"));
    await flush();
    expect(scale()).toBe(500);
    expect(number.value).toBe("500");
    // The page's own limits are the same as the app's.
    expect([range.min, range.max, number.min, number.max]).toEqual(["50", "500", "50", "500"]);

    // Not a number: nothing is sent and the size shown stays.
    const saves = app.calls.length;
    number.value = "";
    number.dispatchEvent(new Event("change"));
    await flush();
    expect(app.calls.length).toBe(saves);
    expect(number.value).toBe("500");

    // The slider shows the number while it moves and saves when let go.
    range.value = "60";
    range.dispatchEvent(new Event("input"));
    expect(number.value).toBe("60");
    range.dispatchEvent(new Event("change"));
    await flush();
    expect(scale()).toBe(60);

    $("nc-icon-scale-reset").click();
    await flush();
    expect(scale()).toBe(100);
    expect(number.value).toBe("100");
    // The rest of the config goes along unchanged.
    expect(app.calls.at(-1)!.body).toEqual({ ...CONFIG, icon: { ...CONFIG.icon, scale: 100 } });
  });

  it("matches the number and slider in both directions at single-percent steps", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch }).loaded;
    const number = $<HTMLInputElement>("nc-icon-scale");
    const range = $<HTMLInputElement>("nc-icon-scale-range");
    for (const [field, value] of [[number, "50"], [range, "137"], [number, "499"], [range, "500"]] as const) {
      field.value = value;
      field.dispatchEvent(new Event("input"));
      expect([number.value, range.value]).toEqual([value, value]);
      field.dispatchEvent(new Event("change"));
      await flush();
      expect(posts(app).at(-1)!.body).toMatchObject({ icon: { scale: Number(value) } });
      expect([number.value, range.value]).toEqual([value, value]);
    }
  });

  it("honours a reset clicked while the number field is still being saved", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch }).loaded;
    const number = $<HTMLInputElement>("nc-icon-scale");
    number.value = "200";
    number.dispatchEvent(new Event("change"));
    $("nc-icon-scale-reset").click();
    await flush();
    expect(posts(app).at(-1)!.body).toMatchObject({ icon: { scale: 100 } });
    expect(number.value).toBe("100");
    expect($<HTMLInputElement>("nc-icon-scale-range").value).toBe("100");
  });

  it("shows a failed save beside the size, and clears it after the next successful save", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    const number = $<HTMLInputElement>("nc-icon-scale");
    const hint = $("nc-icon-scale-hint");
    app.fail();
    number.value = "200";
    number.dispatchEvent(new Event("change"));
    await flush();
    expect(number.value).toBe("100");
    expect(hint.textContent).toBe(translate("settings_failed", "en"));
    app.fail(false);
    number.value = "150";
    number.dispatchEvent(new Event("change"));
    await flush();
    expect(number.value).toBe("150");
    expect(hint.textContent).toBe(translate("settings_iconScaleHint", "en", { min: 50, max: 500 }));
  });

  it("keeps the global save error when a queued size save succeeds", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    app.failNextConfigPost(500);
    const kana = $<HTMLInputElement>("mode-kana");
    kana.checked = true;
    kana.dispatchEvent(new Event("change"));
    const number = $<HTMLInputElement>("nc-icon-scale");
    number.value = "175";
    number.dispatchEvent(new Event("change"));
    for (let i = 0; i < 6; i++) await flush();

    expect(app.calls.filter((c) => c.method === "POST")).toHaveLength(2);
    // The first write failed. Saving the size must not reapply the rejected mode.
    expect(app.calls.at(-1)!.body).toMatchObject({ icon: { scale: 175 }, inputMode: CONFIG.inputMode });
    expect(kana.checked).toBe(false);
    expect($("status").className).toBe("err");
    expect($("status").textContent).toBe(translate("settings_saveFailed", "en"));
    expect($("nc-icon-scale-hint").className).toBe("hint");
    expect($("nc-icon-scale-hint").textContent).toBe(translate("settings_iconScaleHint", "en", { min: 50, max: 500 }));
  });

  it("takes in a size changed with Ctrl+wheel when the page comes back to the front", async () => {
    const app = fakeApp();
    const { doc, win } = isolatedWindowDocument();
    await initSettingsPage({ doc, href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    doc.querySelector<HTMLInputElement>("#nc-hotkey")!.value = "Ctrl+Alt+V"; // typed, not saved yet
    // The desktop app resized (and so moved) the mic meanwhile.
    await app.fetch(API, { method: "POST", body: JSON.stringify({ ...CONFIG, icon: { ...CONFIG.icon, x: 5, scale: 150 } }) });
    win.dispatchEvent(new Event("focus"));
    await flush();
    await flush();
    expect(doc.querySelector<HTMLInputElement>("#nc-icon-scale")!.value).toBe("150");
    expect(doc.querySelector<HTMLInputElement>("#nc-hotkey")!.value).toBe("Ctrl+Alt+V");
    // Saving the form keeps the new size and place.
    doc.getElementById("nc-form")!.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();
    expect(app.calls.at(-1)!.body).toMatchObject({ hotkey: "Ctrl+Alt+V", icon: { x: 5, scale: 150 } });
  });

  it("does not put back templates or the mode the desktop app changed while the page was open", async () => {
    const app = fakeApp({ ...CONFIG, templates: ["one", "two"] });
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    // The floating mic's templates menu added one and the tray chose another mode; this page
    // was not told and did not come back to the front.
    await app.fetch(API, { method: "POST", body: JSON.stringify({ ...CONFIG, templates: ["one", "two", "three"], inputMode: "en" }) });
    $<HTMLTextAreaElement>("repl-text").value = "a => b";
    $("repl-save").click();
    await flush();
    expect(app.calls.at(-1)).toMatchObject({ method: "POST", body: { templates: ["one", "two", "three"], inputMode: "en", replacements: [{ from: "a", to: "b" }] } });

    // Choosing a mode keeps the templates as they are now, too.
    await app.fetch(API, { method: "POST", body: JSON.stringify({ ...CONFIG, templates: ["one", "three"], inputMode: "en" }) });
    const kana = $<HTMLInputElement>("mode-kana");
    kana.checked = true;
    kana.dispatchEvent(new Event("change"));
    await flush();
    expect(app.calls.at(-1)).toMatchObject({ method: "POST", body: { templates: ["one", "three"], inputMode: "kana" } });
  });

  it("applies a template change to the list as it is now, by the template's text", async () => {
    const app = fakeApp({ ...CONFIG, templates: ["one", "two"] });
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    const buttons = (i: number) => [...document.querySelectorAll("#tpl-list li")][i]!.querySelectorAll("button");
    const click = (i: number, label: string) =>
      [...buttons(i)].find((b) => b.textContent === translate(label, "en"))!.click();
    const last = () => (app.calls.at(-1)!.body as { templates: string[] }).templates;
    // Meanwhile the templates menu deleted "one" and added "three".
    await app.fetch(API, { method: "POST", body: JSON.stringify({ ...CONFIG, templates: ["two", "three"] }) });
    // The page still shows "two" second: deleting it deletes "two", not what is second now.
    click(1, "settings_templatesDelete");
    await flush();
    expect(last()).toEqual(["three"]);

    await app.fetch(API, { method: "POST", body: JSON.stringify({ ...CONFIG, templates: ["zero", "three", "four"] }) });
    // The page shows ["three"] first; it is second now. Editing it edits "three".
    click(0,"settings_templatesEdit");
    document.querySelector<HTMLTextAreaElement>("#tpl-list .tpl-edit")!.value = "THREE";
    click(0, "settings_templatesDone");
    await flush();
    expect(last()).toEqual(["zero", "THREE", "four"]);

    // Moving "four" up swaps it with the one before it in the list as it is now.
    await app.fetch(API, { method: "POST", body: JSON.stringify({ ...CONFIG, templates: ["zero", "THREE", "extra", "four"] }) });
    const items = [...document.querySelectorAll("#tpl-list .tpl-text")].map((e) => e.textContent);
    click(items.indexOf("four"), "settings_templatesUp");
    await flush();
    expect(last()).toEqual(["zero", "THREE", "four", "extra"]);

    // Adding goes after what is there now.
    await app.fetch(API, { method: "POST", body: JSON.stringify({ ...CONFIG, templates: ["new elsewhere"] }) });
    $<HTMLTextAreaElement>("tpl-new").value = "added";
    $("tpl-add").click();
    await flush();
    expect(last()).toEqual(["new elsewhere", "added"]);
  });

  it("takes in the templates and the mode when the page comes back to the front", async () => {
    const app = fakeApp({ ...CONFIG, templates: ["one"], templateSendImmediate: false });
    const { doc, win } = isolatedWindowDocument();
    await initSettingsPage({ doc, href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    doc.querySelector<HTMLTextAreaElement>("#repl-text")!.value = "typed => not saved";
    await app.fetch(API, {
      method: "POST",
      body: JSON.stringify({ ...CONFIG, templates: ["one", "two"], inputMode: "kana", templateSendImmediate: true }),
    });
    win.dispatchEvent(new Event("focus"));
    await flush();
    await flush();
    const items = [...doc.querySelectorAll("#tpl-list .tpl-text")].map((e) => e.textContent);
    expect(items).toEqual(["one", "two"]);
    expect(doc.querySelector<HTMLInputElement>("#mode-kana")!.checked).toBe(true);
    expect(doc.querySelector<HTMLInputElement>("#tpl-send")!.checked).toBe(true);
    // What the user typed and did not save stays.
    expect(doc.querySelector<HTMLTextAreaElement>("#repl-text")!.value).toBe("typed => not saved");
  });

  it("says so when the desktop app cannot be reached", async () => {
    const app = fakeApp();
    app.fail();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    expect($("status").textContent).toBe(translate("settings_failed", "en"));
    expect($("status").className).toBe("err");
  });

  it("puts the saved state back when a save fails", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    app.fail();
    const en = $<HTMLInputElement>("mode-en");
    en.checked = true;
    en.dispatchEvent(new Event("change"));
    await flush();
    expect($("status").textContent).toBe(translate("settings_failed", "en"));
    expect($<HTMLInputElement>("mode-normal").checked).toBe(true);
  });

  it("keeps what was typed when saving it fails", async () => {
    const app = fakeApp({ ...CONFIG, templates: ["one"] });
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    app.fail();
    $<HTMLTextAreaElement>("repl-text").value = "a => b";
    $("repl-save").click();
    await flush();
    expect($("status").textContent).toBe(translate("settings_failed", "en"));
    expect($<HTMLTextAreaElement>("repl-text").value).toBe("a => b");
    $<HTMLTextAreaElement>("tpl-new").value = "two";
    $("tpl-add").click();
    await flush();
    expect($<HTMLTextAreaElement>("tpl-new").value).toBe("two");
    const press = (label: string) =>
      [...document.querySelectorAll<HTMLButtonElement>("#tpl-list button")]
        .find((b) => b.textContent === translate(label, "en"))!
        .click();
    press("settings_templatesEdit");
    document.querySelector<HTMLTextAreaElement>("#tpl-list .tpl-edit")!.value = "ONE";
    press("settings_templatesDone");
    await flush();
    expect(document.querySelector<HTMLTextAreaElement>("#tpl-list .tpl-edit")?.value).toBe("ONE");
  });
});

describe("starting at sign-in on the desktop settings page", () => {
  const box = () => $<HTMLInputElement>("nc-autostart");
  const submit = () => $("nc-form").dispatchEvent(new Event("submit", { cancelable: true }));

  it("shows it first in the desktop app's settings, as the OS has it", async () => {
    const app = fakeApp(CONFIG, { enabled: false, canChange: true });
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "ja" }).loaded;
    expect(document.querySelector("#nc-form fieldset .field")?.id).toBe("nc-autostart-field");
    expect($("nc-autostart-field").hidden).toBe(false);
    expect($("nc-autostart-label").textContent).toBe(translate("settings_autostart", "ja"));
    expect(box().checked).toBe(false);
    expect(box().disabled).toBe(false);
    expect($("nc-autostart-hint").hidden).toBe(true);
    // Reading it is not a settings call.
    expect(app.calls).toEqual([{ url: API, method: "GET", body: undefined }]);
  });

  it("is switched by the save button, only when it was changed", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    expect(box().checked).toBe(true);
    submit();
    await flush();
    expect(posts(app)[0]).toMatchObject({ url: API, method: "POST" });
    expect(app.switched).toEqual([]);

    box().checked = false;
    submit();
    await flush();
    expect(app.switched).toEqual([{ enabled: false }]);
    expect(app.os.autostart.enabled).toBe(false);
    expect(box().checked).toBe(false);
    expect($("status").textContent).toBe(translate("optionsSaved", "en"));
    expect($("status").className).toBe("ok");
    // The rest of the form is saved as before, each time; starting at sign-in is not in the config.
    expect(app.calls.filter((c) => c.method === "POST")).toHaveLength(2);
    expect(app.calls.at(-1)!.body).not.toHaveProperty("autostart");
  });

  it("is locked, with where to switch it, when Windows decides (the Store build)", async () => {
    const app = fakeApp(CONFIG, { enabled: false, canChange: false });
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "ja" }).loaded;
    expect($("nc-autostart-field").hidden).toBe(false);
    expect(box().checked).toBe(false);
    expect(box().disabled).toBe(true);
    expect($("nc-autostart-hint").hidden).toBe(false);
    expect($("nc-autostart-hint").textContent).toBe(translate("settings_autostartLocked", "ja"));
    // Not switched even when the box says otherwise.
    box().checked = true;
    submit();
    await flush();
    expect(app.switched).toEqual([]);
  });

  it("is hidden when the desktop app cannot say, and the rest of the page works", async () => {
    const app = fakeApp();
    app.failAutostart();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    expect($("nc-autostart-field").hidden).toBe(true);
    expect($("status").textContent).toBe("");
    expect($<HTMLInputElement>("mode-normal").checked).toBe(true);
    submit();
    await flush();
    expect(posts(app)[0]).toMatchObject({ url: API, method: "POST" });
    expect(app.switched).toEqual([]);
    expect($("status").textContent).toBe(translate("optionsSaved", "en"));
  });

  it("says so when it could not be switched, and shows it as it is", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    app.failAutostart();
    box().checked = false;
    submit();
    await flush();
    expect(posts(app)[0]).toMatchObject({ url: API, method: "POST" });
    expect(app.switched).toEqual([{ enabled: false }]);
    expect($("status").textContent).toBe(translate("settings_autostartFailed", "en"));
    expect($("status").className).toBe("err");
    expect(box().checked).toBe(true);
  });

  it("says so when Windows kept it as it was, and locks it", async () => {
    const app = fakeApp(CONFIG, { enabled: false, canChange: true });
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    // Meanwhile the user switched it off in Task Manager (the Store build): Windows keeps it off.
    app.os.autostart.canChange = false;
    box().checked = true;
    submit();
    await flush();
    expect(app.switched).toEqual([{ enabled: true }]);
    expect($("status").textContent).toBe(translate("settings_autostartFailed", "en"));
    expect(box().checked).toBe(false);
    expect(box().disabled).toBe(true);
    expect($("nc-autostart-hint").hidden).toBe(false);
  });

  it("is not switched when the settings could not be saved, and is put back", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).loaded;
    app.fail();
    box().checked = false;
    submit();
    await flush();
    expect(app.switched).toEqual([]);
    expect($("status").textContent).toBe(translate("settings_failed", "en"));
    expect(box().checked).toBe(true);
  });
});

describe("one settings window at a time", () => {
  const editFirstTemplate = (text: string) => {
    const edit = [...document.querySelectorAll("#tpl-list li")][0]!.querySelectorAll("button");
    [...edit].find((b) => b.textContent === translate("settings_templatesEdit", "en"))!.click();
    document.querySelector<HTMLTextAreaElement>("#tpl-list .tpl-edit")!.value = text;
  };
  const settle = async () => {
    for (let i = 0; i < 3; i++) await flush();
  };

  it("an older window hands what is not saved to the newer one and closes", async () => {
    const app = fakeApp({ ...CONFIG, templates: ["one", "two"] });
    const channel = channels();
    let closed = 0;
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en", channel: channel(), openedAt: 1, close: () => closed++ })
      .loaded;
    $<HTMLTextAreaElement>("repl-text").value = "a => b";
    $<HTMLInputElement>("nc-hotkey").value = "Ctrl+Alt+V";
    $<HTMLInputElement>("nc-beside").checked = true;
    $<HTMLTextAreaElement>("tpl-new").value = "three";
    editFirstTemplate("ONE");

    const second = secondWindow();
    let secondClosed = 0;
    await initSettingsPage({
      doc: second,
      href: PAGE,
      fetch: app.fetch,
      language: "en",
      channel: channel(),
      openedAt: 2,
      close: () => secondClosed++,
    }).loaded;
    await settle();
    expect(closed).toBe(1);
    expect(secondClosed).toBe(0);
    const at = <T extends HTMLElement>(id: string) => second.getElementById(id) as T;
    expect(at<HTMLTextAreaElement>("repl-text").value).toBe("a => b");
    expect(at<HTMLInputElement>("nc-hotkey").value).toBe("Ctrl+Alt+V");
    expect(at<HTMLInputElement>("nc-beside").checked).toBe(true);
    expect(at<HTMLTextAreaElement>("tpl-new").value).toBe("three");
    expect(second.querySelector<HTMLTextAreaElement>("#tpl-list .tpl-edit")?.value).toBe("ONE");
    // Handed over, not saved: the user still decides.
    expect(app.calls.filter((c) => c.method === "POST")).toEqual([]);
  });

  it("a changed time to stop after speaking alone is handed over too", async () => {
    const app = fakeApp();
    const channel = channels();
    let closed = 0;
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en", channel: channel(), openedAt: 1, close: () => closed++ })
      .loaded;
    $<HTMLSelectElement>("nc-silence-stop").value = "5";
    const second = secondWindow();
    await initSettingsPage({ doc: second, href: PAGE, fetch: app.fetch, language: "en", channel: channel(), openedAt: 2 }).loaded;
    await settle();
    expect(closed).toBe(1);
    expect((second.getElementById("nc-silence-stop") as HTMLSelectElement).value).toBe("5");
    expect(app.calls.filter((c) => c.method === "POST")).toEqual([]);
  });

  it("a changed choice for line breaks into terminals alone is handed over too", async () => {
    const app = fakeApp();
    const channel = channels();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en", channel: channel(), openedAt: 1, close: () => undefined })
      .loaded;
    $<HTMLSelectElement>("nc-terminal-newlines").value = "allow";
    const second = secondWindow();
    await initSettingsPage({ doc: second, href: PAGE, fetch: app.fetch, language: "en", channel: channel(), openedAt: 2 }).loaded;
    await settle();
    expect((second.getElementById("nc-terminal-newlines") as HTMLSelectElement).value).toBe("allow");
  });

  it("a changed Chrome switch of the mic beside fields alone is handed over too", async () => {
    const app = fakeApp();
    const channel = channels();
    let closed = 0;
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en", channel: channel(), openedAt: 1, close: () => closed++ })
      .loaded;
    $<HTMLInputElement>("nc-beside-chrome").checked = false;
    const second = secondWindow();
    await initSettingsPage({ doc: second, href: PAGE, fetch: app.fetch, language: "en", channel: channel(), openedAt: 2 }).loaded;
    await settle();
    expect(closed).toBe(1);
    expect((second.getElementById("nc-beside-chrome") as HTMLInputElement).checked).toBe(false);
    expect(app.calls.filter((c) => c.method === "POST")).toEqual([]);
  });

  it("a changed start-at-sign-in alone is handed over too", async () => {
    const app = fakeApp();
    const channel = channels();
    let closed = 0;
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en", channel: channel(), openedAt: 1, close: () => closed++ })
      .loaded;
    $<HTMLInputElement>("nc-autostart").checked = false;
    const second = secondWindow();
    await initSettingsPage({ doc: second, href: PAGE, fetch: app.fetch, language: "en", channel: channel(), openedAt: 2 }).loaded;
    await settle();
    expect(closed).toBe(1);
    expect((second.getElementById("nc-autostart") as HTMLInputElement).checked).toBe(false);
    expect(app.switched).toEqual([]);
  });

  it("an older window with nothing unsaved just closes", async () => {
    const app = fakeApp();
    const channel = channels();
    let closed = 0;
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en", channel: channel(), openedAt: 1, close: () => closed++ })
      .loaded;
    const second = secondWindow();
    await initSettingsPage({ doc: second, href: PAGE, fetch: app.fetch, language: "en", channel: channel(), openedAt: 2 }).loaded;
    await settle();
    expect(closed).toBe(1);
    expect((second.getElementById("repl-text") as HTMLTextAreaElement).value).toBe("ぶいたいぷ => vtype");
    expect((second.getElementById("nc-hotkey") as HTMLInputElement).value).toBe("");
  });

  it("the window opened to edit a template keeps that template", async () => {
    const app = fakeApp({ ...CONFIG, templates: ["one", "two"] });
    const channel = channels();
    let closed = 0;
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en", channel: channel(), openedAt: 1, close: () => closed++ })
      .loaded;
    editFirstTemplate("ONE");
    const second = secondWindow();
    await initSettingsPage({ doc: second, href: `${PAGE}#template-1`, fetch: app.fetch, language: "en", channel: channel(), openedAt: 2 })
      .loaded;
    await settle();
    expect(closed).toBe(1);
    expect(second.querySelector<HTMLTextAreaElement>("#tpl-list .tpl-edit")?.value).toBe("two");
  });

  it("ignores elements not in NATIVE_FIELDS in draft native fields", async () => {
    const app = fakeApp();
    const channel = channels();
    const ch1 = channel();
    const second = secondWindow();
    const extraInput = second.createElement("input");
    extraInput.id = "malicious-field";
    extraInput.value = "original";
    second.body.append(extraInput);

    let openedId = "";
    ch1.addEventListener("message", (e: any) => {
      if (e.data?.type === "opened") openedId = e.data.id;
    });

    await initSettingsPage({ doc: second, href: PAGE, fetch: app.fetch, language: "en", channel: channel(), openedAt: 2 }).loaded;
    await settle();

    ch1.postMessage({
      type: "draft",
      to: openedId,
      draft: {
        native: {
          "malicious-field": "injected-value",
          "nc-hotkey": "Ctrl+Shift+F9",
        },
      },
    });
    await settle();

    expect(extraInput.value).toBe("original");
    expect((second.getElementById("nc-hotkey") as HTMLInputElement).value).toBe("Ctrl+Shift+F9");
  });
});

describe("About vtype on the desktop settings page", () => {
  const rows = (): Record<string, HTMLElement> =>
    Object.fromEntries([...document.querySelectorAll("#about dt")].map((dt) => [dt.textContent, dt.nextElementSibling as HTMLElement]));

  it("shows the desktop app's version, the consent's words and its own parts' licenses", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).about;
    expect($("about").querySelector("h2")?.textContent).toBe(translate("about_title", "en"));
    const row = rows();
    expect(row[translate("about_version", "en")]?.textContent).toBe("vtype 9.8.7");
    expect(row[translate("about_voice", "en")]?.textContent).toContain(translate("speech_consent_lead", "en"));
    const notices = [...row[translate("about_notices", "en")]!.querySelectorAll("a")].map((a) => a.href);
    expect(notices[0]).toBe("https://github.com/ishizakahiroshi/vtype/releases/download/native-v9.8.7/THIRD_PARTY_NOTICES.txt");
    // ... then kuromoji's license and notice, and those of its two bundled MIT dependencies.
    expect(notices).toHaveLength(5);
    expect(notices.slice(3).map((href) => href.slice(href.lastIndexOf("/") + 1))).toEqual([
      "LICENSE-async.txt",
      "LICENSE-doublearray.txt",
    ]);
    // Reading the version is not a settings call.
    expect(app.calls).toEqual([{ url: API, method: "GET", body: undefined }]);
  });

  it("has its links opened by the desktop app, by name", async () => {
    const app = fakeApp();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).about;
    const privacy = [...document.querySelectorAll<HTMLAnchorElement>("#about a")].find(
      (a) => a.textContent === translate("about_privacy", "en"),
    )!;
    const click = new MouseEvent("click", { bubbles: true, cancelable: true });
    privacy.dispatchEvent(click);
    await flush();
    expect(click.defaultPrevented).toBe(true);
    expect(app.opened).toEqual([{ link: "privacy" }]);
  });

  it("is shown without the version when the desktop app does not answer", async () => {
    const app = fakeApp();
    app.fail();
    await initSettingsPage({ href: PAGE, fetch: app.fetch, language: "en" }).about;
    expect(rows()[translate("about_version", "en")]).toBeUndefined();
    expect($("about").querySelectorAll("a").length).toBeGreaterThan(0);
  });
});
