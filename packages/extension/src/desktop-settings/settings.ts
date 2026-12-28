// The desktop app's settings page (standalone plan C5).
//
// Served by the desktop app on 127.0.0.1 next to the speech page and opened from its tray in its
// own Chrome. It reads and changes the desktop app's config.json through `api/config` (same
// directory, same per-start token): the input mode, whether the spaces between Japanese words are
// removed, the replacement table, and the desktop app's own settings (shortcut, the icon, how text
// goes in), and the templates the floating mic's top-left button puts in. The words are mostly the
// extension's options page's (`optionsMode*`, `optionsJaSpaces*`, `optionsRepl*`, `optionsNative*`),
// so a language added once covers both; the templates are the
// desktop app's alone (`settings_templates*`).
//
// Every change reads the config as the desktop app has it now, makes its one change to that, sends
// the whole config and shows what the desktop app answers with, which is the config as applied
// (the desktop app keeps what the page does not edit, such as the icon's position and the
// consent). The desktop app changes the config itself while the page is open (the templates
// menu, the tray's mode), so a change made to what the page read earlier would put those back.
//
// Starting at sign-in is the OS's, not config.json's, so it has `api/autostart` of its own: read
// when the page opens (the field stays hidden when it cannot be), and switched by the same save
// button only when the checkbox was changed. The Microsoft Store build cannot switch it back once
// the user or a policy switched it in Windows; the checkbox is then locked and says where to go.
//
// There is one settings window: every "open settings" starts a new one (Chrome has no way to
// bring an `--app` window back), so a window that opens tells the others over a
// BroadcastChannel, and the older ones hand it what they hold unsaved and close.

import { isInputMode, type InputMode } from "vtype-core";
import { renderAbout, type AboutLink } from "../shared/about";
import { pageLang, translator } from "../shared/i18n";
import { isNativeConfig, type NativeConfig } from "../shared/native-messages";
import { formatReplacementText, parseReplacementText } from "../shared/replacement-text";

type Fetch = (url: string, init?: { method?: string; headers?: Record<string, string>; body?: string }) => Promise<{
  ok: boolean;
  status?: number;
  headers?: { get(name: string): string | null };
  json(): Promise<unknown>;
}>;

export interface SettingsPageOptions {
  doc?: Document;
  language?: string;
  /** The page's own URL (the API sits next to it). Default: location.href. */
  href?: string;
  fetch?: Fetch;
  /** Where settings windows meet (`SETTINGS_CHANNEL`). None by default: the page script passes one. */
  channel?: SettingsChannel | null;
  /** Closes this window. Default: window.close(). */
  close?: () => void;
  /** When this window opened, to tell the newer of two. Default: now. */
  openedAt?: number;
  /** In-memory API credential embedded by the desktop app's server. Default: its bootstrap global. */
  sessionKey?: string;
  /** Shared per-start key for messages between settings windows. Default: its bootstrap global. */
  channelKey?: string;
}

/** The BroadcastChannel settings windows find each other on (the settings profile only). */
export const SETTINGS_CHANNEL = "vtype-settings";

/** The part of a BroadcastChannel the page uses. */
export interface SettingsChannel {
  postMessage(message: unknown): void;
  addEventListener(type: "message", listener: (event: { data: unknown }) => void): void;
}

/** What a settings window holds unsaved, for the newer window that takes over. */
export interface SettingsDraft {
  replacements?: string;
  /** The desktop app's own fields (`NATIVE_FIELDS`), by element id. */
  native?: Record<string, string | boolean>;
  /** Start vtype at sign-in, when the checkbox was changed. */
  autostart?: boolean;
  newTemplate?: string;
  /** A template being edited: the saved text (to find it again) and the text now. */
  editing?: { original: string; text: string };
}

/** The form's fields for the desktop app's own settings (saved with its button). */
const NATIVE_FIELDS = ["nc-hotkey", "nc-icon-visible", "nc-icon-fullscreen", "nc-inject", "nc-terminal-newlines", "nc-send-key", "nc-silence-stop", "nc-beside", "nc-beside-trigger", "nc-beside-chrome"];

type ChannelMessage =
  | { type: "opened"; id: string; at: number; key?: string }
  | { type: "draft"; to: string; draft: SettingsDraft; key?: string };

function isChannelMessage(data: unknown, channelKey?: string): data is ChannelMessage {
  if (typeof data !== "object" || data === null) return false;
  const m = data as Record<string, unknown>;
  if (channelKey !== undefined && m.key !== channelKey) return false;
  if (m.type === "opened") return typeof m.id === "string" && typeof m.at === "number";
  return m.type === "draft" && typeof m.to === "string" && typeof m.draft === "object" && m.draft !== null;
}

interface PageBootstrap {
  sessionKey?: unknown;
  settingsChannel?: unknown;
}

function bootstrap(): PageBootstrap {
  return ((globalThis as { __VTYPE_BOOTSTRAP__?: PageBootstrap }).__VTYPE_BOOTSTRAP__ ?? {}) as PageBootstrap;
}

export interface SettingsPage {
  /** Resolves once the current settings were read (or could not be). */
  readonly loaded: Promise<void>;
  /** Resolves once "About vtype" is shown (with the version, or without when it was not read). */
  readonly about: Promise<void>;
}

/** Same limits as the desktop app's config.rs (`MAX_TEMPLATES`, `MAX_TEMPLATE_CHARS`). */
export const MAX_TEMPLATES = 100;
export const MAX_TEMPLATE_CHARS = 8000;

