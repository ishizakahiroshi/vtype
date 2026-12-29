// Insert confirmed text at the caret of a target field (plan C6).
//
// Three rules, each from a way this goes wrong on real pages:
//
// 1. input / textarea: never `field.value = ...`. The value is written through the native
//    prototype setter and an `input` event (bubbles) follows, so frameworks that track the
//    value (React's controlled inputs) see the change as user input.
// 2. contenteditable: `document.execCommand("insertText")` first. Rich editors (webmail bodies,
//    ProseMirror, Lexical, Draft.js) keep their own document model and revert or ignore direct
//    DOM edits; insertText goes through the browser's editing pipeline, so they get the
//    `beforeinput` / `input` they listen to. Only when execCommand is missing or returns false
//    do we fall back to Selection/Range plus an `input` event.
// 3. IME: while the field is composing (compositionstart .. compositionend) nothing is
//    inserted. Requests wait and are flushed in order after compositionend.
//
// Focus is not assumed (the user may have clicked the vtype panel):
// - input / textarea: selectionStart / selectionEnd persist without focus and are used as-is.
//   The field is not focused.
// - contenteditable: execCommand only acts on the focused editing host and the current
//   selection, so the host is focused first when it is not, and if the selection is not inside
//   the host the caret is placed at the end of the host's content.
// In both cases a non-collapsed selection is replaced by the text, and the caret ends up right
// after the inserted text.

import { deepActiveElement, resolveTarget } from "./detect";

/** Which mechanism put the text in. */
export type InsertPath = "native-setter" | "execCommand" | "range";

export type InsertResult =
  | { ok: true; path: InsertPath; waitedForComposition: boolean }
  | { ok: false; reason: "not-a-target" | "disconnected" | "empty-text" | "composition-timeout" | "field-changed" };

export interface InsertOptions {
  /**
   * Give up (without inserting) if the field is still composing after this long. The text is
   * not lost: the caller gets `composition-timeout` and keeps it (C7b leaves it in the panel).
   * Default: COMPOSITION_TIMEOUT_MS.
   */
  compositionTimeoutMs?: number;
}

/**
 * Upper bound on waiting for compositionend. Chrome ends a composition on commit, on Escape and
 * on blur, so a real wait is short; this only guards against an IME that never sends
 * compositionend, where waiting forever would silently swallow the dictated text.
 */
export const COMPOSITION_TIMEOUT_MS = 10_000;

// ---- native value access ----------------------------------------------------------------

type TextControl = HTMLInputElement | HTMLTextAreaElement;

function isTextControl(el: Element): el is TextControl {
  return el.localName === "input" || el.localName === "textarea";
}

function nativeValueDescriptor(el: TextControl): PropertyDescriptor {
  // The prototype of the element's own realm, not the instance: a framework may shadow `value`
  // on the instance (React's value tracker does), and that override must be bypassed.
  const view = (el.ownerDocument.defaultView ?? globalThis) as typeof globalThis;
  const proto = el.localName === "input" ? view.HTMLInputElement.prototype : view.HTMLTextAreaElement.prototype;
  const descriptor = Object.getOwnPropertyDescriptor(proto, "value");
  if (descriptor?.get === undefined || descriptor.set === undefined) {
    throw new Error(`no native value accessor on ${el.localName}`);
  }
  return descriptor;
}

export function readNativeValue(el: TextControl): string {
  return nativeValueDescriptor(el).get!.call(el) as string;
}

/** Write through the native setter, then announce it like user input. */
export function writeNativeValue(el: TextControl, next: string, inputType: string, data: string | null): void {
  nativeValueDescriptor(el).set!.call(el, next);
  dispatchInput(el, inputType, data);
}

export function dispatchInput(target: Element, inputType: string, data: string | null): void {
  const view = (target.ownerDocument.defaultView ?? globalThis) as typeof globalThis;
  const Ctor = typeof view.InputEvent === "function" ? view.InputEvent : view.Event;
  target.dispatchEvent(new Ctor("input", { bubbles: true, composed: true, inputType, data }));
}

// ---- IME composition tracking -----------------------------------------------------------

