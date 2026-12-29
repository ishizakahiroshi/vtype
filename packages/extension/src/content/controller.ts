// Content-script side of voice input (plan C7b C3, rewritten for C7d): the panel's mic starts
// and stops a session, and what is heard goes into the field as it is heard.
//
// - The field and the caret are remembered at start (beginLiveInsert). Moving focus elsewhere
//   does not change where the text goes.
// - Every interim result replaces the previous one in the field; a final one stays there and
//   the next interim follows it. Stopping only ends recognition: nothing is inserted again, so
//   the text cannot land twice (C7d replaced the old "collect in the panel, insert on stop").
// - The panel's text line is now only a fallback: it shows what could not be written into the
//   field (field gone, turned into a password field, IME still composing). Moving those words
//   to a different field always takes an explicit Insert.
// - The content script never touches the speech recognition or microphone APIs: recognition
//   runs in the offscreen document, reached through the background (shared/messages.ts).

import { translator } from "../shared/i18n";
import type { Anchor } from "./anchor";
import { deepActiveElement, resolveTarget } from "./detect";
import { beginLiveInsert, isComposing, type LiveInsert, type LiveResult } from "./insert";
import { submitFrom } from "./submit";
import type { Panel } from "../ui/panel";
import type { WaveformActivity } from "../ui/waveform";
import {
  isBackgroundToContent,
  type ContentToBackground,
  type EndReason,
  type SessionEvent,
} from "../shared/messages";

/** Give up waiting for `ended` after a stop (background or offscreen gone) and finish locally. */
export const STOP_TIMEOUT_MS = 5000;
/** Give up waiting for `started` (the offscreen document never answered). */
export const START_TIMEOUT_MS = 10_000;

/**
 * What `chrome.runtime.onMessage` hands a listener. The sender and the reply are optional
 * because most of this extension's listeners answer nothing and the tests call them with the
 * message alone; C9's toolbar-icon listener is the one that answers (see startWhenAllowed).
 */
export type ContentMessageListener = (
  message: unknown,
  sender?: unknown,
  sendResponse?: (response?: unknown) => void,
) => unknown;

export interface ContentRuntime {
  sendMessage(message: unknown): Promise<unknown> | void;
  onMessage: {
    addListener(listener: ContentMessageListener): void;
    removeListener(listener: ContentMessageListener): void;
  };
}

export interface ControllerOptions {
  anchor: Anchor;
  /** Resume following focus after the last write has settled. */
  onIdle?: () => void;
  /** chrome.runtime; null outside an extension (then the mic only shows a message). */
  runtime: ContentRuntime | null;
  language?: string;
  /**
   * Asked before a recording starts (never before it stops): false when the control that was
   * pressed could not really be seen, or had only just moved under the pointer — the page may
   * have hidden it to get a press the user did not mean for vtype. Left out, every start goes.
   */
  mayStart?: () => boolean;
  /**
   * When `mayStart` says no: milliseconds until it would say yes if nothing changes, or null
   * when waiting will not help. A start nobody pressed for (the `hover` setting) tries again
   * after that wait instead of giving up. Left out, it does not try again.
   */
  startWait?: () => number | null;
}

/** How many times a start nobody pressed for tries again after waiting for the mic to settle. */
const AUTO_START_RETRIES = 3;

export type ControllerPhase = "idle" | "recording" | "stopping";

export interface Controller {
  readonly phase: ControllerPhase;
  readonly sessionId: string | null;
  /** Field chosen at start (null when idle). */
  readonly field: Element | null;
  /** Text kept in the panel (confirmed, not inserted yet). */
  readonly pendingText: string;
  /** Stop if the page took away the field, including the last available stop button. */
  checkField(): void;
  /** Hook the panel's buttons up. Safe to call repeatedly with the same panel. */
  wire(ui: Panel): void;
  /** What the panel's mic does. */
  toggle(): void;
  /**
   * C7e, the `hover` setting only: start a session that no one pressed a button for (the panel
   * opened by itself on hover). Unlike `toggle` it never stops a session and never shows a
   * message: a hover is not a press, so it must not produce errors the user did not ask for.
   * It does nothing while a session runs, without a usable field, outside an extension, or
   * after the microphone was refused on this page (a later successful start allows it again).
   */
  autoStart(): void;
  dispose(): void;
}

