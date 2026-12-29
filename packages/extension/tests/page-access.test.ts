// What a screen reader needs of vtype's own pages: the language they are in, and a name for
// every control.

import { readFileSync } from "node:fs";
import { join } from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { initSettingsPage } from "../src/desktop-settings/settings";
import { initOptionsPage } from "../src/options/options";
import { initPermissionPage } from "../src/permission/permission";
import { translate } from "../src/shared/i18n";
import { createSpeechPage } from "../src/speech/speech";

const never = () => new Promise<never>(() => undefined);

const speechStubs = {
  connect: () => ({ readyState: 0, send() {}, close() {}, onopen: null, onmessage: null, onclose: null, onerror: null }),
  createRecognizer: () => ({ on: () => () => undefined, getRecognitionId: () => 0 }) as never,
};

const PAGES: Record<string, { html: string; init: (language: string) => void }> = {
  options: { html: "options/options.html", init: (language) => initOptionsPage({ language, storage: null }) },
  permission: {
    html: "permission/permission.html",
    init: (language) => initPermissionPage({ language, queryMicrophone: never, getUserMedia: never }),
  },
  settings: {
    html: "desktop-settings/settings.html",
    init: (language) => void initSettingsPage({ language, href: "http://127.0.0.1:1/b/x/settings", fetch: never }),
  },
  speech: {
    html: "speech/speech.html",
    init: (language) =>
      void createSpeechPage({
        language,
        href: "http://127.0.0.1:1/b/x/speech",
        ...speechStubs,
        queryMicrophone: never,
      }),
  },
};

/** Puts the real page's body into the test's document. */
function open(html: string): void {
  const text = readFileSync(join(__dirname, "..", "src", html), "utf8");
  document.documentElement.removeAttribute("lang");
  document.body.innerHTML = /<body[^>]*>([\s\S]*)<\/body>/.exec(text)![1]!.replace(/<script[\s\S]*?<\/script>/g, "");
}

describe.each(["permission", "speech"])("%s microphone access", (page) => {
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(() => { vi.useRealTimers(); });

  it.each([
    ["NotFoundError", "permissionNoDevice"],
    ["NotReadableError", "permissionBusy"],
    ["NotAllowedError", page === "speech" ? "speech_mic_denied" : "permissionDenied"],
  ])("explains %s and allows a retry", async (name, key) => {
    open(PAGES[page]!.html);
    const tracks = [{ stop: vi.fn() }, { stop: vi.fn() }];
    const getUserMedia = vi.fn(async () => ({ getTracks: () => tracks }) as unknown as MediaStream)
      .mockRejectedValueOnce(new DOMException("synthetic", name));
    let answer!: (state: string) => void;
    const queryMicrophone = () => new Promise<string>((resolve) => (answer = resolve));
    const options = { getUserMedia, queryMicrophone, language: "en" };
    const speech = page === "speech";
    if (speech) {
      createSpeechPage({ ...options, ...speechStubs, href: "http://127.0.0.1:1/b/x/speech?stay=1", consented: true });
    } else {
      initPermissionPage(options);
    }
    const button = document.querySelector<HTMLButtonElement>(speech ? "#microphone-button" : "#grant")!;
    const status = document.getElementById(speech ? "microphone-status" : "status")!;
    const lead = document.getElementById(speech ? "microphone-lead" : "lead")!;
    const label = button.textContent;
    expect(getUserMedia).not.toHaveBeenCalled();
    button.click();
    button.click();
    expect(button.disabled).toBe(true);
    await vi.advanceTimersByTimeAsync(0);
    answer("granted"); // An earlier permission query cannot tell whether the device works.
    await vi.advanceTimersByTimeAsync(0);
    expect(getUserMedia).toHaveBeenCalledOnce();
    expect(status.textContent).toBe(translate(key, "en"));
    expect(status.className).toBe("err");
    expect(button.disabled).toBe(false);
    expect(lead.hidden).toBe(name !== "NotAllowedError");
    if (!speech) {
      expect(document.title).toBe(translate(name === "NotAllowedError" ? "permissionTitle" : "appName", "en"));
      expect(document.getElementById("privacy")?.textContent).toBe(translate("permissionPrivacy", "en"));
    }
    expect(button.textContent).toBe(name === "NotAllowedError" ? label : translate("permissionRetry", "en"));
    if (speech) expect(document.getElementById("microphone-step")?.hidden).toBe(false);
    button.click();
    await vi.advanceTimersByTimeAsync(0);
    expect(getUserMedia).toHaveBeenCalledTimes(2);
    for (const track of tracks) expect(track.stop).toHaveBeenCalledOnce();
    expect(lead.hidden).toBe(false);
    if (!speech) expect(document.title).toBe(translate("permissionTitle", "en"));
    expect(button.textContent).toBe(label);
    expect(status.textContent).toBe(speech ? "" : translate("permissionGranted", "en"));
    expect(button.disabled).toBe(false);
    if (speech) expect(document.getElementById("ready-step")?.hidden).toBe(false);
  });
});

function nameOf(control: Element): string {
  const byId = (control.getAttribute("aria-labelledby") ?? "")
    .split(/\s+/)
    .map((id) => (id === "" ? "" : (document.getElementById(id)?.textContent ?? "")))
    .join(" ");
  const label = document.querySelector(`label[for="${control.id}"]`) ?? control.closest("label");
  return (control.getAttribute("aria-label") ?? byId).trim() || (label?.textContent ?? "").trim();
}

describe.each(Object.entries(PAGES))("the %s page", (_name, page) => {
  it("says which language it is in", () => {
    for (const [language, tag] of [["ja-JP", "ja"], ["en-GB", "en"], ["fr", "en"]] as const) {
      open(page.html);
      page.init(language);
      expect(document.documentElement.lang, language).toBe(tag);
    }
  });

  it("has a name for every control", () => {
    open(page.html);
    page.init("en");
    for (const control of document.querySelectorAll("input, textarea, select")) {
      expect(nameOf(control), control.id).not.toBe("");
    }
  });
});