interface CompositionState {
  /** composedPath() of the compositionstart currently in progress, or null. */
  path: EventTarget[] | null;
  waiters: Set<() => void>;
}

const tracking = new WeakMap<Document, CompositionState>();

/**
 * Start watching composition on `doc` (idempotent). Listening happens on the document in the
 * capture phase; composition events are composed, so fields in open shadow roots are covered.
 * A composition that began before tracking started is not seen, so call this when the content
 * script starts (insertAtCursor also calls it, which covers every later composition).
 */
export function startCompositionTracking(doc: Document = document): void {
  if (tracking.has(doc)) return;
  const state: CompositionState = { path: null, waiters: new Set() };
  tracking.set(doc, state);
  doc.addEventListener(
    "compositionstart",
    (e) => {
      state.path = e.composedPath();
    },
    true,
  );
  doc.addEventListener(
    "compositionend",
    () => {
      state.path = null;
      const waiters = [...state.waiters];
      state.waiters.clear();
      for (const wake of waiters) wake();
    },
    true,
  );
}

/** Whether `field` (or something inside it) is in the middle of an IME composition. */
export function isComposing(field: Element): boolean {
  const path = tracking.get(field.ownerDocument)?.path;
  return path !== null && path !== undefined && path.includes(field);
}

/** Resolves true once `field` is not composing, false on timeout. */
function waitForCompositionEnd(field: Element, timeoutMs: number): Promise<boolean> {
  const state = tracking.get(field.ownerDocument);
  if (state === undefined || !isComposing(field)) return Promise.resolve(true);
  return new Promise((resolve) => {
    const timer = setTimeout(() => {
      state.waiters.delete(wake);
      resolve(false);
    }, timeoutMs);
    function wake(): void {
      clearTimeout(timer);
      // Let the browser finish committing the composed text before we touch the field.
      setTimeout(() => resolve(true), 0);
    }
    state.waiters.add(wake);
  });
}

// ---- insertion --------------------------------------------------------------------------

/** Per-field queue: requests run one after another in call order, each exactly once. */
const queues = new WeakMap<Element, Promise<unknown>>();

/**
 * Insert `text` at the caret of `field`. Resolves after any IME wait. `field` must be a vtype
 * target (detect.ts): password, readonly and disabled fields are refused with `not-a-target`.
 */
export function insertAtCursor(field: Element, text: string, options: InsertOptions = {}): Promise<InsertResult> {
  startCompositionTracking(field.ownerDocument);
  const timeoutMs = options.compositionTimeoutMs ?? COMPOSITION_TIMEOUT_MS;
  const previous = queues.get(field) ?? Promise.resolve();
  const run = previous.then(async (): Promise<InsertResult> => {
    if (text === "") return { ok: false, reason: "empty-text" };
    let waited = false;
    if (isComposing(field)) {
      waited = true;
      if (!(await waitForCompositionEnd(field, timeoutMs))) return { ok: false, reason: "composition-timeout" };
    }
    if (!field.isConnected) return { ok: false, reason: "disconnected" };
    // Re-checked at insertion time: the page may have turned the field into a password field
    // (or made it readonly) while we waited.
    if (resolveTarget(field) !== field) return { ok: false, reason: "not-a-target" };
    let path: InsertPath;
    if (isTextControl(field)) {
      if (!replaceSelection(field, snapshot(field), text)) return { ok: false, reason: "field-changed" };
      path = "native-setter";
    } else {
      path = insertIntoEditable(field as HTMLElement, text);
    }
    return { ok: true, path, waitedForComposition: waited };
  });
  queues.set(
    field,
    run.catch(() => undefined),
  );
  return run;
}

function snapshot(el: TextControl) {
  const value = readNativeValue(el);
  // input type=email has no selection API (selectionStart is null): append at the end.
  const start = el.selectionStart ?? value.length;
  const end = el.selectionEnd ?? start;
  return { value, start, end, direction: el.selectionDirection };
}

