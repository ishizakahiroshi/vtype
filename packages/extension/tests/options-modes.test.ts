// The options page's recording settings, input mode and replacement table.

import { readFileSync } from "node:fs";
import { join } from "node:path";
import { Window } from "happy-dom";
import { describe, expect, it, vi } from "vitest";
import { MAX_REPLACEMENT_RULES } from "vtype-core";
import { formatReplacementText, initOptionsPage, parseReplacementText } from "../src/options/options";
import {
  DIAGNOSTICS_KEY,
  INPUT_MODE_KEY,
  JAPANESE_SPACES_KEY,
  MIC_DISPLAY_KEY,
  REPLACEMENTS_KEY,
  TRIGGER_KEY,
  type StorageView,
} from "../src/shared/settings";
import { translate } from "../src/shared/i18n";
import { settle, stubStorage } from "./stub-storage";

const html = readFileSync(join(__dirname, "..", "src", "options", "options.html"), "utf8");
const body = html.slice(html.indexOf("<body>") + 6, html.indexOf("<script"));

function mount(): void {
  document.body.innerHTML = body;
}

const element = (id: string): HTMLElement => document.getElementById(id)!;

async function openOptions(storage: StorageView | null, language = "en"): Promise<void> {
  mount();
  initOptionsPage({ storage, language });
  await settle();
}

async function saveTable(): Promise<void> {
  element("repl-save").click();
  await settle();
}

const radio = (id: string): HTMLInputElement => document.getElementById(id) as HTMLInputElement;
const text = (): HTMLTextAreaElement => document.getElementById("repl-text") as HTMLTextAreaElement;
const status = (): string => document.getElementById("status")?.textContent ?? "";

describe("parseReplacementText", () => {
  it("reads one rule per line and reports the lines it could not read", () => {
    const parsed = parseReplacementText("ぶいたいぷ => vtype\n\nno arrow here\n => nothing left\nGitHub=>GitHub\n");
    expect(parsed.rules).toEqual([
      { from: "ぶいたいぷ", to: "vtype" },
      { from: "GitHub", to: "GitHub" },
    ]);
    expect(parsed.badLines).toEqual([3, 4]);
    expect(parsed.truncated).toBe(false);
  });

  it("keeps the first of two rules for the same word and stops at the limit", () => {
    expect(parseReplacementText("a => 1\nA => 2").rules).toEqual([{ from: "a", to: "1" }]);
    const many = Array.from({ length: MAX_REPLACEMENT_RULES + 5 }, (_, i) => `w${i} => W${i}`).join("\n");
    const parsed = parseReplacementText(many);
    expect(parsed.rules).toHaveLength(MAX_REPLACEMENT_RULES);
    expect(parsed.truncated).toBe(true);
    expect(parseReplacementText(formatReplacementText(parsed.rules)).truncated).toBe(false);
  });

  it("reports later duplicates by physical line and allows an empty target", () => {
    const parsed = parseReplacementText(" Drop => \r\n\r\nDROP => x\nbad\ndrop=>\na=>b=>c");
    expect(parsed.rules).toEqual([{ from: "Drop", to: "" }, { from: "a", to: "b=>c" }]);
    expect(parsed.duplicateLines).toEqual([3, 5]);
    expect(parsed.badLines).toEqual([4]);
  });

  it("formats what it parses back into the same lines", () => {
    const rules = [
      { from: "a", to: "b" },
      { from: "しー", to: "C" },
    ];
    expect(parseReplacementText(formatReplacementText(rules)).rules).toEqual(rules);
  });
});