const PERMISSION_CODES: ReadonlySet<string> = new Set(["not-allowed", "service-not-allowed", "permission_denied"]);

/**
 * Join recognition segments. Chrome's segments carry no separator; Japanese needs none, while
 * two Latin words need a space.
 */
export function joinSegments(a: string, b: string): string {
  const next = b.trim();
  if (next === "") return a;
  if (a === "") return next;
  return a + separatorBefore(a, next) + next;
}

/** "" or " ": what has to go between `previous` and `next` (no space inside Japanese text). */
export function separatorBefore(previous: string, next: string): string {
  const trimmed = next.trim();
  if (previous === "" || trimmed === "") return "";
  return /[A-Za-z0-9.,!?;:)'"]$/.test(previous) && /^[A-Za-z0-9('"]/.test(trimmed) ? " " : "";
}

function isActiveField(field: Element): boolean {
  return field.isConnected && deepActiveElement(field.ownerDocument) === field && resolveTarget(field) === field;
}

/**
 * C7g: since a mic can be pressed on a field that was never clicked, the field may not have
 * the caret at all. An unfocused `input` reports `selectionStart` 0, so what is dictated would
 * be pushed in front of the text that is already there. Focus it — without scrolling the page
 * out from under the user — and put the caret after the existing text.
 *
 * Does nothing when the field already has focus: then the caret is where the user put it, and
 * C7d's "insert at the caret" is exactly what is wanted.
 */
export function focusForDictation(field: Element): void {
  const doc = field.ownerDocument;
  if (doc === null || deepActiveElement(doc) === field) return;
  try {
    if (field instanceof HTMLElement) field.focus({ preventScroll: true });
  } catch {
    return;
  }
  if (!isActiveField(field)) return; // focus handlers can redirect focus or change the input type
  const editable = field as { value?: unknown; setSelectionRange?: (a: number, b: number) => void };
  try {
    if (typeof editable.value === "string" && typeof editable.setSelectionRange === "function") {
      editable.setSelectionRange(editable.value.length, editable.value.length);
      return;
    }
    const selection = doc.defaultView?.getSelection?.();
    if (selection === null || selection === undefined) return;
    const range = doc.createRange();
    range.selectNodeContents(field);
    range.collapse(false); // after the last child: the end of what is already written
    selection.removeAllRanges();
    selection.addRange(range);
  } catch {
    // Some inputs throw on setSelectionRange, and a detached selection can refuse a range.
    // Neither is worth refusing to record over.
  }
}

let sessionCounter = 0;
function newSessionId(): string {
  sessionCounter += 1;
  const random = Math.random().toString(36).slice(2, 10);
  return `s${Date.now().toString(36)}-${sessionCounter}-${random}`;
}