/** Replace a selection, or put it back when its provisional replacement was withdrawn. */
function replaceSelection(el: TextControl, base: ReturnType<typeof snapshot>, text: string): boolean {
  const { value, start, end, direction } = base;
  const before = readNativeValue(el);
  const next = text === "" ? value : value.slice(0, start) + text + value.slice(end);
  nativeValueDescriptor(el).set!.call(el, next);
  try {
    if (text === "") el.setSelectionRange(start, end, direction ?? undefined);
    else el.setSelectionRange(start + text.length, start + text.length);
  } catch {
    // types without a selection API
  }
  dispatchInput(el, text === "" ? "deleteContent" : "insertText", text || null);
  if (!el.isConnected || resolveTarget(el) !== el) return false;
  // A controlled field may synchronously reject the write. A formatter that accepted
  // different text is fine: keep its result and its caret, never force our value back.
  const actual = readNativeValue(el);
  return actual === next || (actual !== before && actual !== value);
}

function selectionFor(host: HTMLElement): Selection | null {
  const root = host.getRootNode() as Document | (ShadowRoot & { getSelection?: () => Selection | null });
  // Chromium exposes a shadow root's own selection; elsewhere the document selection is used.
  if ("getSelection" in root && typeof root.getSelection === "function" && root !== host.ownerDocument) {
    const own = root.getSelection();
    if (own !== null) return own;
  }
  return host.ownerDocument.getSelection();
}

function selectionInside(host: HTMLElement, sel: Selection | null): boolean {
  if (sel === null || sel.rangeCount === 0) return false;
  const range = sel.getRangeAt(0);
  return host.contains(range.startContainer) && host.contains(range.endContainer);
}

/** Whether an insertion would replace part of the user's draft. */
export function hasSelection(field: Element): boolean {
  if (isTextControl(field)) return field.selectionStart !== field.selectionEnd;
  if (!(field instanceof HTMLElement)) return false;
  const sel = selectionFor(field);
  return sel !== null && !sel.isCollapsed && selectionInside(field, sel);
}

function caretAtEnd(host: HTMLElement, sel: Selection): void {
  const range = host.ownerDocument.createRange();
  range.selectNodeContents(host);
  range.collapse(false);
  sel.removeAllRanges();
  sel.addRange(range);
}

/** Focus the editing host (if needed) and make sure the selection is inside it. */
export function prepareEditable(host: HTMLElement): Selection | null {
  const doc = host.ownerDocument;
  if (deepActiveElement(doc) !== host) host.focus({ preventScroll: true });
  const sel = selectionFor(host);
  if (sel !== null && !selectionInside(host, sel)) caretAtEnd(host, sel);
  return sel;
}

/** execCommand, or false when the document has none or it throws. */
export function tryExecCommand(doc: Document, command: string, value?: string): boolean {
  const exec = (doc as { execCommand?: Document["execCommand"] }).execCommand;
  if (typeof exec !== "function") return false;
  try {
    return exec.call(doc, command, false, value) === true;
  } catch {
    return false;
  }
}

function insertIntoEditable(host: HTMLElement, text: string): InsertPath {
  const sel = prepareEditable(host);
  if (tryExecCommand(host.ownerDocument, "insertText", text)) return "execCommand";
  insertWithRange(host, sel, text);
  return "range";
}

function insertWithRange(host: HTMLElement, sel: Selection | null, text: string): Text {
  const doc = host.ownerDocument;
  let range: Range;
  if (sel !== null && selectionInside(host, sel)) {
    range = sel.getRangeAt(0);
  } else {
    range = doc.createRange();
    range.selectNodeContents(host);
    range.collapse(false);
  }
  range.deleteContents();
  const node = doc.createTextNode(text);
  range.insertNode(node);
  const after = doc.createRange();
  after.setStartAfter(node);
  after.collapse(true);
  if (sel !== null) {
    sel.removeAllRanges();
    sel.addRange(after);
  }
  dispatchInput(host, "insertText", text);
  return node;
}

// ---- live insertion (plan C7d) ------------------------------------------------------------
//
// While recognition runs, what was heard so far is written into the field itself and replaced
// as it is refined. `insertAtCursor` above is a single shot.
//
// input / textarea: the text around the caret is remembered at the start
// and after each accepted final, so withdrawing an interim can restore the selected draft.
//
// contenteditable: the previous interim is selected and replaced with
// execCommand("insertText"), never by rebuilding nodes: rich editors keep their own model of
// the document and would fight DOM surgery. Only when execCommand is unavailable or refuses is
// a Range used.