/** Trimmed, non-empty, cut to length, no duplicates, at most `MAX_TEMPLATES` (as config.rs). */
export function normalizeTemplates(items: readonly string[]): string[] {
  const out: string[] = [];
  for (const item of items) {
    const text = [...item.trim()].slice(0, MAX_TEMPLATE_CHARS).join("").trimEnd();
    if (text !== "" && !out.includes(text) && out.length < MAX_TEMPLATES) out.push(text);
  }
  return out;
}

/** `…/t/<token>/api/<name>` (`config` by default) for a page at `…/t/<token>/settings`. */
export function apiUrl(href: string, name = "config"): string {
  const url = new URL(`api/${name}`, href);
  url.search = "";
  url.hash = "";
  return url.toString();
}

/** What `api/autostart` answers: whether vtype starts at sign-in, and whether this page may switch it. */
interface Autostart {
  readonly enabled: boolean;
  /** False only in the Microsoft Store build, once the user or a policy switched it in Windows. */
  readonly canChange: boolean;
}

function isAutostart(v: unknown): v is Autostart {
  if (typeof v !== "object" || v === null) return false;
  const r = v as Record<string, unknown>;
  return typeof r.enabled === "boolean" && typeof r.canChange === "boolean";
}

/**
 * The template to open for editing: the desktop app opens `…/settings#template-<index>` when the
 * user chose "Edit" in the floating mic's templates menu.
 */
export function templateFromHref(href: string): number | null {
  const m = /#template-(\d+)$/.exec(href);
  return m === null ? null : Number(m[1]);
}

/** The floating mic's size in percent: same limits as the desktop app's overlay_logic.rs. */
export const ICON_SCALE_MIN = 50;
export const ICON_SCALE_MAX = 500;
export const ICON_SCALE_DEFAULT = 100;

/**
 * Seconds from the last new words to the recording stopping (0 = off), when the config has none:
 * the desktop app's config.rs `SILENCE_STOP_DEFAULT`. The choices (off, 1–10) are settings.html's.
 */
export const SILENCE_STOP_DEFAULT = 3;

/** A typed size, whole and within the limits; null when it is not a number (keep what was). */
export function clampIconScale(typed: string): number | null {
  const n = Math.round(Number(typed));
  return typed.trim() === "" || !Number.isFinite(n) ? null : Math.min(ICON_SCALE_MAX, Math.max(ICON_SCALE_MIN, n));
}