describe("the options page", () => {
  it("keeps hover and its hint when switching to click fails", async () => {
    const store = stubStorage({ sync: { [TRIGGER_KEY]: "hover" } });
    vi.spyOn(store.view.sync!, "set").mockRejectedValueOnce(new Error("write refused"));
    await openOptions(store.view);
    expect(radio("hover").checked).toBe(true);
    radio("click").click();
    expect(radio("click").checked).toBe(false);
    await settle();
    expect(store.sync[TRIGGER_KEY]).toBe("hover");
    expect(radio("click").checked).toBe(false);
    expect(radio("hover").checked).toBe(true);
    expect(element("click-hint").hidden).toBe(true);
    expect(element("hover-hint").hidden).toBe(false);
    expect(status()).toBe(translate("optionsTriggerSaveFailed", "en", { mode: translate("optionsHoverLabel", "en") }));
    expect(element("trigger-status").textContent).toBe(status());
    expect(element("status").className).toBe("err");
    radio("click").click();
    await settle();
    expect(radio("click").checked).toBe(true);
    expect(element("trigger-status").textContent).toBe("");
    expect(status()).toBe("Saved.");
  });

  it("distinguishes a missing key from an unreadable setting, including after a failed write", async () => {
    const store = stubStorage();
    await openOptions(store.view);
    expect(radio("click").checked).toBe(true);
    await store.view.sync!.set({ [TRIGGER_KEY]: "hover" });
    store.view.sync = stubStorage({}, true).view.sync;
    radio("click").click();
    await settle();
    expect(document.querySelector("[name=trigger]:checked")).toBeNull();
    expect(status()).toBe(translate("optionsTriggerUnknown", "en"));
    for (const storage of [null, store.view, { sync: { get() {}, set() {} } }]) {
      await openOptions(storage, "ja");
      expect(document.querySelector("[name=trigger]:checked")).toBeNull();
      expect(element("click-hint").hidden).toBe(true);
      expect(element("trigger-status").textContent).toBe(translate("optionsTriggerUnknown", "ja"));
    }
  });

  it("does not report success without a matching stored value or change event", async () => {
    const store = stubStorage({ sync: { [TRIGGER_KEY]: "hover" } });
    store.view.sync!.set = () => undefined;
    store.view.local!.set = () => undefined;
    await openOptions(store.view);
    radio("click").click();
    await settle();
    expect(radio("hover").checked).toBe(true);
    expect(element("status").className).toBe("err");
    text().value = "keep => draft";
    await saveTable();
    expect(status()).toBe(translate("optionsReplNotSaved", "en"));
    expect(element("repl-count").textContent).toBe("0 saved");
  });

  it("follows newer changes even before initial reads settle, without resetting drafts", async () => {
    const store = stubStorage();
    mount();
    initOptionsPage({ storage: store.view, language: "en" });
    text().value = "draft";
    text().setSelectionRange(1, 3);
    radio("site-input").value = "example.test";
    await store.view.sync!.set({
      [TRIGGER_KEY]: "hover",
      [MIC_DISPLAY_KEY]: "hover",
      [INPUT_MODE_KEY]: "en",
      [JAPANESE_SPACES_KEY]: false,
      [DIAGNOSTICS_KEY]: true,
    });
    await settle();
    for (const id of ["hover", "display-hover", "mode-en", "diag"]) expect(radio(id).checked, id).toBe(true);
    expect(radio("ja-spaces").checked).toBe(false);
    expect(element("hover-hint").hidden).toBe(false);
    expect(element("display-all-hint").hidden).toBe(true);
    expect(element("mode-en-hint").hidden).toBe(false);
    await store.view.local!.set({ [TRIGGER_KEY]: "click", [REPLACEMENTS_KEY]: [{ from: "a", to: "b" }] });
    expect(radio("hover").checked).toBe(true);
    await store.view.sync!.set({ [TRIGGER_KEY]: undefined });
    expect(radio("click").checked).toBe(true);
    expect(element("hover-hint").hidden).toBe(true);
    expect(element("click-hint").hidden).toBe(false);
    expect(text().value).toBe("draft");
    expect([text().selectionStart, text().selectionEnd]).toEqual([1, 3]);
    expect(radio("site-input").value).toBe("example.test");
    expect(element("repl-count").textContent).toBe("1 saved");
  });

  it("shows the stored mode and stores the one that is chosen", async () => {
    const store = stubStorage({ sync: { [INPUT_MODE_KEY]: "en" } });
    mount();
    initOptionsPage({ storage: store.view, language: "en" });
    await settle();
    expect(radio("mode-en").checked).toBe(true);

    radio("mode-kana").checked = true;
    radio("mode-kana").dispatchEvent(new Event("change"));
    await settle();
    expect(store.sync[INPUT_MODE_KEY]).toBe("kana");
    expect(status()).toBe("Saved.");
  });

  it("follows a mode changed elsewhere (the desktop app's tray)", async () => {
    const store = stubStorage();
    mount();
    initOptionsPage({ storage: store.view, language: "en" });
    await settle();
    expect(radio("mode-normal").checked).toBe(true);
    await store.view.sync!.set({ [INPUT_MODE_KEY]: "kana" });
    expect(radio("mode-kana").checked).toBe(true);
  });

  it("blocks the entire save until every line is valid, then persists the corrected table", async () => {
    const store = stubStorage({ local: { [REPLACEMENTS_KEY]: [{ from: "old", to: "value" }] } });
    const write = vi.spyOn(store.view.local!, "set");
    await openOptions(store.view);
    const bad = element("repl-bad");
    const tooMany = Array.from({ length: MAX_REPLACEMENT_RULES + 1 }, (_, i) => "w" + i + " =>").join("\n");
    for (const [draft, message] of [
      ["ぶいたいぷ => vtype\nbroken line", translate("optionsReplBadLines", "en", { lines: "2" })],
      ["word => a\n WORD => b", translate("optionsReplDuplicateLines", "en", { lines: "2" })],
      [tooMany, translate("optionsReplTooMany", "en", { max: MAX_REPLACEMENT_RULES })],
    ]) {
      text().value = draft;
      await saveTable();
      expect(write).not.toHaveBeenCalled();
      expect(store.local[REPLACEMENTS_KEY]).toEqual([{ from: "old", to: "value" }]);
      expect(text().value).toBe(draft);
      expect(bad.hidden).toBe(false);
      expect(bad.textContent).toContain(message);
      expect(text().getAttribute("aria-invalid")).toBe("true");
      expect(status()).toBe(translate("optionsReplNotSaved", "en"));
      expect(element("status").className).toBe("err");
      expect(element("repl-count").textContent).toBe("1 saved");
    }
    text().value = "ぶいたいぷ => vtype";
    await saveTable();
    expect(write).toHaveBeenCalledTimes(1);
    expect(store.local[REPLACEMENTS_KEY]).toEqual([{ from: "ぶいたいぷ", to: "vtype" }]);
    expect(element("repl-count").textContent).toBe("1 saved");
    expect(bad.hidden).toBe(true);
    expect(text().hasAttribute("aria-invalid")).toBe(false);
    expect(status()).toBe("Saved.");

    mount();
    initOptionsPage({ storage: store.view, language: "en" });
    await settle();
    expect(text().value).toBe("ぶいたいぷ => vtype");
    expect(document.getElementById("repl-count")?.textContent).toBe("1 saved");
  });

  it("follows a clean table, accepts blank targets, and never reports a newer draft as saved", async () => {
    const store = stubStorage();
    await openOptions(store.view);
    await store.view.local!.set({ [REPLACEMENTS_KEY]: [{ from: "other", to: "tab" }] });
    expect(text().value).toBe("other => tab");
    // Let the user undo the edit before the storage notification arrives.
    const set = store.view.local!.set;
    store.view.local!.set = async (items) => {
      await Promise.resolve();
      await set(items);
    };
    text().value = "drop =>";
    element("repl-save").click();
    text().value = "other => tab";
    text().dispatchEvent(new Event("input"));
    await settle();
    expect(store.local[REPLACEMENTS_KEY]).toEqual([{ from: "drop", to: "" }]);
    expect(text().value).toBe("other => tab");
    expect(status()).not.toBe("Saved.");
    await store.view.local!.set({ [REPLACEMENTS_KEY]: [] });
    expect(text().value).toBe("other => tab");
    expect(element("repl-count").textContent).toBe("0 saved");
  });

  it("[Issue #5] ticks Japanese spaces when nothing is stored, and stores it switched off", async () => {
    const store = stubStorage();
    mount();
    initOptionsPage({ storage: store.view, language: "ja" });
    await settle();
    const box = radio("ja-spaces");
    expect(box.checked).toBe(true);
    expect(document.getElementById("ja-spaces-label")?.textContent).toBe(translate("optionsJaSpacesLabel", "ja"));
    expect(document.getElementById("ja-spaces-label")?.textContent).toBe("日本語の不要な空白を除去する");

    box.checked = false;
    box.dispatchEvent(new Event("change"));
    await settle();
    expect(store.sync[JAPANESE_SPACES_KEY]).toBe(false);
    expect(status()).toBe(translate("optionsSaved", "ja"));

    mount();
    initOptionsPage({ storage: store.view, language: "en" });
    await settle();
    expect(radio("ja-spaces").checked).toBe(false);
  });

  it("[Issue #5] puts the box back when Japanese spaces cannot be stored", async () => {
    const store = stubStorage({}, true);
    mount();
    initOptionsPage({ storage: store.view, language: "en" });
    await settle();
    const box = radio("ja-spaces");
    expect(box.checked).toBe(true);
    box.checked = false;
    box.dispatchEvent(new Event("change"));
    await settle();
    expect(box.checked).toBe(true);
    expect(status()).not.toBe("Saved.");
  });

  it("keeps a draft and the saved count when only the write fails", async () => {
    const store = stubStorage({ local: { [REPLACEMENTS_KEY]: [{ from: "old", to: "entry" }] } });
    await openOptions(store.view);
    const write = vi.spyOn(store.view.local!, "set").mockRejectedValue(new Error("full"));
    text().value = "new => entry\ndrop =>";
    await saveTable();
    expect(write).toHaveBeenCalledTimes(1);
    expect(text().value).toBe("new => entry\ndrop =>");
    expect(element("repl-count").textContent).toBe("1 saved");
    expect(status()).toBe(translate("optionsReplNotSaved", "en"));
  });

  it("says so when the table cannot be saved", async () => {
    const store = stubStorage({}, true);
    mount();
    initOptionsPage({ storage: store.view, language: "en" });
    await settle();
    text().value = "a => b";
    document.getElementById("repl-save")!.click();
    await settle();
    expect(text().value).toBe("a => b");
    expect(status()).not.toBe("Saved.");
    expect(status()).toBe(translate("optionsReplNotSaved", "en"));
  });
});