export type LiveInsertFailure = "disconnected" | "not-a-target" | "composition-timeout" | "field-changed" | "ended";
export type LiveResult = { ok: true } | { ok: false; reason: LiveInsertFailure };

export interface LiveInsert {
  readonly field: Element;
  /** False once the session ended or the field became unusable. */
  readonly active: boolean;
  /** What this session has heard (confirmed text plus the current interim). */
  readonly text: string;
  /** Only the confirmed part (the interim tail can still be replaced). */
  readonly committedText: string;
  /** A preview over a rich selection stays in the panel until it is accepted. */
  readonly deferredText: string;
  /** A controlled editor may undo a successful write after dispatching input. */
  takeRolledBack(): string;
  /** Show `interim` as the not-yet-final tail, replacing the previous one. */
  update(interim: string): Promise<LiveResult>;
  /** Keep `segment` in the field for good; later interim text goes after it. */
  commit(segment: string, onCommit?: () => void): Promise<LiveResult>;
  /** Take the field as it is now as the new starting point (after × emptied it, or the user typed). */
  resync(): void;
  /** Cancellation rolls back the preview. A normal stop or send keeps what is shown. */
  end(keepInterim?: boolean): void;
}

/** Never use a live Range as a snapshot: the browser moves it as the page edits the DOM. */
function editableGuard(host: HTMLElement): () => boolean {
  const sel = selectionFor(host);
  if (!sel || !selectionInside(host, sel)) return () => false;
  const { startContainer, startOffset, endContainer, endOffset } = sel.getRangeAt(0);
  const value = host.textContent;
  return () => {
    const current = selectionFor(host);
    if (deepActiveElement(host.ownerDocument) !== host || !current || !selectionInside(host, current)) return false;
    const range = current.getRangeAt(0);
    return (
      range.startContainer === startContainer && range.startOffset === startOffset &&
      range.endContainer === endContainer && range.endOffset === endOffset && host.textContent === value
    );
  };
}

/** Select only the preview we inserted. A caret between children need not be at the end. */
function selectPreview(host: HTMLElement, sel: Selection, text: string, inserted: Text | null): boolean {
  const caret = sel.getRangeAt(0);
  if (!caret.collapsed) return false;
  const range = host.ownerDocument.createRange();
  if (inserted !== null) {
    if (!host.contains(inserted) || inserted.data !== text) return false;
    range.selectNode(inserted);
  } else {
    // execCommand leaves the caret in the editor's own text node or just after it.
    let node = caret.endContainer;
    let offset = caret.endOffset;
    if (node.nodeType !== Node.TEXT_NODE) {
      const previous = node.childNodes[offset - 1];
      if (!previous) return false;
      node = previous;
      while (node.lastChild) node = node.lastChild;
      offset = node.textContent?.length ?? 0;
    }
    if (node.nodeType !== Node.TEXT_NODE) return false;
    range.setEnd(node, offset);
    // The editor may have split the preview across inline runs. Walk back from the
    // actual caret, never from the last child of the whole editor.
    const walker = host.ownerDocument.createTreeWalker(host, NodeFilter.SHOW_TEXT);
    walker.currentNode = node;
    let remaining = text.length;
    while (offset < remaining) {
      remaining -= offset;
      const previous = walker.previousNode();
      if (!previous) return false;
      node = previous;
      offset = node.textContent?.length ?? 0;
    }
    range.setStart(node, offset - remaining);
    if (range.toString() !== text) return false;
  }
  sel.removeAllRanges();
  sel.addRange(range);
  return true;
}

