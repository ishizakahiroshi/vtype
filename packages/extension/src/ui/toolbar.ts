// Buttons: the thin mic beside the field (the hover target) and the panel's toolbar
// × / send / mic, in the same order as many-ai-cli's input bar (web/src/index.html
// #input-clear-btn, #send-btn, #voice-btn; web/src/app.ts applyToolsPosition).
//
// Icons are inline SVG built with createElementNS (no innerHTML: pages that enforce Trusted
// Types would reject it, and emoji/glyph icons depend on the page's fonts).
// All class names are only meaningful inside vtype's shadow root (styles.css).
//
// Text comes from `_locales/` through shared/i18n (one file per language; nothing here lists them).

import { translator, type Translate } from "../shared/i18n";

export type UiState = "idle" | "recording" | "processing";

export const UI_STATES: readonly UiState[] = ["idle", "recording", "processing"];

const SVG_NS = "http://www.w3.org/2000/svg";

/** Labels in the browser's language (not the page's): the UI belongs to the user. */
function currentLabels(doc: Document): Translate {
  return translator(doc.defaultView?.navigator.language);
}

type SvgChild = [tag: string, attrs: Record<string, string>];

function svg(doc: Document, viewBox: string, attrs: Record<string, string>, children: SvgChild[]): SVGSVGElement {
  const root = doc.createElementNS(SVG_NS, "svg");
  root.setAttribute("viewBox", viewBox);
  root.setAttribute("aria-hidden", "true");
  root.setAttribute("focusable", "false");
  for (const [k, v] of Object.entries(attrs)) root.setAttribute(k, v);
  for (const [tag, childAttrs] of children) {
    const child = doc.createElementNS(SVG_NS, tag);
    for (const [k, v] of Object.entries(childAttrs)) child.setAttribute(k, v);
    root.append(child);
  }
  return root;
}

function micIcon(doc: Document): SVGSVGElement {
  return svg(
    doc,
    "0 0 24 24",
    { fill: "none", stroke: "currentColor", "stroke-width": "2", "stroke-linecap": "round", "stroke-linejoin": "round" },
    [
      ["rect", { x: "9", y: "3", width: "6", height: "11", rx: "3" }],
      ["path", { d: "M5 11a7 7 0 0 0 14 0" }],
      ["line", { x1: "12", y1: "18", x2: "12", y2: "21" }],
    ],
  );
}

function clearIcon(doc: Document): SVGSVGElement {
  // many-ai-cli #input-clear-btn
  return svg(doc, "0 0 13 13", { fill: "none", stroke: "currentColor", "stroke-width": "2", "stroke-linecap": "round" }, [
    ["line", { x1: "2", y1: "2", x2: "11", y2: "11" }],
    ["line", { x1: "11", y1: "2", x2: "2", y2: "11" }],
  ]);
}

function sendIcon(doc: Document): SVGSVGElement {
  // many-ai-cli #send-btn shows "➤"; drawn here so it does not depend on the page's fonts.
  return svg(doc, "0 0 16 16", { fill: "currentColor" }, [["path", { d: "M2 2.5 14.5 8 2 13.5 4.2 8Z" }]]);
}

function button(doc: Document, className: string, label: string, icon: SVGSVGElement): HTMLButtonElement {
  const b = doc.createElement("button");
  b.type = "button";
  b.className = `btn ${className}`;
  b.setAttribute("aria-label", label);
  b.title = label;
  b.append(icon);
  return b;
}

/** Put exactly one state class (`recording` / `processing`, none for idle) on `el`. */
export function applyStateClass(el: Element, state: UiState): void {
  el.classList.toggle("recording", state === "recording");
  el.classList.toggle("processing", state === "processing");
  if (el.classList.contains("mic")) {
    const t = currentLabels(el.ownerDocument);
    el.setAttribute("aria-label", t(state === "recording" ? "micStop" : "micStart"));
  }
}

/**
 * The thin mic shown beside the focused field. Hovering opens the panel; pressing starts and
 * stops the recording (C7e) and dragging moves it aside (C7f), which the tooltip says because
 * nothing else shows it. The shortcut only moves focus here, just like Tab.
 */
export function createTrigger(doc: Document): HTMLButtonElement {
  const t = currentLabels(doc);
  const b = doc.createElement("button");
  b.type = "button";
  b.className = "mic";
  b.setAttribute("aria-label", t("micStart"));
  b.setAttribute("aria-keyshortcuts", "Control+Alt+Shift+V");
  b.title = t("micTriggerHint");
  b.setAttribute("aria-expanded", "false");
  b.append(micIcon(doc));
  return b;
}

/**
 * Let keyboard users select kept words without sending, recording or writing to the clipboard.
 * A native read-only selection stays separate from the page's editing range.
 */
export function enableTranscriptSelection(line: HTMLElement): void {
  const text = line.ownerDocument.createElement("textarea");
  text.readOnly = true;
  const t = currentLabels(line.ownerDocument);
  text.setAttribute("aria-label", t("micTriggerLabel"));
  text.addEventListener("focus", () => {
    text.value = line.textContent ?? "";
    text.select();
  });
  text.addEventListener("blur", () => {
    text.value = "";
  });
  line.append(text);
}

/**
 * C9: the one line in the panel that switches vtype off on this site. Written as a small text
 * button rather than a fourth icon: the toolbar row is what the user reaches for while
 * dictating, and this is the opposite of that — pressed once, and then never again on this
 * site. The way back is the toolbar icon of the extension (the panel is gone by then).
 */
export function createSiteOffButton(doc: Document): HTMLButtonElement {
  const t = currentLabels(doc);
  const b = doc.createElement("button");
  b.type = "button";
  b.className = "site-off";
  b.textContent = t("micSiteOff");
  b.title = t("micSiteOff");
  return b;
}

export interface Toolbar {
  readonly element: HTMLElement;
  readonly clearButton: HTMLButtonElement;
  readonly sendButton: HTMLButtonElement;
  readonly micButton: HTMLButtonElement;
  /** × is usable only while the field has text. */
  setHasText(hasText: boolean): void;
  setState(state: UiState): void;
}

export function createToolbar(doc: Document): Toolbar {
  const t = currentLabels(doc);
  const element = doc.createElement("div");
  element.className = "toolbar";
  const clearButton = button(doc, "clear", t("micClear"), clearIcon(doc));
  const sendButton = button(doc, "send", t("micSend"), sendIcon(doc));
  const micButton = button(doc, "record", t("micStart"), micIcon(doc));
  micButton.setAttribute("aria-pressed", "false");
  element.append(clearButton, sendButton, micButton);

  function setHasText(hasText: boolean): void {
    clearButton.classList.toggle("has-text", hasText);
    // Hidden by opacity (keeps the row from shifting, as in many-ai-cli), so also take it out
    // of the accessibility tree and make it unclickable while there is nothing to clear.
    clearButton.disabled = !hasText;
    clearButton.setAttribute("aria-hidden", hasText ? "false" : "true");
    clearButton.tabIndex = hasText ? 0 : -1;
  }

  function setState(state: UiState): void {
    applyStateClass(micButton, state);
    const recording = state === "recording";
    micButton.setAttribute("aria-pressed", recording ? "true" : "false");
    const label = t(recording ? "micStop" : "micStart");
    micButton.setAttribute("aria-label", label);
    micButton.title = label;
  }

  setHasText(false);
  setState("idle");
  return { element, clearButton, sendButton, micButton, setHasText, setState };
}