export function createController(options: ControllerOptions): Controller {
  const { anchor, runtime } = options;
  const t = translator(options.language ?? globalThis.navigator?.language);

  let ui: Panel | null = null;
  let phase: ControllerPhase = "idle";
  let sessionId: string | null = null;
  let field: Element | null = null;
  /** Finals stay here, in order, until the field accepts them. */
  let confirmed = "";
  // Unwritten finals belong to their field, never to the next recording. Do not keep a
  // detached page subtree alive just to identify the field.
  type Kept = { owner: WeakRef<Element> | null; text: string };
  const kept: Kept[] = [];
  let interim: string | null = null;
  let preview: { id: number; text: string } | null = null;
  let live: LiveInsert | null = null;
  let lastWrite: Promise<void> | null = null;
  /** Whether this session managed to write anything into the field (for the end message). */
  let wroteIntoField = false;
  let submitAfterFinish = false;
  /** C7e: cleared when the microphone is refused, so a hover does not retry it every time. */
  let autoStartAllowed = true;
  let startTimer: ReturnType<typeof setTimeout> | null = null;
  let stopTimer: ReturnType<typeof setTimeout> | null = null;
  /** A start nobody pressed for, waiting for the mic to have been seen long enough. */
  let autoStartTimer: ReturnType<typeof setTimeout> | null = null;

  function render(): void {
    // Don't present another field's words as part of this recording.
    const pending = phase === "idle" ? kept[0]?.text ?? "" : confirmed;
    const tail = live?.active === false ? preview?.text : live?.deferredText;
    ui?.setTranscript(pending, tail);
  }

  function takeKept(target: Element): string {
    const index = kept.findIndex((entry) => entry.owner?.deref() === target);
    return index < 0 ? "" : kept.splice(index, 1)[0].text;
  }

  function message(text: string | null, withPermissionAction = false): void {
    if (ui === null) return;
    if (withPermissionAction) {
      ui.setMessage(text, { label: t("panelOpenPermission"), run: openPermissionPage });
    } else if (phase === "idle" && kept.length > 0) {
      const entry = kept[0];
      const reason = entry.owner?.deref()?.isConnected ? t("panelKeptNotTarget") : t("panelKeptFieldGone");
      ui.setMessage(text ?? reason, {
        label: t("native_keptInsert"),
        replaceLabel: t("panelReplaceSelection"),
        run: () => recover(entry),
      });
    } else {
      ui.setMessage(text);
    }
  }

  function send(msg: ContentToBackground): boolean {
    if (runtime === null) return false;
    try {
      const result = runtime.sendMessage(msg);
      if (result !== undefined && typeof (result as Promise<unknown>).catch === "function") {
        (result as Promise<unknown>).catch(() => undeliverable(msg));
      }
      return true;
    } catch {
      undeliverable(msg); // "Extension context invalidated" after the extension was reloaded
      return true;
    }
  }

  /** The background could not be reached for `msg`. */
  function undeliverable(msg: ContentToBackground): void {
    if (msg.type === "open-permission" || sessionId !== msg.sessionId) return;
    // A failed start keeps whatever is in the panel; a failed stop still inserts what the
    // user dictated, as a stop would have.
    if (msg.type === "start") failLocally(t("panelUnavailable"));
    else void finish("user");
  }

  function openPermissionPage(): void {
    send({ target: "background", type: "open-permission" });
  }

  function clearTimers(): void {
    if (startTimer !== null) clearTimeout(startTimer);
    if (stopTimer !== null) clearTimeout(stopTimer);
    startTimer = null;
    stopTimer = null;
  }

  function toIdle(): void {
    clearTimers();
    if (confirmed !== "") {
      const owner = field?.isConnected && resolveTarget(field) === field ? new WeakRef(field) : null;
      kept.unshift({ owner, text: confirmed });
      confirmed = "";
    }
    field = null;
    phase = "idle";
    sessionId = null;
    ui?.setState("idle");
    options.onIdle?.();
    render();
    if (kept.length > 0) message(null);
  }

  /** End the session without the background (unreachable): keep whatever the panel holds. */
  function failLocally(text: string): void {
    live?.end();
    live = null;
    toIdle();
    message(text);
  }

  function clearAutoStartRetry(): void {
    if (autoStartTimer !== null) clearTimeout(autoStartTimer);
    autoStartTimer = null;
  }

  /**
   * `retriesLeft`: nobody pressed anything (autoStart). A refusal that only needs the mic to
   * have been seen a little longer tries again after that wait, without a message; any other
   * refusal says why, as a press does.
   */
  function start(retriesLeft: number | null = null): void {
    clearAutoStartRetry();
    const target = anchor.target;
    if (!target?.isConnected || resolveTarget(target) !== target) {
      message(t("panelNoField"));
      return;
    }
    if (runtime === null) {
      message(t("panelUnavailable"));
      return;
    }
    if (options.mayStart !== undefined && !options.mayStart()) {
      const left = retriesLeft ?? 0;
      const wait = left > 0 ? (options.startWait?.() ?? null) : null;
      if (wait === null) {
        message(t("panelNotVisible"));
      } else {
        autoStartTimer = setTimeout(() => {
          autoStartTimer = null;
          // Only while the panel the hover opened is still open.
          if (anchor.isOpen) autoStartWith(left - 1);
        }, Math.max(wait, 1));
      }
      return;
    }
    const id = newSessionId();
    sessionId = id;
    field = target;
    phase = "recording";
    // C7g: give the field the caret first if it has none, or the caret reads as position 0.
    focusForDictation(target);
    if (!isActiveField(target) || anchor.target !== target) {
      failLocally(t("panelNoField"));
      return;
    }
    // C7d: from this moment what is heard goes into the field itself, at the caret it has now.
    confirmed = takeKept(target);
    live = beginLiveInsert(target, { protectEdits: confirmed !== "" });
    interim = null;
    preview = null;
    lastWrite = null;
    wroteIntoField = false;
    ui?.setState("recording");
    message(null);
    render();
    send({ target: "background", type: "start", sessionId: id });
    if (sessionId !== id) return; // failed synchronously
    startTimer = setTimeout(() => {
      if (sessionId !== id || phase !== "recording") return;
      failLocally(t("panelDidNotStart"));
      send({ target: "background", type: "stop", sessionId: id });
    }, START_TIMEOUT_MS);
  }

  function stop(): void {
    const id = sessionId;
    if (id === null) return;
    phase = "stopping";
    ui?.setState("processing");
    send({ target: "background", type: "stop", sessionId: id });
    if (sessionId !== id) return; // failed synchronously and already finished
    stopTimer = setTimeout(() => {
      if (sessionId === id) void finish("user");
    }, STOP_TIMEOUT_MS);
  }

  function checkField(): void {
    if (field === null || (field.isConnected && resolveTarget(field) === field)) return;
    // If the only draft disappeared, rescue this session's finals too, never the rest
    // of the draft. They must not be replayed automatically, even if the node returns.
    if (
      !field.isConnected &&
      !resolveTarget(deepActiveElement(field.ownerDocument)) &&
      !anchor.fields.some((other) => other.isConnected && resolveTarget(other) === other)
    ) {
      confirmed = joinSegments(live?.committedText ?? "", confirmed);
    }
    field = null;
    submitAfterFinish = false;
    live?.end();
    if (phase === "recording") stop();
  }

  function keptMessage(result: LiveResult): string {
    if (result.ok) return "";
    if (result.reason === "disconnected") return t("panelKeptFieldGone");
    if (result.reason === "composition-timeout") return t("panelKeptComposing");
    if (result.reason === "ended") return t("panelKeptNotTarget");
    return t("panelKeptNotTarget");
  }

  function errorText(code: string | undefined): { text: string; permission: boolean } {
    if (code !== undefined && PERMISSION_CODES.has(code)) return { text: t("panelNotAllowed"), permission: true };
    if (code === "no-speech") return { text: t("panelNoSpeech"), permission: false };
    if (code === "network") return { text: t("panelNetwork"), permission: false };
    if (code === "audio-capture" || code === "audio_capture") return { text: t("panelAudioCapture"), permission: false };
    if (code === "aborted") return { text: t("panelSuperseded"), permission: false };
    if (code === "unsupported") return { text: t("panelUnsupported"), permission: false };
    return { text: t("panelOtherError", { code: code ?? "unknown" }), permission: false };
  }

  /** Destructive actions require agreement with the real caret, including inside a shadow root. */
  function activeTarget(): Element | null {
    const target = anchor.target;
    if (target === null || ui?.field !== target || (phase !== "idle" && target !== field)) return null;
    return isActiveField(target) ? target : null;
  }

  function doSubmit(target: Element): void {
    if (target !== activeTarget() || isComposing(target)) {
      message(t("panelNoField"));
      return;
    }
    const result = submitFrom(target);
    message(result.submitted ? null : t("panelNotSubmitted"));
  }

  function recover(entry: Kept): void {
    if (phase !== "idle" || kept[0] !== entry) return;
    const target = activeTarget();
    if (target === null || isComposing(target)) {
      message(t("panelNoField"));
      return;
    }
    kept.shift();
    confirmed = entry.text;
    void insertKept(target, false);
  }

  /**
   * Send button (C8). While recognition runs it interrupts, in this order: stop recognition,
   * insert the confirmed text at the caret, submit. It does not wait for the offscreen grace
   * period (up to 1.5 s for a trailing final result): pressing send should act at once, and
   * what the panel shows is what gets inserted. Nothing is submitted when the insert fails:
   * submitting an empty field is worse than not submitting.
   */
  async function onSend(): Promise<void> {
    const target = activeTarget();
    if (target === null) {
      message(t("panelNoField"));
      return;
    }
    if (phase !== "idle") {
      const id = sessionId;
      if (id === null) return;
      submitAfterFinish = true;
      send({ target: "background", type: "stop", sessionId: id });
      if (sessionId !== id) return;
      await finish("user");
      return;
    }
    confirmed = takeKept(target);
    if (confirmed === "") {
      doSubmit(target);
      return;
    }
    await insertKept(target, true);
  }

  async function insertKept(target: Element, submit: boolean): Promise<void> {
    field = target;
    live = beginLiveInsert(target, { protectEdits: true });
    interim = null;
    preview = null;
    phase = "stopping";
    submitAfterFinish = submit;
    lastWrite = writeLive(live);
    await finish("user");
  }

  async function finish(reason: EndReason, code?: string): Promise<void> {
    const target = field;
    const session = live;
    if (session !== null && (reason === "user" || reason === "silence")) {
      // Drain accepted results on a normal stop. Cancellation ends the session immediately.
      sessionId = null;
      clearTimers();
      phase = "stopping";
      if (lastWrite !== null && session.active) {
        ui?.setState("processing");
        await lastWrite;
      }
      if (live !== session) return;
    }
    if (session) recoverRolledBack(session);
    let wantSubmit = false;
    if (reason === "user" && session?.active && !isComposing(session.field)) {
      // Retry kept text through the same guard, never over a changed selection.
      if (confirmed === "") confirmed = session.deferredText.trim();
      if (confirmed !== "") {
        await writeLive(session);
        if (live !== session) return;
        recoverRolledBack(session);
      }
      wantSubmit = submitAfterFinish && session.active && confirmed === "" && activeTarget() === target;
    } else if (reason === "user" && submitAfterFinish && preview && !session?.active) {
      // Send interrupts the grace period. Keep a refused preview if no final replaced it.
      confirmed = joinSegments(confirmed, preview.text);
    }
    preview = null;
    submitAfterFinish = false;
    live?.end(reason === "user" || reason === "silence");
    live = null;
    const wroteAnything = wroteIntoField;
    wroteIntoField = false;
    const text = confirmed;
    toIdle();

    if (reason === "user") {
      if (wantSubmit && target !== null) doSubmit(target);
      return;
    }
    if (reason === "silence") {
      if (text !== "") message(t("panelKeptSilence"));
      else message(wroteAnything ? t("panelStoppedSilence") : t("panelNoSpeech"));
    } else if (reason === "superseded") {
      message(t("panelSuperseded"));
    } else if (reason === "aborted") {
      message(t("panelAborted"));
    } else {
      const e = errorText(code);
      // C7e: a refused microphone would fail again on the next hover, so stop trying by
      // itself. The panel's mic still starts (it is what the "Allow it" action leads back to).
      if (e.permission) autoStartAllowed = false;
      message(e.text, e.permission);
    }
  }

  function recoverRolledBack(session: LiveInsert): void {
    const lost = session.takeRolledBack();
    if (lost) confirmed = joinSegments(lost, confirmed);
  }

  /**
   * C7d: a result goes into the field right away. A final segment stays (the next interim
   * follows it); an interim replaces the previous one. What cannot be written is kept in the
   * panel instead.
   */
  async function writeLive(session: LiveInsert): Promise<void> {
    // One writer owns the pending prefix, even across an IME wait. Later finals append
    // to it, while newer interims replace older ones.
    while (confirmed !== "" || interim !== null) {
      recoverRolledBack(session);
      const prefix = confirmed;
      const body = prefix || interim || "";
      if (prefix === "") interim = null;
      const text = separatorBefore(session.committedText, body) + body;
      const result = await (prefix
        ? session.commit(text, () => {
            if (live !== session) return;
            confirmed = confirmed.slice(prefix.length).trimStart();
            wroteIntoField = true;
          })
        : session.update(text));
      if (live !== session) return;
      recoverRolledBack(session);
      if (!result.ok) {
        interim = null;
        render();
        message(keptMessage(result));
        break;
      }
      render();
      if (prefix !== "") message(null);
    }
    lastWrite = null;
  }

  function handle(event: SessionEvent): void {
    if (event.kind === "started") {
      if (startTimer !== null) clearTimeout(startTimer);
      startTimer = null;
      // Recognition really started, so the microphone is allowed: a refusal that switched
      // auto-start off earlier (the user has granted it since) no longer applies.
      autoStartAllowed = true;
      return;
    }
    if (event.kind === "activity") {
      // C7c: the waveform is driven by these events, never by microphone volume.
      ui?.setActivity(event.activity as WaveformActivity);
      return;
    }
    if (event.kind === "result") {
      const body = event.transcript.trim();
      // A late final can still settle its own interim after stop, never clear a newer one.
      const id = event.recognitionId;
      if (live === null || (body === "" && (!event.isFinal || id !== preview?.id))) return;
      if (!event.isFinal && preview && id < preview.id) return;
      ui?.waveform.noteTranscript(event.transcript, event.isFinal);
      if (event.isFinal) {
        confirmed = joinSegments(confirmed, body);
        if (preview && id >= preview.id) preview = null;
        interim = body === "" ? "" : preview?.text ?? null;
      } else {
        preview = { id, text: body };
        interim = body;
      }
      lastWrite ??= writeLive(live);
      return;
    }
    void finish(event.reason, event.code);
  }

  function onMessage(msg: unknown): void {
    if (!isBackgroundToContent(msg)) return;
    if (sessionId === null || msg.sessionId !== sessionId) return; // stale or another frame's
    handle(msg.event);
  }

  runtime?.onMessage.addListener(onMessage);

  function toggle(): void {
    if (phase === "idle") start();
    else if (phase === "recording") stop();
  }

  function autoStart(): void {
    autoStartWith(AUTO_START_RETRIES);
  }

  function autoStartWith(retriesLeft: number): void {
    clearAutoStartRetry();
    if (phase !== "idle" || !autoStartAllowed || runtime === null) return;
    const target = anchor.target;
    if (target === null || resolveTarget(target) !== target) return;
    start(retriesLeft);
  }

  function sendHandler(): void {
    void onSend();
  }

  function guardClear(): boolean {
    const target = activeTarget();
    if (target !== null && phase !== "stopping" && !isComposing(target)) return true;
    message(t("panelNoField"));
    return false;
  }

  /** × emptied the field: start writing again from the beginning of the empty field (C7d 6). */
  function clearHandler(): void {
    preview = null;
    interim = null;
    live?.resync();
  }

  return {
    get phase() {
      return phase;
    },
    get sessionId() {
      return sessionId;
    },
    get field() {
      return field;
    },
    get pendingText() {
      return confirmed || kept[0]?.text || "";
    },
    checkField,
    wire(panel: Panel): void {
      if (ui === panel) return;
      if (ui?.canClear === guardClear) ui.canClear = null;
      ui = panel;
      panel.canClear = guardClear;
      panel.onMic = toggle;
      panel.onSend = sendHandler;
      panel.onClear = clearHandler;
      render();
    },
    toggle,
    autoStart,
    dispose(): void {
      if (sessionId !== null) send({ target: "background", type: "stop", sessionId });
      sessionId = null;
      field = null;
      kept.length = 0;
      confirmed = "";
      preview = null;
      interim = null;
      clearTimers();
      clearAutoStartRetry();
      runtime?.onMessage.removeListener(onMessage);
      if (ui?.canClear === guardClear) ui.canClear = null;
      if (ui !== null && ui.onMic === toggle) ui.onMic = null;
      if (ui !== null && ui.onSend === sendHandler) ui.onSend = null;
      if (ui !== null && ui.onClear === clearHandler) ui.onClear = null;
      live?.end();
      live = null;
    },
  };
}
