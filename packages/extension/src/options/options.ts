// Settings page (C7e), registered as `options_ui` in the manifest.
//
// Open pages follow storage changes (shared/settings.ts). Show the actual recording
// trigger even after a failed write, since hover mode can start the mic without a click.
//
// Render excluded sites from storage. Each entry is normalized into the shape
// the content script matches on (`https://example.com` or `*.example.com`).
//
// Built and worded like the permission page (src/permission/): one classic bundle, an HTML
// page with empty elements, and the text filled in here from the browser's language.
// The text itself lives in `_locales/` (one file per language) and is read through shared/i18n.

import { isInputMode, type InputMode, type ReplacementRule } from "vtype-core";
import { renderAbout } from "../shared/about";
import { pageLang, translator } from "../shared/i18n";
import { bugReportUrl, describeBrowser, describeOs } from "../shared/report";
import { clearDiagLog, formatDiagLog, readDiagLog, watchDiagLog, type DiagEntry } from "../shared/diagnostics";
import {
  clearOffsets,
  extensionStorage,
  isMicDisplay,
  isTriggerMode,
  normalizeExclusion,
  readDiagnostics,
  readExcludedSites,
  readInputMode,
  readMicDisplay,
  readRemoveJapaneseSpaces,
  readStoredReplacements,
  readStoredTrigger,
  watchDiagnostics,
  watchExcludedSites,
  watchInputMode,
  watchMicDisplay,
  watchRemoveJapaneseSpaces,
  watchReplacements,
  watchTrigger,
  withExcluded,
  withoutExclusionEntry,
  writeDiagnostics,
  writeExcludedSites,
  writeInputMode,
  writeMicDisplay,
  writeRemoveJapaneseSpaces,
  writeReplacements,
  writeTrigger,
  type ExcludedSites,
  type MicDisplay,
  type StorageView,
  type TriggerMode,
} from "../shared/settings";

export interface OptionsPageOptions {
  doc?: Document;
  /** chrome.storage by default; null means the saved trigger is unknown and settings cannot be saved. */
  storage?: StorageView | null;
  language?: string;
  /** Opens a web page in a new tab. Default: window.open. */
  openUrl?: (url: string) => void;
  /** The extension's version. Default: the manifest's. */
  version?: string;
}

/** Where the options page points to the desktop app, which is a separate app (standalone plan C6). */
export const DESKTOP_INSTALL_URL = "https://github.com/ishizakahiroshi/vtype#desktop";

function manifestVersion(): string {
  const runtime = (globalThis as { chrome?: { runtime?: { getManifest?: () => { version?: string } } } }).chrome
    ?.runtime;
  return runtime?.getManifest?.().version ?? "";
}

// The replacement table as text lives in shared/replacement-text.ts (the desktop app's settings
// page uses it too); re-exported for this page's callers and tests.
export {
  REPLACEMENT_ARROW,
  formatReplacementText,
  parseReplacementText,
  type ParsedReplacements,
} from "../shared/replacement-text";
import { formatReplacementText, parseReplacementText, replacementError } from "../shared/replacement-text";

function setText(doc: Document, id: string, text: string, className?: string): void {
  const el = doc.getElementById(id);
  if (el === null) return;
  el.textContent = text;
  if (className !== undefined) el.className = className;
}

