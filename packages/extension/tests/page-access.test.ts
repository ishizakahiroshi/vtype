// What a screen reader needs of vtype's own pages: the language they are in, and a name for
// every control.

import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { initSettingsPage } from "../src/desktop-settings/settings";
import { initOptionsPage } from "../src/options/options";
import { initPermissionPage } from "../src/permission/permission";
import { createSpeechPage } from "../src/speech/speech";

const never = () => new Promise<never>(() => undefined);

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
        connect: () => ({ readyState: 0, send() {}, close() {}, onopen: null, onmessage: null, onclose: null, onerror: null }),
        queryMicrophone: never,
        createRecognizer: () => ({ on: () => () => undefined, getRecognitionId: () => 0 }) as never,
      }),
  },
};

/** Puts the real page's body into the test's document. */
function open(html: string): void {
  const text = readFileSync(join(__dirname, "..", "src", html), "utf8");
  document.documentElement.removeAttribute("lang");
  document.body.innerHTML = /<body[^>]*>([\s\S]*)<\/body>/.exec(text)![1]!.replace(/<script[\s\S]*?<\/script>/g, "");
}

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