export function beginLiveInsert(
  field: Element,
  options: InsertOptions & { protectEdits?: boolean } = {},
): LiveInsert {
  startCompositionTracking(field.ownerDocument);
  const timeoutMs = options.compositionTimeoutMs ?? COMPOSITION_TIMEOUT_MS;
  let active = true;
  let confirmed = "";
  let interim = "";
  let base: ReturnType<typeof snapshot> | null = null;
  let inserted: Text | null = null;
  let shown = "";
  let deferred = "";
  let matchesField: () => boolean = () => false;
  let waitedForIme = false;
  let checkpoint = "";
  let lastFinal: { before: string; segment: string } | null = null;

  function valueNow(): string {
    return isTextControl(field) ? readNativeValue(field) : field.textContent ?? "";
  }

  function remember(control: TextControl): void {
    const { value, start, end, direction } = snapshot(control);
    matchesField = () => {
      const now = snapshot(control);
      return value === now.value && start === now.start && end === now.end && direction === now.direction;
    };
  }

  function anchorNow(): void {
    shown = "";
    deferred = "";
    inserted = null;
    if (!field.isConnected || resolveTarget(field) !== field) return;
    checkpoint = valueNow();
    if (isTextControl(field)) {
      base = snapshot(field);
      remember(field);
    } else {
      const host = field as HTMLElement;
      if (!isComposing(host) && deepActiveElement(host.ownerDocument) === host) prepareEditable(host);
      matchesField = editableGuard(host);
    }
  }

  function writeEditable(host: HTMLElement, text: string): boolean {
    const sel = selectionFor(host);
    if (!sel || !selectionInside(host, sel)) return false;
    if (shown !== "" && !selectPreview(host, sel, shown, inserted)) return false;
    inserted = null;
    const before = host.textContent;
    const selection = sel.getRangeAt(0).toString();
    const unchanged = shown === "" ? matchesField : editableGuard(host);
    const command = text === "" ? "delete" : "insertText";
    if (!tryExecCommand(host.ownerDocument, command, text || undefined)) {
      if (!unchanged() || isComposing(host) || resolveTarget(host) !== host) return false;
      if (text === "") {
        const range = sel.getRangeAt(0);
        range.deleteContents();
        sel.removeAllRanges();
        sel.addRange(range);
        dispatchInput(host, "deleteContent", null);
      } else {
        inserted = insertWithRange(host, sel, text);
      }
    }
    if (!host.isConnected || resolveTarget(host) !== host) return false;
    // execCommand may claim success even if the editor discarded the change.
    if (before === host.textContent && selection !== text) return false;
    matchesField = editableGuard(host);
    return true;
  }

  function write(text: string, final = false): boolean {
    deferred = "";
    if (text === "" && shown === "") return true;
    if (isTextControl(field)) {
      if (base === null) return false;
      // The guarded preview is already there, including any formatting the host applied.
      if (shown === text) return true;
      if (!replaceSelection(field, base, text)) return false;
      if (!final && text !== "") {
        // Keep changes outside the preview, even those made by an input listener. If a
        // formatter obscured its boundaries, don't guess what is safe to replace next.
        const { value, start, end } = base;
        const actual = readNativeValue(field);
        const after = start + text.length;
        if (actual.slice(start, after).toLowerCase() === text.toLowerCase()) {
          base.value = actual.slice(0, start) + value.slice(start, end) + actual.slice(after);
        } else {
          base = null;
        }
      }
      remember(field);
    } else {
      const host = field as HTMLElement;
      // Replacing a rich selection and then writing its plain text back would destroy
      // markup. Leave the original DOM and selection intact until the final arrives.
      if (!final && shown === "" && !selectionFor(host)?.getRangeAt(0).collapsed) {
        deferred = text;
        return true;
      }
      if (!writeEditable(host, text)) return false;
    }
    shown = text;
    return true;
  }

  function refusal(): LiveResult | null {
    if (!active) {
      interim = "";
      return { ok: false, reason: "ended" };
    }
    if (!field.isConnected) {
      active = false;
      return { ok: false, reason: "disconnected" };
    }
    if (resolveTarget(field) !== field) {
      active = false;
      return { ok: false, reason: "not-a-target" };
    }
    return null;
  }

  /**
   * Write the current state. Synchronous unless an IME composition is in progress (C6): then it
   * waits for the composition to end, until `deadline` (set when the write was asked for).
   */
  function apply(deadline: number, final = false): LiveResult | Promise<LiveResult> {
    const refused = refusal();
    if (refused !== null) return refused;
    if (isComposing(field)) {
      waitedForIme = true;
      return waitForCompositionEnd(field, Math.max(0, deadline - Date.now())).then((ended) =>
        ended ? apply(deadline, final) : { ok: false, reason: "composition-timeout" },
      );
    }
    // Continue after typing at a collapsed caret following a completed segment. Never replace
    // an edit, selection or IME commit with the contents of an old snapshot.
    if (
      !waitedForIme && !options.protectEdits && confirmed !== "" && shown === "" &&
      isTextControl(field) && field.selectionStart === field.selectionEnd && readNativeValue(field) !== base?.value
    ) {
      confirmed = "";
      lastFinal = null;
      anchorNow();
    }
    waitedForIme = false;
    if (!matchesField() || !write(interim, final)) {
      active = false;
      interim = "";
      return { ok: false, reason: "field-changed" };
    }
    return { ok: true };
  }

  // update and commit run one after another in call order, and each sets the state it writes
  // only when its turn comes. Results that arrive while an IME composition holds the field
  // then land in the order they were heard, each with its own text (a commit must not write
  // a later update's text and then record its own segment as written). With nothing waiting,
  // a request runs at once, synchronously.
  let pending = 0;
  let tail: Promise<unknown> = Promise.resolve();

  function enqueue(step: () => LiveResult | Promise<LiveResult>): Promise<LiveResult> {
    pending += 1;
    const start = (): LiveResult | Promise<LiveResult> => {
      let out: LiveResult | Promise<LiveResult>;
      try {
        out = step();
      } catch (error) {
        pending -= 1;
        throw error;
      }
      if (out instanceof Promise) {
        return out.finally(() => {
          pending -= 1;
        });
      }
      pending -= 1;
      return out;
    };
    const run: Promise<LiveResult> =
      pending === 1 ? new Promise<LiveResult>((resolve) => resolve(start())) : tail.then(start);
    tail = run.then(
      () => undefined,
      () => undefined,
    );
    return run;
  }

  anchorNow();

  return {
    field,
    get active() {
      return active;
    },
    get text() {
      return confirmed + interim;
    },
    get committedText() {
      return confirmed;
    },
    get deferredText() {
      return deferred;
    },
    takeRolledBack(): string {
      if (!lastFinal || !active || !field.isConnected || resolveTarget(field) !== field || isComposing(field)) {
        return "";
      }
      if (valueNow() !== lastFinal.before) return "";
      const lost = lastFinal.segment.trim();
      lastFinal = null;
      active = false;
      return lost;
    },
    update(next: string): Promise<LiveResult> {
      if (!active) return Promise.resolve<LiveResult>({ ok: false, reason: "ended" });
      const deadline = Date.now() + timeoutMs;
      return enqueue(() => {
        interim = next;
        return apply(deadline);
      });
    },
    commit(segment: string, onCommit?: () => void): Promise<LiveResult> {
      if (!active) return Promise.resolve<LiveResult>({ ok: false, reason: "ended" });
      const deadline = Date.now() + timeoutMs;
      // The segment becomes part of the confirmed text; the next interim follows it.
      const settle = (result: LiveResult): LiveResult => {
        if (result.ok) {
          const before = checkpoint;
          confirmed += segment;
          interim = "";
          anchorNow();
          lastFinal = checkpoint === before ? null : { before, segment };
          // A synchronous write may be followed by cancellation before the caller resumes.
          onCommit?.();
        } else {
          interim = "";
        }
        return result;
      };
      return enqueue(() => {
        interim = segment;
        const result = apply(deadline, true);
        return result instanceof Promise ? result.then(settle) : settle(result);
      });
    },
    resync(): void {
      lastFinal = null;
      confirmed = "";
      interim = "";
      anchorNow();
    },
    end(keepInterim = false): void {
      const restore = !keepInterim && shown !== "" && refusal() === null && !isComposing(field) && matchesField();
      active = false;
      if (restore) write("");
      if (!keepInterim) {
        deferred = "";
        interim = "";
      }
    },
  };
}