export function initOptionsPage(options: OptionsPageOptions = {}): void {
  const doc = options.doc ?? document;
  const storage = options.storage !== undefined ? options.storage : extensionStorage();
  const t = translator(options.language ?? globalThis.navigator?.language);

  doc.documentElement.lang = pageLang(options.language ?? globalThis.navigator?.language);
  doc.title = t("optionsTitle");
  setText(doc, "title", t("optionsTitle"));
  setText(doc, "lead", t("optionsLead"));
  setText(doc, "legend", t("optionsLegend"));
  setText(doc, "click-label", t("optionsClickLabel"));
  setText(doc, "click-hint", t("optionsClickHint"));
  setText(doc, "hover-label", t("optionsHoverLabel"));
  setText(doc, "hover-hint", t("optionsHoverHint"));
  setText(doc, "display-legend", t("optionsDisplayLegend"));
  setText(doc, "display-all-label", t("optionsDisplayAllLabel"));
  setText(doc, "display-all-hint", t("optionsDisplayAllHint"));
  setText(doc, "display-hover-label", t("optionsDisplayHoverLabel"));
  setText(doc, "display-hover-hint", t("optionsDisplayHoverHint"));
  setText(doc, "sites-title", t("optionsSitesTitle"));
  setText(doc, "sites-lead", t("optionsSitesLead"));
  setText(doc, "site-add", t("optionsSitesAdd"));
  setText(doc, "diag-title", t("optionsDiagTitle"));
  setText(doc, "diag-lead", t("optionsDiagLead"));
  setText(doc, "diag-label", t("optionsDiagLabel"));
  setText(doc, "diag-hint", t("optionsDiagHint"));
  setText(doc, "diag-copy", t("optionsDiagCopy"));
  setText(doc, "diag-clear", t("optionsDiagClear"));
  setText(doc, "positions-title", t("optionsPositionsTitle"));
  setText(doc, "positions-lead", t("optionsPositionsLead"));
  setText(doc, "reset", t("optionsReset"));

  function radioGroup(ids: readonly string[]): HTMLInputElement[] {
    return ids.map((id) => doc.getElementById(id)).filter((el): el is HTMLInputElement => el instanceof HTMLInputElement);
  }

  type Watch<T> = (s: StorageView | null, onChange: (value: T) => void) => void;

  /** A change event is newer than an outstanding read, even on the page that wrote it. */
  function wireSetting<T>(
    read: (s: StorageView | null) => Promise<T | null>,
    write: (s: StorageView | null, value: T) => Promise<boolean>,
    watch: Watch<T>,
    show: (value: T | null) => void,
    trigger = false,
  ): (value: T) => Promise<void> {
    let revision = 0;
    let saved: T | null = null;
    const display = (value: T | null, failed = false): void => {
      saved = value;
      show(value);
      if (trigger) {
        const previous = doc.getElementById("trigger-status")?.textContent;
        let warning = "";
        if (value === null) warning = t("optionsTriggerUnknown");
        else if (failed) {
          const mode = value === "hover" ? t("optionsHoverLabel") : t("optionsClickLabel");
          warning = t("optionsTriggerSaveFailed", { mode });
        }
        setText(doc, "trigger-status", warning);
        if (warning) setText(doc, "status", warning, "err");
        else if (previous && previous === doc.getElementById("status")?.textContent) setText(doc, "status", "", "");
      } else if (failed) {
        setText(doc, "status", t("optionsFailed"), "err");
      }
    };
    show(null);
    watch(storage, (value) => {
      revision++;
      display(value);
    });
    void read(storage).then((value) => {
      if (revision === 0) display(value);
    });
    return async (wanted) => {
      const start = ++revision;
      // Do not suggest that hovering has stopped recording while the write is pending.
      show(saved);
      const ok = await write(storage, wanted);
      const result = start === revision ? await read(storage) : saved;
      const actual = start === revision ? result : saved;
      const confirmed = ok && actual === wanted;
      display(actual, !confirmed);
      if (confirmed) setText(doc, "status", t("optionsSaved"), "ok");
    };
  }

  function wireChoice<T extends string>(
    ids: readonly string[],
    isValue: (v: unknown) => v is T,
    read: (s: StorageView | null) => Promise<T | null>,
    write: (s: StorageView | null, v: T) => Promise<boolean>,
    watch: Watch<T>,
  ): void {
    const radios = radioGroup(ids);
    if (!radios.length) return;
    const choose = wireSetting(read, write, watch, (value) => {
      for (const radio of radios) {
        radio.checked = radio.value === value;
        const hint = doc.getElementById(`${radio.id}-hint`);
        if (hint) hint.hidden = !radio.checked;
      }
    }, ids.includes("click"));
    for (const radio of radios) {
      radio.addEventListener("change", () => {
        if (radio.checked && isValue(radio.value)) void choose(radio.value);
      });
    }
  }

  function wireCheckbox(
    id: string,
    read: (s: StorageView | null) => Promise<boolean>,
    write: (s: StorageView | null, v: boolean) => Promise<boolean>,
    watch: Watch<boolean>,
  ): void {
    const box = doc.getElementById(id);
    if (!(box instanceof HTMLInputElement)) return;
    const choose = wireSetting(read, write, watch, (on) => { box.checked = on === true; });
    box.addEventListener("change", () => void choose(box.checked));
  }

  wireChoice<TriggerMode>(["click", "hover"], isTriggerMode, readStoredTrigger, writeTrigger, watchTrigger);
  wireChoice<MicDisplay>(
    ["display-all", "display-hover"],
    isMicDisplay,
    readMicDisplay,
    writeMicDisplay,
    watchMicDisplay,
  );

  // ---- input mode and replacement table (native plan C2) ---------------------------------

  setText(doc, "mode-legend", t("optionsModeLegend"));
  setText(doc, "mode-lead", t("optionsModeLead"));
  setText(doc, "mode-normal-label", t("optionsModeNormalLabel"));
  setText(doc, "mode-normal-hint", t("optionsModeNormalHint"));
  setText(doc, "mode-en-label", t("optionsModeEnLabel"));
  setText(doc, "mode-en-hint", t("optionsModeEnHint"));
  setText(doc, "mode-kana-label", t("optionsModeKanaLabel"));
  setText(doc, "mode-kana-hint", t("optionsModeKanaHint"));
  setText(doc, "repl-title", t("optionsReplTitle"));
  setText(doc, "repl-lead", t("optionsReplLead"));
  setText(doc, "repl-save", t("optionsReplSave"));

  const modeIds = ["mode-normal", "mode-en", "mode-kana"];
  wireChoice<InputMode>(modeIds, isInputMode, readInputMode, writeInputMode, watchInputMode);

  // Japanese spaces (Issue #5): on unless the user switched it off. Takes effect from the next
  // recording, like the mode.
  setText(doc, "ja-spaces-label", t("optionsJaSpacesLabel"));
  setText(doc, "ja-spaces-hint", t("optionsJaSpacesHint"));
  wireCheckbox("ja-spaces", readRemoveJapaneseSpaces, writeRemoveJapaneseSpaces, watchRemoveJapaneseSpaces);

  const replText = doc.getElementById("repl-text");
  const replBad = doc.getElementById("repl-bad");
  const replSave = doc.getElementById("repl-save");
  if (replText instanceof HTMLTextAreaElement && replSave instanceof HTMLButtonElement) {
    replText.placeholder = t("optionsReplPlaceholder");
    let savedText: string | null = null;
    let cleanText = "";
    let revision = 0;
    const showRules = (rules: ReplacementRule[]): void => {
      revision++;
      const next = formatReplacementText(rules);
      if (savedText === next) return;
      // Never replace edits during a save, even if the user typed the previous text again.
      if (!replSave.disabled && replText.value === cleanText && cleanText !== next) replText.value = next;
      savedText = next;
      cleanText = next;
      setText(doc, "repl-count", t("optionsReplCount", { count: rules.length }));
    };
    watchReplacements(storage, showRules);
    void readStoredReplacements(storage).then((rules) => {
      if (revision === 0 && rules !== null) showRules(rules);
    });

    const feedback = (message: string, invalid = false): void => {
      if (invalid) replText.setAttribute("aria-invalid", "true");
      else replText.removeAttribute("aria-invalid");
      if (replBad) {
        replBad.textContent = message;
        replBad.hidden = !message;
      }
      if (message) setText(doc, "status", t("optionsReplNotSaved"), "err");
    };
    replText.addEventListener("input", () => {
      feedback("");
      const status = doc.getElementById("status")?.textContent;
      if (status === t("optionsSaved") || status === t("optionsReplNotSaved")) setText(doc, "status", "", "");
    });
    replSave.addEventListener("click", async () => {
      const draft = replText.value;
      const parsed = parseReplacementText(draft);
      const issue = replacementError(parsed, t);
      if (issue) return feedback(issue, true);
      const { rules } = parsed;
      if (savedText === null) return feedback(t("optionsReplNotSaved"));

      feedback("");
      const start = revision;
      replSave.disabled = true;
      const ok = await writeReplacements(storage, rules);
      if (ok && start === revision) {
        const actual = await readStoredReplacements(storage);
        if (actual && start === revision) showRules(actual);
      }
      replSave.disabled = false;
      if (!ok || savedText !== formatReplacementText(rules)) return feedback(t("optionsReplNotSaved"));
      if (replText.value === draft) {
        cleanText = draft;
        setText(doc, "status", t("optionsSaved"), "ok");
      }
    });
  }

  // ---- C9: the sites vtype stays off on --------------------------------------------------

  const siteInput = doc.getElementById("site-input");
  const siteList = doc.getElementById("site-list");
  const siteEmpty = doc.getElementById("site-empty");
  if (siteInput instanceof HTMLInputElement) siteInput.placeholder = t("optionsSitesPlaceholder");

  let sites: ExcludedSites = [];

  function renderSites(next: ExcludedSites): void {
    sites = next;
    if (siteEmpty !== null) {
      siteEmpty.textContent = t("optionsSitesEmpty");
      siteEmpty.hidden = next.length > 0;
    }
    if (siteList === null) return;
    siteList.replaceChildren();
    for (const site of next) {
      const row = doc.createElement("li");
      const label = doc.createElement("span");
      label.className = "site";
      label.textContent = site;
      const remove = doc.createElement("button");
      remove.type = "button";
      remove.textContent = t("optionsSitesRemove");
      remove.addEventListener("click", () => {
        void save(withoutExclusionEntry(sites, site), t("optionsSitesRemoved", { site }));
      });
      row.append(label, remove);
      siteList.append(row);
    }
  }

  /** Store the list and say what happened. The list on screen only follows a write that went through. */
  async function save(next: ExcludedSites, message: string): Promise<void> {
    const ok = await writeExcludedSites(storage, next);
    if (!ok) {
      // Nothing was stored, so the page must not show a list the extension has not got.
      setText(doc, "status", t("optionsSitesFailed"), "err");
      return;
    }
    renderSites(next);
    setText(doc, "status", message, "ok");
  }

  renderSites([]);
  void readExcludedSites(storage).then(renderSites);
  // Another tab, another device, or the panel's own "don't use vtype on this site".
  watchExcludedSites(storage, renderSites);

  doc.getElementById("site-form")?.addEventListener("submit", (e) => {
    e.preventDefault();
    if (!(siteInput instanceof HTMLInputElement)) return;
    const typed = siteInput.value;
    const pattern = normalizeExclusion(typed);
    if (pattern === null) {
      // Said plainly instead of stored: an entry that matches nothing looks like a bug later.
      setText(doc, "status", t("optionsSitesBadInput"), "err");
      return;
    }
    siteInput.value = "";
    void save(withExcluded(sites, pattern), t("optionsSitesAdded", { site: pattern }));
  });

  // ---- the diagnostic log (off by default; shared/diagnostics.ts) --------------------------
  //
  // The log is written by the background and read here. It holds no transcript, so showing it
  // in full is safe; "copy" exists because the point of the log is to be handed to someone.

  const diagLog = doc.getElementById("diag-log");
  const diagEmpty = doc.getElementById("diag-empty");
  let diagText = "";

  function renderDiag(entries: readonly DiagEntry[]): void {
    diagText = formatDiagLog(entries);
    if (diagEmpty !== null) {
      diagEmpty.textContent = t("optionsDiagEmpty");
      diagEmpty.hidden = entries.length > 0;
    }
    if (diagLog === null) return;
    diagLog.textContent = diagText;
    diagLog.hidden = entries.length === 0;
  }

  renderDiag([]);
  void readDiagLog(storage).then(renderDiag);
  // A recording happens on another tab, so the page has to follow the log rather than read it once.
  watchDiagLog(storage, renderDiag);

  wireCheckbox("diag", readDiagnostics, writeDiagnostics, watchDiagnostics);

  doc.getElementById("diag-copy")?.addEventListener("click", () => {
    const clipboard = (doc.defaultView?.navigator as { clipboard?: { writeText(t: string): Promise<void> } } | undefined)
      ?.clipboard;
    if (clipboard === undefined) {
      setText(doc, "status", t("optionsDiagCopyFailed"), "err");
      return;
    }
    void clipboard
      .writeText(diagText)
      .then(() => setText(doc, "status", t("optionsDiagCopied"), "ok"))
      .catch(() => setText(doc, "status", t("optionsDiagCopyFailed"), "err"));
  });

  doc.getElementById("diag-clear")?.addEventListener("click", () => {
    void clearDiagLog(storage).then(() => {
      renderDiag([]);
      setText(doc, "status", t("optionsDiagCleared"), "ok");
    });
  });

  // ---- the desktop app (standalone plan C6) ------------------------------------------------
  //
  // A separate app that does not need this extension: one line and a link to how to get it.

  setText(doc, "desktop-title", t("optionsDesktopTitle"));
  setText(doc, "desktop-lead", t("optionsDesktopLead"));
  setText(doc, "desktop-install-link", t("optionsDesktopInstallLink"));
  const installLink = doc.getElementById("desktop-install-link");
  if (installLink instanceof HTMLAnchorElement) installLink.href = DESKTOP_INSTALL_URL;

  // ---- report a problem (native plan C2) ------------------------------------------------
  //
  // Opens GitHub's issue form with the version, OS and browser filled in. Nothing is sent: the
  // user sees the form and decides.

  setText(doc, "diag-report-note", t("optionsDiagReportNote"));
  setText(doc, "report-title", t("optionsReportTitle"));
  setText(doc, "report-lead", t("optionsReportLead"));
  setText(doc, "report-open", t("optionsReportOpen"));
  doc.getElementById("report-open")?.addEventListener("click", () => {
    const nav = doc.defaultView?.navigator as Parameters<typeof describeOs>[0];
    const url = bugReportUrl({
      surface: "extension",
      version: options.version ?? manifestVersion(),
      os: describeOs(nav),
      browser: describeBrowser(nav),
    });
    const open = options.openUrl ?? ((u: string) => void doc.defaultView?.open(u, "_blank", "noopener"));
    open(url);
  });

  // C7f: forget every dragged mic position. Open pages hear about it through
  // chrome.storage.onChanged and put their mic back without being reloaded.
  doc.getElementById("reset")?.addEventListener("click", () => {
    if (storage === null) {
      setText(doc, "status", t("optionsResetFailed"), "err");
      return;
    }
    void clearOffsets(storage).then((count) => {
      setText(doc, "status", count === 0 ? t("optionsResetNone") : t(count === 1 ? "optionsResetDoneOne" : "optionsResetDoneMany", { count }), "ok");
    });
  });

  // About vtype: the version, where the voice goes (the words of the microphone page), the
  // developer, the source and the licences.
  const about = doc.getElementById("about");
  if (about !== null) {
    renderAbout(about, t, { version: options.version ?? manifestVersion(), voice: t("permissionPrivacy") });
  }
}

if (typeof document !== "undefined" && document.getElementById("click") !== null) initOptionsPage();