// WCAG relative luminance for the opaque sRGB colours in options.html.
function luminance(hex: string): number {
  expect(hex).toMatch(/^#[\da-f]{6}$/i);
  const [r, g, b] = hex.slice(1).match(/../g)!.map((pair) => {
    const c = parseInt(pair, 16) / 255;
    return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

it.each(["light", "dark"])("keeps links and feedback at 4.5:1 in %s mode", (prefersColorScheme) => {
  const win = new Window({ settings: { device: { prefersColorScheme } } });
  try {
    const doc = win.document;
    // happy-dom has no default link colour. Model it so an unstyled link fails in dark mode.
    doc.head.innerHTML = "<style>a { color: #0000ee; }</style>" + html.slice(html.indexOf("<style>"), html.indexOf("</head>"));
    doc.body.innerHTML = body;
    doc.getElementById("desktop-install-link")!.setAttribute("href", "#desktop");
    const bg = luminance(win.getComputedStyle(doc.body).backgroundColor || "#ffffff");
    for (const selector of ["#desktop-install-link", "#status.ok", "#status.err", "#repl-bad", "#trigger-status"]) {
      doc.getElementById("status")!.className = selector.split(".")[1] ?? "";
      const fg = luminance(win.getComputedStyle(doc.querySelector(selector)!).color);
      expect((Math.max(bg, fg) + 0.05) / (Math.min(bg, fg) + 0.05), selector).toBeGreaterThanOrEqual(4.5);
    }
  } finally {
    win.close();
  }
});