export function initSettingsPage(options: SettingsPageOptions = {}): SettingsPage {
  const doc = options.doc ?? document;
  const t = translator(options.language ?? globalThis.navigator?.language);
  const rawFetch: Fetch = options.fetch ?? ((url, init) => globalThis.fetch(url, init));
  const boot = bootstrap();
  const sessionKey = options.sessionKey ?? (typeof boot.sessionKey === "string" ? boot.sessionKey : undefined);
  const channelKey = options.channelKey ?? (typeof boot.settingsChannel === "string" ? boot.settingsChannel : undefined);
  const fetchJson: Fetch = (url, init) => rawFetch(url, {
    ...init,
    headers: { ...(init?.headers ?? {}), ...(sessionKey === undefined ? {} : { "X-Vtype-Session": sessionKey }) },
  });
  const href = options.href ?? globalThis.location?.href ?? "http://127.0.0.1/settings";
  const url = apiUrl(href);
  const autostartUrl = apiUrl(href, "autostart");
  let config: NativeConfig | null = null;
  /** Starting at sign-in as the desktop app last said; null while it could not be read. */
  let autostart: Autostart | null = null;

  const setText = (id: string, text: string, className?: string): void => {
    const el = doc.getElementById(id);
    if (el === null) return;
    el.textContent = text;
    if (className !== undefined) el.className = className;
  };
  const el = <T extends HTMLElement>(id: string, type: new () => T): T | null => {
    const found = doc.getElementById(id);
    return found instanceof type ? found : null;
  };

  doc.documentElement.lang = pageLang(options.language ?? globalThis.navigator?.language);
  doc.title = t("optionsTitle");
  setText("title", t("optionsTitle"));
  setText("resident-hint", t("settings_residentHint", { quit: t("native_trayQuit") }));
  setText("mode-legend", t("optionsModeLegend"));
  setText("mode-lead", t("settings_modeLead"));
  setText("mode-normal-label", t("optionsModeNormalLabel"));
  setText("mode-normal-hint", t("optionsModeNormalHint"));
  setText("mode-en-label", t("optionsModeEnLabel"));
  setText("mode-en-hint", t("optionsModeEnHint"));
  setText("mode-kana-label", t("optionsModeKanaLabel"));
  setText("mode-kana-hint", t("optionsModeKanaHint"));
  setText("ja-spaces-label", t("optionsJaSpacesLabel"));
  setText("ja-spaces-hint", t("optionsJaSpacesHint"));
  setText("repl-title", t("optionsReplTitle"));
  setText("repl-lead", t("optionsReplLead"));
  setText("repl-save", t("optionsReplSave"));
  setText("nc-legend", t("optionsNativeLegend"));
  setText("nc-autostart-label", t("settings_autostart"));
  setText("nc-autostart-hint", t("settings_autostartLocked"));
  setText("nc-hotkey-label", t("optionsNativeHotkey"));
  setText("nc-hotkey-hint", t("optionsNativeHotkeyHint"));
  setText("nc-icon-visible-label", t("optionsNativeIconVisible"));
  setText("nc-icon-fullscreen-label", t("optionsNativeIconFullscreen"));
  setText("nc-icon-scale-label", t("settings_iconScale"));
  setText("nc-icon-scale-reset", t("settings_iconScaleReset"));
  const scaleHint = t("settings_iconScaleHint", { min: ICON_SCALE_MIN, max: ICON_SCALE_MAX });
  setText("nc-icon-scale-hint", scaleHint);
  setText("nc-inject-label", t("optionsNativeInject"));
  setText("nc-inject-auto", t("optionsNativeInjectAuto"));
  setText("nc-inject-type", t("optionsNativeInjectType"));
  setText("nc-inject-paste", t("optionsNativeInjectPaste"));
  setText("nc-terminal-newlines-label", t("settings_terminalNewlines"));
  setText("nc-terminal-newlines-block", t("settings_terminalNewlinesBlock"));
  setText("nc-terminal-newlines-allow", t("settings_terminalNewlinesAllow"));
  setText("nc-terminal-newlines-hint", t("settings_terminalNewlinesHint"));
  setText("nc-send-key-label", t("optionsNativeSendKey"));
  setText("nc-send-enter", t("optionsNativeSendKeyEnter"));
  setText("nc-send-ctrl-enter", t("optionsNativeSendKeyCtrlEnter"));
  setText("nc-send-key-hint", t("optionsNativeSendKeyHint"));
  setText("nc-silence-stop-label", t("settings_silenceStop"));
  for (const option of el("nc-silence-stop", HTMLSelectElement)?.options ?? []) {
    option.textContent =
      option.value === "0" ? t("settings_silenceStopOff") : t("settings_silenceStopSeconds", { sec: option.value });
  }
  setText("nc-silence-stop-hint", t("settings_silenceStopHint"));
  setText("nc-beside-label", t("optionsNativeBeside"));
  setText("nc-beside-hint", t("optionsNativeBesideHint"));
  setText("nc-beside-trigger-label", t("optionsNativeBesideTrigger"));
  setText("nc-trigger-focus", t("optionsNativeTriggerFocus"));
  setText("nc-trigger-hover", t("optionsNativeTriggerHover"));
  setText("nc-beside-chrome-label", t("optionsNativeBesideChrome"));
  setText("nc-beside-chrome-hint", t("optionsNativeBesideChromeHint"));
  setText("nc-save", t("optionsNativeSave"));
  const replText = el("repl-text", HTMLTextAreaElement);
  if (replText !== null) replText.placeholder = t("optionsReplPlaceholder");
  setText("tpl-title", t("settings_templatesTitle"));
  setText("tpl-lead", t("settings_templatesLead"));
  setText("tpl-send-label", t("settings_templatesSendImmediate"));
  setText("tpl-empty", t("settings_templatesEmpty"));
  setText("tpl-add", t("settings_templatesAdd"));
  const tplNew = el("tpl-new", HTMLTextAreaElement);
  if (tplNew !== null) tplNew.placeholder = t("settings_templatesPlaceholder");
  /** The template being edited (its index), kept across a re-render. */
  let editing: number | null = null;

  function templates(): string[] {
    return [...(config?.templates ?? [])];
  }

  /**
   * Saves one change to the templates. The floating mic's templates menu changes them too
   * without telling this page, so the change is made to the list as it is when saving, and
   * finds its template by text, not by where this page shows it.
   */
  function saveTemplates(change: (list: string[]) => string[], done: string): Promise<boolean> {
    if (config === null) return Promise.resolve(false);
    return save((base) => ({ ...base, templates: normalizeTemplates(change([...(base.templates ?? [])])) }), done);
  }

  function button(label: string, onClick: () => void, quiet = true): HTMLButtonElement {
    const b = doc.createElement("button");
    b.type = "button";
    b.textContent = label;
    if (quiet) b.className = "quiet";
    b.addEventListener("click", onClick);
    return b;
  }

  function renderTemplates(list: readonly string[]): void {
    const ol = doc.getElementById("tpl-list");
    if (ol === null) return;
    ol.replaceChildren();
    list.forEach((text, i) => {
      const li = doc.createElement("li");
      const actions = doc.createElement("div");
      actions.className = "tpl-actions";
      if (editing === i) {
        const area = doc.createElement("textarea");
        area.className = "tpl-edit";
        area.rows = Math.min(8, Math.max(2, text.split("\n").length));
        area.value = text;
        area.setAttribute("aria-label", t("settings_templatesEdit"));
        li.append(area);
        actions.append(
          button(
            t("settings_templatesDone"),
            () => {
              const edited = area.value;
              editing = null;
              void saveTemplates((list) => {
                const at = list.indexOf(text);
                // Gone meanwhile: the edited text is kept as a new template rather than lost.
                if (at === -1) return [...list, edited];
                list[at] = edited;
                return list;
              }, t("optionsSaved")).then((saved) => {
                if (saved || editing !== null) return;
                // Not saved: back to editing, with the text as it was typed.
                const at = templates().indexOf(text);
                if (at === -1) return;
                editing = at;
                renderTemplates(templates());
                const area = editArea();
                if (area !== null) area.value = edited;
              });
            },
            false,
          ),
          button(t("settings_templatesCancel"), () => {
            editing = null;
            renderTemplates(templates());
          }),
        );
      } else {
        const body = doc.createElement("div");
        body.className = "tpl-text";
        body.textContent = text;
        li.append(body);
        const move = (by: number) => () => {
          void saveTemplates((list) => {
            const at = list.indexOf(text);
            if (at === -1) return list;
            const to = Math.min(list.length - 1, Math.max(0, at + by));
            list.splice(at, 1);
            list.splice(to, 0, text);
            return list;
          }, t("optionsSaved"));
        };
        actions.append(
          button(t("settings_templatesEdit"), () => {
            editing = i;
            renderTemplates(templates());
          }),
        );
        if (i > 0) actions.append(button(t("settings_templatesUp"), move(-1)));
        if (i < list.length - 1) actions.append(button(t("settings_templatesDown"), move(1)));
        actions.append(
          button(t("settings_templatesDelete"), () => {
            void saveTemplates((list) => list.filter((item) => item !== text), t("settings_templatesDeleted"));
          }),
        );
      }
      li.append(actions);
      ol.append(li);
    });
    const empty = doc.getElementById("tpl-empty");
    if (empty !== null) empty.hidden = list.length > 0;
    setText("tpl-count", t("settings_templatesCount", { count: list.length, max: MAX_TEMPLATES }));
  }

  const modeRadios = (): HTMLInputElement[] =>
    ["mode-normal", "mode-en", "mode-kana"]
      .map((id) => el(id, HTMLInputElement))
      .filter((r): r is HTMLInputElement => r !== null);

  const scaleNumber = el("nc-icon-scale", HTMLInputElement);
  const scaleRange = el("nc-icon-scale-range", HTMLInputElement);
  let editingScale = false;
  let savesPending = 0;
  let nextScale: number | null = null;
  let nextScaleSequence = 0;
  let saveSequence = 0;
  let errorBarrier = 0;
  let latchedFailureMessage = t("settings_saveFailed");
  let successfulAfterError = false;

  function fillScale(c: NativeConfig): void {
    if (editingScale) return;
    const scale = String(nextScale ?? c.icon.scale ?? ICON_SCALE_DEFAULT);
    if (scaleNumber !== null) scaleNumber.value = scale;
    if (scaleRange !== null) scaleRange.value = scale;
  }

  const jaSpaces = el("ja-spaces", HTMLInputElement);

  // An earlier response must not put an older value back under the user's pointer.
  function fillChoices(c: NativeConfig): void {
    if (savesPending !== 0) return;
    const mode: InputMode = c.inputMode ?? "normal";
    for (const radio of modeRadios()) radio.checked = radio.value === mode;
    if (jaSpaces !== null) jaSpaces.checked = c.removeJapaneseSpaces ?? true;
    const sendNow = el("tpl-send", HTMLInputElement);
    if (sendNow !== null) sendNow.checked = c.templateSendImmediate ?? false;
    fillScale(c);
  }

  function fill(c: NativeConfig): void {
    fillChoices(c);
    const rules = c.replacements ?? [];
    if (replText !== null && doc.activeElement !== replText) replText.value = formatReplacementText(rules);
    setText("repl-count", t("optionsReplCount", { count: rules.length }));
    const hotkey = el("nc-hotkey", HTMLInputElement);
    if (hotkey !== null && doc.activeElement !== hotkey) hotkey.value = c.hotkey ?? "";
    const visible = el("nc-icon-visible", HTMLInputElement);
    if (visible !== null) visible.checked = c.icon.visible;
    const fullscreen = el("nc-icon-fullscreen", HTMLInputElement);
    if (fullscreen !== null) fullscreen.checked = c.icon.hideOnFullscreen;
    const inject = el("nc-inject", HTMLSelectElement);
    if (inject !== null) inject.value = c.inject;
    const terminalNewlines = el("nc-terminal-newlines", HTMLSelectElement);
    if (terminalNewlines !== null) terminalNewlines.value = c.terminalNewlines ?? "block";
    const sendKey = el("nc-send-key", HTMLSelectElement);
    if (sendKey !== null) sendKey.value = c.sendKey ?? "enter";
    const silenceStop = el("nc-silence-stop", HTMLSelectElement);
    if (silenceStop !== null) silenceStop.value = String(c.silenceStopSec ?? SILENCE_STOP_DEFAULT);
    const beside = el("nc-beside", HTMLInputElement);
    if (beside !== null) beside.checked = c.besideField.enabled;
    const trigger = el("nc-beside-trigger", HTMLSelectElement);
    if (trigger !== null) trigger.value = c.besideField.trigger;
    const inChrome = el("nc-beside-chrome", HTMLInputElement);
    if (inChrome !== null) inChrome.checked = c.besideField.inChrome ?? true;
    renderTemplates(c.templates ?? []);
    filled.clear();
    for (const id of NATIVE_FIELDS) filled.set(id, id === "nc-hotkey" ? (c.hotkey ?? "") : fieldValue(id));
    filled.set("repl-text", formatReplacementText(rules));
  }

  /** What the last `fill` put into each field that has a save button; anything else in it is an edit. */
  const filled = new Map<string, string | boolean | null>();

  function fieldValue(id: string): string | boolean | null {
    const input = el(id, HTMLInputElement);
    if (input !== null) return input.type === "checkbox" ? input.checked : input.value;
    return el(id, HTMLSelectElement)?.value ?? el(id, HTMLTextAreaElement)?.value ?? null;
  }

  function setField(id: string, value: string | boolean): void {
    const input = el(id, HTMLInputElement);
    if (input !== null && input.type === "checkbox" && typeof value === "boolean") input.checked = value;
    else if (typeof value === "string") {
      const field = input ?? el(id, HTMLSelectElement) ?? el(id, HTMLTextAreaElement);
      if (field !== null) field.value = value;
    }
  }

  /** The text box of the template being edited. */
  const editArea = (): HTMLTextAreaElement | null =>
    doc.querySelector<HTMLTextAreaElement>("#tpl-list textarea.tpl-edit");

  /**
   * Shows `next` as the config, and keeps what the user edited and has not saved: many settings
   * are saved as soon as they are changed, and that must not empty the fields that wait for
   * their own button. Even a submitted field may have changed again while we waited.
   */
  function show(next: NativeConfig, submitted: ReadonlyMap<string, string | boolean | null>): void {
    const edits: Array<[string, string | boolean]> = [];
    for (const [id, was] of filled) {
      const now = fieldValue(id);
      const before = submitted.has(id) ? submitted.get(id) : was;
      if (now !== null && now !== before) edits.push([id, now]);
    }
    const original = editing === null ? undefined : templates()[editing];
    const text = editing === null ? undefined : editArea()?.value;
    config = next;
    if (original !== undefined) {
      // The list may have changed: the template is found again by its text.
      const at = templates().indexOf(original);
      editing = at === -1 ? null : at;
      if (at === -1 && text !== undefined && text !== original && tplNew !== null && tplNew.value.trim() === "") {
        tplNew.value = text; // gone meanwhile: the edited text is kept rather than lost
      }
    }
    fill(next);
    for (const [id, value] of edits) setField(id, value);
    const area = editArea();
    if (area !== null && text !== undefined) area.value = text;
  }

  /** Read only user-edited fields at submit time, then apply them to the latest config. */
  function nativeChange(): (base: NativeConfig) => NativeConfig {
    // Snapshot edits now. A focus refresh may have advanced config while the form
    // still shows the values from its last fill. Compare against that last fill.
    const edited = (id: string) => {
      const value = fieldValue(id);
      return value === filled.get(id) ? null : value;
    };
    const checked = (id: string) => {
      const value = edited(id);
      return typeof value === "boolean" ? value : undefined;
    };
    const hotkey = edited("nc-hotkey");
    const inject = edited("nc-inject");
    const newlines = edited("nc-terminal-newlines");
    const sendKey = edited("nc-send-key");
    const seconds = edited("nc-silence-stop");
    const silenceStop = typeof seconds === "string" ? Number.parseInt(seconds, 10) : NaN;
    const visible = checked("nc-icon-visible");
    const hideOnFullscreen = checked("nc-icon-fullscreen");
    const enabled = checked("nc-beside");
    const trigger = edited("nc-beside-trigger");
    const inChrome = checked("nc-beside-chrome");
    return (base) => ({
      ...base,
      hotkey: typeof hotkey === "string" ? hotkey.trim() || null : base.hotkey,
      icon: {
        ...base.icon,
        visible: visible ?? base.icon.visible,
        hideOnFullscreen: hideOnFullscreen ?? base.icon.hideOnFullscreen,
        // Size and position may have changed in the mic menu or while dragging.
        scale: base.icon.scale ?? ICON_SCALE_DEFAULT,
      },
      inject: inject === "type" || inject === "paste" || inject === "auto" ? inject : base.inject,
      terminalNewlines: newlines === "allow" || newlines === "block" ? newlines : (base.terminalNewlines ?? "block"),
      sendKey: sendKey === "enter" || sendKey === "ctrl-enter" ? sendKey : (base.sendKey ?? "enter"),
      silenceStopSec: Number.isInteger(silenceStop) ? silenceStop : (base.silenceStopSec ?? SILENCE_STOP_DEFAULT),
      besideField: {
        ...base.besideField,
        enabled: enabled ?? base.besideField.enabled,
        trigger: trigger === "hover" || trigger === "focus" ? trigger : base.besideField.trigger,
        inChrome: inChrome ?? base.besideField.inChrome ?? true,
      },
    });
  }

  /** The config and its validator as the desktop app has them now. */
  async function current(): Promise<{ config: NativeConfig; etag: string | null } | null> {
    try {
      const res = await fetchJson(url);
      const got = res.ok ? await res.json() : null;
      if (!isNativeConfig(got)) return null;
      const etag = res.headers?.get("ETag") ?? null;
      return { config: got, etag: etag === "" ? null : etag };
    } catch {
      return null;
    }
  }

  // The API replaces the entire config. Queue the read as well as the write so two quick
  // changes never start from the same old copy. A failed request must not block later ones.
  let pending = Promise.resolve();
  function inOrder<T>(operation: () => Promise<T>): Promise<T> {
    const result = pending.then(operation);
    pending = result.then(() => undefined, () => undefined);
    return result;
  }

  /**
   * Saves `change` made to the config as the desktop app has it now. The desktop app changes
   * the config itself while this page is open (the templates menu, the tray's mode, the mic's
   * size and place), so a change made to what this page read earlier would put those back.
   * `fields` are the ones that hold what is being saved (see `show`).
   */
  function save(
    change: (base: NativeConfig) => NativeConfig,
    done: string,
    fields: readonly string[] = [],
    startAtSignIn?: boolean,
    submittedSequence?: number,
  ): Promise<boolean> {
    const submitted = new Map(fields.map((id) => [id, fieldValue(id)] as const));
    const sequence = submittedSequence ?? ++saveSequence;
    savesPending++;
    return inOrder(async () => {
      let applied: unknown = null;
      let failureMessage = t("settings_saveFailed");
      for (let attempt = 0; attempt < 2; attempt++) {
        try {
          const latest = await current();
          if (latest === null) {
            failureMessage = t("settings_failed");
            break;
          }
          if (latest.etag === null) break;
          const res = await fetchJson(url, {
            method: "POST",
            headers: { "Content-Type": "application/json", "If-Match": latest.etag },
            body: JSON.stringify(change(latest.config)),
          });
          if (res.status === 412 && attempt === 0) continue;
          if (res.ok) applied = await res.json();
        } catch {
          // Unreadable settings and a failed write both leave the last confirmed values in effect.
        }
        break;
      }
      savesPending--;
      if (!isNativeConfig(applied)) {
        errorBarrier = Math.max(errorBarrier, saveSequence);
        successfulAfterError = false;
        latchedFailureMessage = failureMessage;
        setText("status", failureMessage, "err");
        // The form goes back to what is in effect; a table that was typed stays.
        submitted.delete("repl-text");
        if (config !== null) show(config, submitted);
        if (startAtSignIn !== undefined && autostartBox?.checked === startAtSignIn) fillAutostart();
        return false;
      }
      show(applied, submitted);
      if (sequence > errorBarrier) successfulAfterError = true;
      if (savesPending === 0) {
        if (successfulAfterError) {
          errorBarrier = 0;
          successfulAfterError = false;
          setText("status", done, "ok");
        } else {
          setText("status", latchedFailureMessage, "err");
        }
      }
      if (startAtSignIn !== undefined) await saveAutostart(startAtSignIn);
      return true;
    });
  }

  const autostartBox = el("nc-autostart", HTMLInputElement);

  /** Shows starting at sign-in as the desktop app last said: hidden when unknown, locked when Windows decides. */
  function fillAutostart(): void {
    const field = doc.getElementById("nc-autostart-field");
    if (field !== null) field.hidden = autostart === null;
    const hint = doc.getElementById("nc-autostart-hint");
    if (hint !== null) hint.hidden = autostart === null || autostart.canChange;
    if (autostartBox === null) return;
    autostartBox.checked = autostart?.enabled ?? false;
    autostartBox.disabled = autostart === null || !autostart.canChange;
  }

  /** The checkbox says other than the desktop app, and this page may switch it. */
  function autostartEdited(): boolean {
    return autostart !== null && autostart.canChange && autostartBox !== null && autostartBox.checked !== autostart.enabled;
  }

  /** Switches starting at sign-in when the checkbox was changed, and shows what the desktop app answers. */
  async function saveAutostart(wanted: boolean): Promise<void> {
    if (!autostart?.canChange || wanted === autostart.enabled) return;
    try {
      const res = await fetchJson(autostartUrl, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ enabled: wanted }),
      });
      const got = res.ok ? await res.json() : null;
      if (!isAutostart(got)) throw new Error("not switched");
      autostart = got;
      // Windows may keep it as it was (the Microsoft Store build): shown as it is, and said so.
      if (got.enabled !== wanted) throw new Error("not switched");
    } catch {
      setText("status", t("settings_autostartFailed"), "err");
    }
    if (!autostart.canChange || autostartBox?.checked === wanted) fillAutostart();
  }

  for (const radio of modeRadios()) {
    radio.addEventListener("change", () => {
      const mode = radio.value;
      if (!radio.checked || !isInputMode(mode) || config === null) return;
      void save((base) => ({ ...base, inputMode: mode }), t("optionsSaved"));
    });
  }

  // Japanese spaces (Issue #5): saved as soon as it is switched, like the mode.
  jaSpaces?.addEventListener("change", () => {
    if (config === null) return;
    const on = jaSpaces.checked;
    void save((base) => ({ ...base, removeJapaneseSpaces: on }), t("optionsSaved"));
  });

  doc.getElementById("repl-save")?.addEventListener("click", () => {
    if (replText === null || config === null) return;
    const parsed = parseReplacementText(replText.value);
    const bad = doc.getElementById("repl-bad");
    if (bad !== null) {
      bad.textContent = parsed.badLines.length === 0 ? "" : t("optionsReplBadLines", { lines: parsed.badLines.join(", ") });
      bad.hidden = parsed.badLines.length === 0;
    }
    // Lines that are not saved stay in the box: the message says which ones they are.
    const all = parsed.badLines.length === 0 && !parsed.truncated;
    void save(
      (base) => ({ ...base, replacements: parsed.rules }),
      parsed.truncated ? t("optionsReplTruncated") : t("optionsSaved"),
      all ? ["repl-text"] : [],
    );
  });

  doc.getElementById("tpl-add")?.addEventListener("click", () => {
    if (tplNew === null || config === null) return;
    const text = normalizeTemplates([tplNew.value])[0];
    if (text === undefined) return;
    const list = templates();
    if (list.includes(text)) {
      setText("status", t("settings_templatesDuplicate"), "err");
      return;
    }
    if (list.length >= MAX_TEMPLATES) {
      setText("status", t("settings_templatesFull"), "err");
      return;
    }
    tplNew.value = "";
    void saveTemplates((now) => [...now, text], t("optionsSaved")).then((saved) => {
      if (!saved && tplNew.value === "") tplNew.value = text;
    });
  });

  el("tpl-send", HTMLInputElement)?.addEventListener("change", (e) => {
    if (config === null) return;
    const sendNow = (e.target as HTMLInputElement).checked;
    void save((base) => ({ ...base, templateSendImmediate: sendNow }), t("optionsSaved"));
  });

  // Leaving the number field to click Reset can request two sizes before the first save
  // returns. Finish that write first, then apply the user's latest choice.
  let savingScale = false;
  async function saveScale(typed: string, explicit = false): Promise<void> {
    if (config === null) return;
    editingScale = false;
    const scale = clampIconScale(typed);
    if (scale === null || (!explicit && !savingScale && scale === (config.icon.scale ?? ICON_SCALE_DEFAULT))) {
      fillScale(config);
      return;
    }
    nextScaleSequence = ++saveSequence;
    nextScale = scale;
    fillScale(config);
    if (savingScale) return;
    savingScale = true;
    while (nextScale !== null) {
      const chosen: number = nextScale;
      const sequence: number = nextScaleSequence;
      nextScale = null;
      const saved = await save(
        (base) => ({ ...base, icon: { ...base.icon, scale: chosen } }),
        t("optionsSaved"),
        [],
        undefined,
        sequence,
      );
      const message = saved ? scaleHint : (doc.getElementById("status")?.textContent ?? t("settings_saveFailed"));
      setText("nc-icon-scale-hint", message, saved ? "hint" : "hint err");
    }
    savingScale = false;
  }

  scaleRange?.addEventListener("input", () => {
    editingScale = true;
    if (scaleNumber !== null) scaleNumber.value = scaleRange.value;
  });
  const releaseScaleEdit = () => {
    if (!editingScale) return;
    editingScale = false;
    const saved = String(config?.icon.scale ?? ICON_SCALE_DEFAULT);
    if (config !== null && scaleRange?.value === saved) fillScale(config);
  };
  scaleRange?.addEventListener("pointerup", releaseScaleEdit);
  scaleRange?.addEventListener("pointercancel", releaseScaleEdit);
  scaleRange?.addEventListener("blur", releaseScaleEdit);
  scaleNumber?.addEventListener("input", () => {
    editingScale = true;
  });
  // A change back to the original value can blur without firing a change event.
  scaleNumber?.addEventListener("blur", () => {
    editingScale = false;
  });
  scaleRange?.addEventListener("change", () => saveScale(scaleRange.value));
  scaleNumber?.addEventListener("change", () => saveScale(scaleNumber.value));
  scaleNumber?.addEventListener("keydown", (event) => {
    if (event.key === "Enter" && !event.isComposing) scaleNumber.blur();
  });
  doc.getElementById("nc-icon-scale-reset")?.addEventListener("click", () => saveScale(String(ICON_SCALE_DEFAULT), true));

  // Ctrl+wheel over the mic resizes it (and a drag moves it), the templates menu adds and deletes
  // templates, and the tray switches the mode while this page is open: show that when the page
  // is back in front. Only what is saved as soon as it is chosen: the rest of the page may hold
  // edits not saved yet. The templates stay as shown while one is being edited.
  doc.defaultView?.addEventListener("focus", () => {
    if (config === null) return;
    void inOrder(async () => {
      const got = await current();
      if (got === null || config === null) return;
      const keepTemplates = editing !== null;
      config = {
        ...config,
        icon: got.config.icon,
        inputMode: got.config.inputMode,
        removeJapaneseSpaces: got.config.removeJapaneseSpaces,
        templateSendImmediate: got.config.templateSendImmediate,
        templates: keepTemplates ? config.templates : got.config.templates,
      };
      fillChoices(config);
      if (!keepTemplates) renderTemplates(config.templates ?? []);
    });
  });

  doc.getElementById("nc-form")?.addEventListener("submit", (e) => {
    e.preventDefault();
    if (config === null) return;
    // Starting at sign-in after the config; when the config was not saved, it is put back too.
    void save(nativeChange(), t("optionsSaved"), NATIVE_FIELDS, autostart?.canChange ? autostartBox?.checked : undefined);
  });

  const autostartLoaded = (async () => {
    try {
      const res = await fetchJson(autostartUrl);
      const got = res.ok ? await res.json() : null;
      if (isAutostart(got)) autostart = got;
    } catch {
      // An older desktop app, or the OS could not say: the field stays hidden.
    }
    fillAutostart();
  })();

  const loaded = (async () => {
    try {
      const res = await fetchJson(url);
      const got = res.ok ? await res.json() : null;
      if (!isNativeConfig(got)) throw new Error("unreadable");
      config = got;
      const target = templateFromHref(href);
      if (target !== null && target < (got.templates ?? []).length) editing = target;
      fill(got);
      if (editing !== null) {
        const area = doc.querySelector<HTMLTextAreaElement>("#tpl-list textarea.tpl-edit");
        area?.scrollIntoView?.({ block: "center" });
        area?.focus();
      } else if (href.endsWith("#nc-icon-scale")) {
        scaleNumber?.scrollIntoView?.({ block: "center" });
        scaleNumber?.focus();
        scaleNumber?.select();
      }
    } catch {
      setText("status", t("settings_failed"), "err");
    }
    await autostartLoaded;
  })();

  // About vtype. This window is a Chrome profile of its own, so its links are opened by the
  // desktop app in the usual browser (`api/open`, by name); the page opens a link itself only
  // when that fails. The tray's "About vtype" opens the page at `#about`.
  const aboutSection = doc.getElementById("about");
  const openElsewhere = async (link: AboutLink): Promise<boolean> => {
    try {
      const res = await fetchJson(apiUrl(href, "open"), {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ link }),
      });
      return res.ok;
    } catch {
      return false;
    }
  };
  const about = (async () => {
    if (aboutSection === null) return;
    let version = "";
    try {
      const res = await fetchJson(apiUrl(href, "about"));
      const got = res.ok ? await res.json() : null;
      const v = typeof got === "object" && got !== null ? (got as { version?: unknown }).version : undefined;
      if (typeof v === "string") version = v;
    } catch {
      // Shown without the version.
    }
    renderAbout(aboutSection, t, { version, voice: t("speech_consent_lead"), desktop: true, open: openElsewhere });
  })();
  if (/#about$/.test(href)) {
    // After both: the templates above change the page's height when they come.
    void Promise.all([loaded, about]).then(() => aboutSection?.scrollIntoView?.({ block: "start" }));
  }

  /** What this window holds that is not saved; null when nothing. */
  function draft(): SettingsDraft | null {
    if (config === null) return null;
    const d: SettingsDraft = {};
    if (replText !== null && replText.value !== formatReplacementText(config.replacements ?? [])) {
      d.replacements = replText.value;
    }
    const form = nativeChange()(config);
    const nativeEdited =
      form.hotkey !== (config.hotkey ?? null) ||
      form.icon.visible !== config.icon.visible ||
      form.icon.hideOnFullscreen !== config.icon.hideOnFullscreen ||
      form.inject !== config.inject ||
      form.terminalNewlines !== (config.terminalNewlines ?? "block") ||
      form.sendKey !== (config.sendKey ?? "enter") ||
      form.silenceStopSec !== (config.silenceStopSec ?? SILENCE_STOP_DEFAULT) ||
      form.besideField.enabled !== config.besideField.enabled ||
      form.besideField.trigger !== config.besideField.trigger ||
      form.besideField.inChrome !== (config.besideField.inChrome ?? true);
    if (nativeEdited) {
      d.native = {};
      for (const id of NATIVE_FIELDS) {
        const input = el(id, HTMLInputElement);
        const select = el(id, HTMLSelectElement);
        if (input !== null) d.native[id] = input.type === "checkbox" ? input.checked : input.value;
        else if (select !== null) d.native[id] = select.value;
      }
    }
    if (autostartEdited()) d.autostart = autostartBox!.checked;
    if (tplNew !== null && tplNew.value.trim() !== "") d.newTemplate = tplNew.value;
    const original = editing === null ? undefined : templates()[editing];
    const area = doc.querySelector<HTMLTextAreaElement>("#tpl-list textarea.tpl-edit");
    if (original !== undefined && area !== null && area.value !== original) d.editing = { original, text: area.value };
    return Object.keys(d).length === 0 ? null : d;
  }

  /** Puts an older window's unsaved edits into this one. A template this window was opened to edit comes first. */
  function takeOver(d: SettingsDraft): void {
    if (config === null) return;
    if (typeof d.replacements === "string" && replText !== null) replText.value = d.replacements;
    for (const [id, value] of Object.entries(d.native ?? {})) {
      if (!NATIVE_FIELDS.includes(id)) continue;
      const input = el(id, HTMLInputElement);
      const select = el(id, HTMLSelectElement);
      if (input !== null && input.type === "checkbox" && typeof value === "boolean") input.checked = value;
      else if (input !== null && typeof value === "string") input.value = value;
      else if (select !== null && typeof value === "string") select.value = value;
    }
    // Only where this window may switch it too (not hidden, not locked by Windows).
    if (typeof d.autostart === "boolean" && autostartBox !== null && !autostartBox.disabled) autostartBox.checked = d.autostart;
    if (typeof d.newTemplate === "string" && tplNew !== null) tplNew.value = d.newTemplate;
    const edit = d.editing;
    const index = edit === undefined ? -1 : templates().indexOf(edit.original);
    if (edit !== undefined && index >= 0 && editing === null) {
      editing = index;
      renderTemplates(templates());
      const area = doc.querySelector<HTMLTextAreaElement>("#tpl-list textarea.tpl-edit");
      if (area !== null) area.value = edit.text;
    }
  }

  const channel = options.channel ?? null;
  if (channel !== null) {
    const me = { id: globalThis.crypto?.randomUUID?.() ?? String(Math.random()), at: options.openedAt ?? Date.now() };
    const close = options.close ?? (() => doc.defaultView?.close());
    channel.addEventListener("message", (event) => {
      const m = event.data;
      if (!isChannelMessage(m, channelKey)) return;
      if (m.type === "opened" && m.id !== me.id && (m.at > me.at || (m.at === me.at && m.id > me.id))) {
        const d = draft();
        if (d !== null) channel.postMessage({ type: "draft", to: m.id, draft: d, ...(channelKey === undefined ? {} : { key: channelKey }) });
        close();
      } else if (m.type === "draft" && m.to === me.id) {
        void loaded.then(() => takeOver(m.draft));
      }
    });
    channel.postMessage({ type: "opened", id: me.id, at: me.at, ...(channelKey === undefined ? {} : { key: channelKey }) });
  }

  return { loaded, about };
}

if (typeof document !== "undefined" && document.getElementById("nc-form") !== null) {
  initSettingsPage({ channel: typeof BroadcastChannel === "function" ? new BroadcastChannel(SETTINGS_CHANNEL) : null });
}
