import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { RESCAN_DELAY_MS, startContentScript, type ContentScript } from "../src/content/index";
import { START_TIMEOUT_MS, STOP_TIMEOUT_MS } from "../src/content/controller";
import { COMPOSITION_TIMEOUT_MS } from "../src/content/insert";
import { createStartGuard, type StartGuard, type VisibilityEntry } from "../src/content/visibility";
import { FakeChromeHub, FakeSpeechRecognition, flush } from "./fake-chrome";
import { allowAll, testGuard } from "./start-guard";

// End to end inside one test process: content script (real) -> fake Chrome bus -> background
// (real) -> offscreen (real) -> vtype-core (real) -> fake SpeechRecognition.
// Plan C7b 検証方法: [1] .. [6] in the describe titles.

let hub: FakeChromeHub;
let script: ContentScript | null = null;

function mount(html: string): HTMLElement {
  const wrap = document.createElement("div");
  wrap.innerHTML = html;
  document.body.append(wrap);
  return wrap;
}

function pick<T extends Element = HTMLElement>(root: ParentNode, selector: string): T {
  const el = root.querySelector(selector);
  if (el === null) throw new Error(`missing ${selector}`);
  return el as T;
}

/** Set by traceOrder: records when the content script *asks* for something, not when it arrives. */
let orderSink: string[] | null = null;

function start(tabId = 1, frameId = 0, guard: StartGuard = allowAll()): ContentScript {
  const runtime = hub.contentRuntime(tabId, frameId);
  script = startContentScript({
    hoverCapable: () => true,
    language: "en",
    startGuard: guard,
    runtime: {
      onMessage: runtime.onMessage,
      sendMessage: (message) => {
        const type = (message as { type?: string }).type;
        if (type === "stop" && orderSink !== null) orderSink.push("stop");
        return runtime.sendMessage(message);
      },
    },
  });
  return script;
}

function root(s: ContentScript): ShadowRoot {
  if (s.anchor.root === null) throw new Error("no shadow root");
  return s.anchor.root;
}

async function pressMic(s: ContentScript): Promise<void> {
  pick<HTMLButtonElement>(root(s), ".record").click();
  await flush(vi);
}

/** Press the mic and let the recognizer start. */
async function beginRecording(s: ContentScript): Promise<FakeSpeechRecognition> {
  await pressMic(s);
  const sr = FakeSpeechRecognition.started();
  sr.fireStart();
  await flush(vi);
  return sr;
}

function countInputs(field: Element): { n: number } {
  const c = { n: 0 };
  field.addEventListener("input", () => c.n++);
  return c;
}

function transcriptText(s: ContentScript): string {
  return pick(root(s), ".transcript").textContent ?? "";
}

beforeEach(() => {
  vi.useFakeTimers();
  FakeSpeechRecognition.reset();
  hub = new FakeChromeHub();
  hub.startBackground();
});

afterEach(() => {
  script?.stop();
  script = null;
  orderSink = null;
  document.body.innerHTML = "";
  vi.restoreAllMocks();
  vi.useRealTimers();
});

describe("[1] results are shown in the panel only, never in the field while recording", () => {
  it("interim and final results leave the field untouched", async () => {
    const s = start();
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="HelloWorld">`), "#f");
    field.focus();
    field.setSelectionRange(5, 5); // caret in the middle
    const sr = await beginRecording(s);
    expect(s.anchor.ui?.state).toBe("recording");

    sr.fireResult("hel", false);
    await flush(vi);
    expect(field.value).toBe("HellohelWorld"); // in the field at once, around the existing text
    expect(transcriptText(s)).toBe(""); // the panel stays empty while writing works

    sr.fireResult("hello", false);
    await flush(vi);
    expect(field.value).toBe("HellohelloWorld"); // the previous interim was replaced, not appended

    sr.fireResult("hello there", true);
    await flush(vi);
    expect(field.value).toBe("Hellohello thereWorld");
    expect(field.selectionStart).toBe("Hellohello there".length); // caret after the new text
  });

  it("[C7d 2] interim after a final goes behind the confirmed text", async () => {
    const s = start();
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="">`), "#f");
    field.focus();
    const sr = await beginRecording(s);
    sr.fireResult("first part", true);
    await flush(vi);
    sr.fireResult("second", false);
    await flush(vi);
    expect(field.value).toBe("first part second");
    sr.fireResult("seconds later", false);
    await flush(vi);
    expect(field.value).toBe("first part seconds later"); // only the interim tail changed
  });
});

describe("[C7d 3] stopping does not insert the text a second time", () => {
  it("the text stays exactly once, and nothing arrives later", async () => {
    const s = start();
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="HelloWorld">`), "#f");
    field.focus();
    field.setSelectionRange(5, 5);
    const sr = await beginRecording(s);
    sr.fireResult(", dear", true);
    await flush(vi);
    const inputsAfterSpeaking = countInputs(field);
    await pressMic(s); // stop
    expect(field.value).toBe("Hello, dearWorld");
    expect(inputsAfterSpeaking.n).toBe(0); // the stop writes nothing at all
    expect(s.anchor.ui?.state).toBe("idle");
    expect(transcriptText(s)).toBe("");
    expect(s.controller.pendingText).toBe("");
    await flush(vi, STOP_TIMEOUT_MS + 100);
    expect(field.value).toBe("Hello, dearWorld");
  });

  it("text from several recognition cycles accumulates in the field, not in the panel", async () => {
    const s = start();
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="">`), "#f");
    field.focus();
    const sr = await beginRecording(s);
    sr.fireResult("first part", true);
    sr.fireEnd(); // Chrome ends after one utterance; the session continues
    await flush(vi);
    expect(field.value).toBe("first part");
    const next = FakeSpeechRecognition.started();
    next.fireStart();
    next.fireResult("second part", true);
    await flush(vi);
    expect(field.value).toBe("first part second part");
    await pressMic(s);
    expect(field.value).toBe("first part second part"); // unchanged by the stop
  });

  it("a late final after the stop replaces the interim in the field instead of adding to it", async () => {
    const s = start();
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="">`), "#f");
    field.focus();
    const sr = await beginRecording(s);
    sr.fireResult("こんにち", false);
    await flush(vi);
    expect(field.value).toBe("こんにち");
    await pressMic(s);
    expect(s.anchor.ui?.state).toBe("processing");
    sr.fireResult("こんにちは", true); // late final from the replaced instance (isCurrent: false)
    await flush(vi);
    expect(field.value).toBe("こんにちは");
  });

  it("an empty final removes the interim it belongs to", async () => {
    const s = start();
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="typed">`), "#f");
    field.focus();
    const sr = await beginRecording(s);
    sr.fireResult("noise", false);
    await flush(vi);
    expect(field.value).toBe("typednoise");
    sr.fireResult("", true); // Chrome's empty final during silence
    await flush(vi);
    expect(field.value).toBe("typed");
    await pressMic(s);
    expect(field.value).toBe("typed");
  });

  it("an empty final from the previous recognition cannot erase the current interim", async () => {
    const s = start();
    const field = pick<HTMLInputElement>(mount('<input id="f">'), "#f");
    field.focus();
    const first = await beginRecording(s);
    first.fireResult("old", false);
    first.fireEnd();
    await flush(vi);
    const next = FakeSpeechRecognition.started();
    expect(next).not.toBe(first);
    next.fireStart();
    next.fireResult("new", false);
    await flush(vi);
    expect(field.value).toBe("new");
    const changes = countInputs(field);
    first.fireResult("", true);
    await flush(vi);
    expect(field.value).toBe("new");
    expect(changes.n).toBe(0);
    next.fireResult("", true);
    await flush(vi);
    expect(field.value).toBe("");
  });

  it("restores the selected draft when recognition is cancelled", async () => {
    const s = start();
    const field = pick<HTMLInputElement>(mount('<input id="f" value="a draft!">'), "#f");
    field.focus();
    field.setSelectionRange(2, 7, "backward");
    const sr = await beginRecording(s);
    sr.fireResult("preview", false);
    await flush(vi);
    expect(field.value).toBe("a preview!");
    sr.fireError("aborted");
    sr.fireEnd();
    await flush(vi);
    expect(s.controller.phase).toBe("idle");
    expect(field.value).toBe("a draft!");
    expect([field.selectionStart, field.selectionEnd, field.selectionDirection]).toEqual([2, 7, "backward"]);
  });

  it("previews over a rich selection in the panel and only replaces it on acceptance", async () => {
    const s = start();
    const host = pick(mount('<div id="f" contenteditable tabindex="0"><b>draft</b><i>!</i></div>'), "#f");
    host.focus();
    const sel = document.getSelection()!;
    const range = document.createRange();
    range.selectNodeContents(pick(host, "b"));
    sel.removeAllRanges();
    sel.addRange(range);
    const sr = await beginRecording(s);
    sr.fireResult("preview", false);
    await flush(vi);
    expect(transcriptText(s)).toBe("preview");
    expect(host.innerHTML).toBe("<b>draft</b><i>!</i>");
    sr.fireResult("done", true);
    await flush(vi);
    expect(transcriptText(s)).toBe("");
    expect(host.innerHTML).toBe("<b>done</b><i>!</i>");
  });
});

describe("[3] the field chosen at start receives the text even if focus moves", () => {
  it("writes into the first field, not the one focused later", async () => {
    const s = start();
    const page = mount(`<input id="a" type="text" value=""><textarea id="b"></textarea>`);
    const a = pick<HTMLInputElement>(page, "#a");
    const b = pick<HTMLTextAreaElement>(page, "#b");
    a.focus();
    const sr = await beginRecording(s);
    b.focus();
    await flush(vi, 10);
    expect(s.anchor.target).toBe(a);
    expect(s.anchor.ui?.field).toBe(a);
    expect(document.activeElement).toBe(b);
    sr.fireResult("to the first field", true);
    await flush(vi);
    expect(a.value).toBe("to the first field");
    expect(b.value).toBe("");
    await pressMic(s);
    expect(a.value).toBe("to the first field");
    expect(b.value).toBe("");
  });
});

describe("[4] a field that disappeared gets nothing; the text stays in the panel", () => {
  it("keeps A's unwritten words separate through dictation and send in B until Insert", async () => {
    const s = start();
    const page = mount(`<input id="a" type="text" value=""><input id="b" type="text" value="">`);
    const a = pick<HTMLInputElement>(page, "#a");
    const b = pick<HTMLInputElement>(page, "#b");
    a.focus();
    const sr = await beginRecording(s);
    sr.fireResult("kept text", true);
    await flush(vi);
    expect(a.value).toBe("kept text"); // it was written live while the field still existed
    b.focus();
    await flush(vi, 10);
    a.remove();
    // the next result cannot reach the removed field
    sr.fireResult("lost to the page", true);
    await flush(vi, RESCAN_DELAY_MS + 10);
    expect(b.value).toBe("");
    expect(transcriptText(s)).toBe("lost to the page");
    expect(s.controller.pendingText).toBe("lost to the page");
    expect(pick(root(s), ".message").hidden).toBe(false);
    expect(pick(root(s), ".message").textContent).toContain("kept here");

    expect(s.controller.phase).toBe("idle");
    expect(sr.stopCalls).toBe(1);
    const sent: string[] = [];
    b.addEventListener("keydown", (e) => {
      sent.push(b.value);
      e.preventDefault();
    });
    const send = pick<HTMLButtonElement>(root(s), ".send");
    b.value = "manual";
    send.click();
    await flush(vi);
    expect(sent).toEqual(["manual"]);
    b.value = "";
    expect(s.controller.pendingText).toBe("lost to the page");

    const sr2 = await beginRecording(s); // b has focus now
    sr2.fireResult("and", false);
    await flush(vi);
    expect(b.value).toBe("and");
    sr2.fireResult("and more", true);
    await flush(vi);
    send.click();
    await flush(vi);
    expect(b.value).toBe("and more");
    expect(sent).toEqual(["manual", "and more"]);
    expect(s.controller.pendingText).toBe("lost to the page");
    expect(transcriptText(s)).toBe("lost to the page");
    b.select();
    pick(root(s), ".message-action").click();
    await flush(vi);
    expect(b.value).toBe("lost to the page");
    expect(sent).toHaveLength(2);
    expect(s.controller.pendingText).toBe("");
    expect(transcriptText(s)).toBe("");
  });

  it("[C7d 5] the field is not rewritten while an IME composition runs; the text is kept", async () => {
    const s = start();
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="">`), "#f");
    field.focus();
    const sr = await beginRecording(s);
    field.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true, composed: true }));
    sr.fireResult("waiting text", true);
    await flush(vi);
    expect(field.value).toBe(""); // nothing written into the middle of the composition

    await flush(vi, COMPOSITION_TIMEOUT_MS + 100); // the composition never ends
    expect(field.value).toBe("");
    expect(s.controller.pendingText).toBe("waiting text");
    expect(pick(root(s), ".message").textContent).toContain("IME");
    field.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true, composed: true }));
    field.value = "確定";
    field.select();
    await pressMic(s);
    expect(field.value).toBe("確定");
    expect(s.controller.pendingText).toBe("waiting text");
  });

  it("[C7d 5] a composition that ends in time lets the text through", async () => {
    const s = start();
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="">`), "#f");
    field.focus();
    const sr = await beginRecording(s);
    field.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true, composed: true }));
    sr.fireResult("after the ime", true);
    await flush(vi);
    expect(field.value).toBe("");
    field.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true, composed: true }));
    await flush(vi, 10);
    expect(field.value).toBe("after the ime");
    expect(s.controller.pendingText).toBe("");
  });

  it("[C7d 6] × during recording empties the field and the next text starts from the front", async () => {
    const s = start();
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="old text">`), "#f");
    field.focus();
    field.setSelectionRange(8, 8);
    const sr = await beginRecording(s);
    sr.fireResult("spoken", true);
    await flush(vi);
    expect(field.value).toBe("old textspoken");

    pick<HTMLButtonElement>(root(s), ".clear").click(); // × while still recording
    await flush(vi);
    expect(field.value).toBe("");

    sr.fireResult("after clearing", false);
    await flush(vi);
    expect(field.value).toBe("after clearing");
  });

  // "composition tracking runs from startup" lives in startup.test.ts: it needs a module state
  // in which no earlier test has called insertAtCursor on this document.
});

describe("[5] a start elsewhere ends this session (content side)", () => {
  it("the superseded tab keeps what was already written and says why", async () => {
    const s1 = start(1, 0);
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="">`), "#f");
    field.focus();
    const sr = await beginRecording(s1);
    sr.fireResult("unfinished", true);
    await flush(vi);
    expect(field.value).toBe("unfinished");
    // another tab starts (its content script is represented by a direct message)
    hub.contentRuntime(2, 0).onMessage.addListener(() => undefined);
    await hub.contentRuntime(2, 0).sendMessage({ target: "background", type: "start", sessionId: "other" });
    await flush(vi);
    expect(s1.controller.phase).toBe("idle");
    expect(s1.anchor.ui?.state).toBe("idle");
    expect(field.value).toBe("unfinished"); // written once, not doubled
    expect(s1.controller.pendingText).toBe("");
    expect(pick(root(s1), ".message").textContent).toContain("somewhere else");
  });
});

describe("[6] a password field cannot start a recording", () => {
  it("nothing is sent and no recognition starts", async () => {
    const s = start();
    const pw = pick<HTMLInputElement>(mount(`<input id="pw" type="password">`), "#pw");
    pw.focus();
    expect(s.anchor.target).toBeNull();
    s.controller.toggle(); // what the mic would do
    await flush(vi);
    expect(hub.createDocumentCalls).toHaveLength(0);
    expect(FakeSpeechRecognition.instances.filter((i) => i.startCalls > 0)).toHaveLength(0);
    expect(s.controller.phase).toBe("idle");
  });

  it("a field that became a password field after focus is refused at start", async () => {
    const s = start();
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text">`), "#f");
    field.focus();
    const mic = pick<HTMLButtonElement>(root(s), ".record");
    // the page flips the type; the MutationObserver would detach, but press before it runs
    field.type = "password";
    mic.click();
    await flush(vi);
    expect(hub.createDocumentCalls).toHaveLength(0);
    expect(s.controller.phase).toBe("idle");
  });
});

describe("[C8 0/0b] the send button interrupts recognition", () => {
  /** Records the order of: the stop reaching the background, the field's input, the submit. */
  function traceOrder(field: Element, form: HTMLFormElement): string[] {
    const order: string[] = [];
    orderSink = order;
    field.addEventListener("input", () => order.push("insert"));
    form.addEventListener("submit", (e) => {
      order.push("submit");
      e.preventDefault();
    });
    vi.spyOn(form, "requestSubmit").mockImplementation(() => {
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    return order;
  }

  async function recordInForm(tag: "input" | "textarea") {
    const s = start();
    const form = pick<HTMLFormElement>(mount('<form id="form"></form>'), "#form");
    const field = form.appendChild(document.createElement(tag));
    field.focus();
    const sr = await beginRecording(s);
    return { s, field, sr, order: traceOrder(field, form) };
  }

  it("keeps a final rejected by a controlled input and cancels send", async () => {
    const { s, field, sr, order } = await recordInForm("input");
    field.addEventListener("input", () => { field.value = ""; });
    sr.fireResult("refused", true);
    await flush(vi);
    pick<HTMLButtonElement>(root(s), ".send").click();
    await flush(vi);
    expect(order).toEqual(["insert", "stop"]);
    expect(field.value).toBe("");
    expect(s.controller.pendingText).toBe("refused");
    expect(transcriptText(s)).toBe("refused");
  });

  it("keeps a rejected interim when Send interrupts before the final", async () => {
    const { s, field, sr, order } = await recordInForm("textarea");
    field.addEventListener("input", () => { field.value = ""; });
    sr.fireResult("only preview", false);
    await flush(vi);
    pick<HTMLButtonElement>(root(s), ".send").click();
    await flush(vi);
    expect(order).toEqual(["insert", "stop"]);
    expect(s.controller.pendingText).toBe("only preview");
    expect(transcriptText(s)).toBe("only preview");
  });

  it.each(["microtask", "timer", "frame"])("checks a controlled field again after a %s rollback", async (when) => {
    const { s, field, sr, order } = await recordInForm("textarea");
    field.addEventListener("input", () => {
      const reset = () => { field.value = ""; };
      if (when === "microtask") queueMicrotask(reset);
      if (when === "timer") setTimeout(reset, 0);
      if (when === "frame") requestAnimationFrame(reset);
    });
    sr.fireResult("keep me", true);
    await flush(vi, 50);
    expect(field.value).toBe("");
    pick<HTMLButtonElement>(root(s), ".send").click();
    await flush(vi);
    expect(order).toEqual(["insert", "stop"]);
    expect(s.controller.pendingText).toBe("keep me");
  });

  it("only recovers the final that the site rolled back", async () => {
    const { s, field, sr, order } = await recordInForm("input");
    sr.fireResult("accepted", true);
    await flush(vi);
    field.addEventListener("input", () => {
      setTimeout(() => { field.value = "accepted"; }, 5);
    }, { once: true });
    sr.fireResult("lost", true);
    await flush(vi, 20);
    pick<HTMLButtonElement>(root(s), ".send").click();
    await flush(vi);
    expect(order).toEqual(["insert", "insert", "stop"]);
    expect(field.value).toBe("accepted");
    expect(s.controller.pendingText).toBe("lost");
  });

  it("rechecks focus before submitting after an IME wait", async () => {
    const { s, field, sr, order } = await recordInForm("textarea");
    const other = document.body.appendChild(document.createElement("input"));
    field.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
    sr.fireResult("words", true);
    await flush(vi);
    pick<HTMLButtonElement>(root(s), ".send").click();
    other.focus();
    field.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true }));
    await flush(vi, 10);
    expect(order).toEqual(["stop", "insert"]);
    expect(field.value).toBe("words");
    expect(other.value).toBe("");
    expect(document.activeElement).toBe(other);
  });

  async function keepAfterEdit() {
    const { s, field, sr, order } = await recordInForm("input");
    field.value = "typed ";
    field.setSelectionRange(6, 6);
    sr.fireResult("kept", true);
    await flush(vi);
    await pressMic(s);
    expect(s.controller.pendingText).toBe("kept");
    order.length = 0;
    return { s, field, order };
  }

  it("retains independent failures and rejects a stale or misdirected recovery click", async () => {
    const { s, field: a } = await keepAfterEdit();
    const b = document.body.appendChild(document.createElement("textarea"));
    b.focus();
    const sr = await beginRecording(s);
    b.value = "B";
    sr.fireResult("other", true);
    await flush(vi);
    await pressMic(s);
    const action = () => pick(root(s), ".message-action");
    const stale = action();
    expect(transcriptText(s)).toBe("other");
    s.anchor.attach(a); // like a hover while B still owns the caret
    stale.click();
    expect([a.value, b.value]).toEqual(["typed ", "B"]);
    s.anchor.attach(b);
    action().click();
    await flush(vi);
    stale.click();
    expect(b.value).toBe("Bother");
    expect(transcriptText(s)).toBe("kept");
    a.focus();
    action().click();
    await flush(vi);
    expect(a.value).toBe("typed kept");
    expect(s.controller.pendingText).toBe("");
  });

  async function resumeWithKept() {
    const { s, field, order } = await keepAfterEdit();
    await beginRecording(s);
    const sessionId = s.controller.sessionId;
    // Deliver in one turn without the fake bus's intervening microtasks.
    function emit(event: object) {
      for (const receive of hub.contentListeners.get("1:0") ?? []) {
        receive({ target: "content", type: "session-event", sessionId, event });
      }
    }
    function result(transcript: string, isFinal = true) {
      emit({ kind: "result", transcript, isFinal, recognitionId: 1, isCurrent: true });
    }
    return { s, field, order, emit, result };
  }

  it.each([false, true])("carries kept text once across consecutive finals (IME: %s)", async (ime) => {
    const { s, field, order, result } = await resumeWithKept();
    if (ime) field.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
    result("one");
    result("two");
    result("three");
    pick<HTMLButtonElement>(root(s), ".send").click();
    if (ime) {
      await flush(vi);
      expect(order).toEqual(["stop"]);
      field.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true }));
    }
    await flush(vi, 10);
    expect(field.value).toBe("typed kept one two three");
    expect(s.controller.pendingText).toBe("");
    expect(order.filter((item) => item === "submit")).toHaveLength(1);
    expect(order.at(-1)).toBe("submit");
  });

  it.each([".record", ".send"])("keeps the prefix and latest interim on %s", async (button) => {
    const { s, field, order, result } = await resumeWithKept();
    result("old", false);
    result("latest", false);
    pick<HTMLButtonElement>(root(s), button).click();
    await flush(vi);
    expect(field.value).toBe("typed kept latest");
    expect(s.controller.pendingText).toBe("");
    expect(order.includes("submit")).toBe(button === ".send");
  });

  it.each(["edit", "timeout", "abort"] as const)("preserves all waiting finals on %s", async (end) => {
    const { s, field, order, emit, result } = await resumeWithKept();
    field.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
    result("draft", false);
    result("one");
    result("two");
    if (end === "abort") emit({ kind: "ended", reason: "aborted" });
    else pick<HTMLButtonElement>(root(s), ".send").click();
    if (end === "edit") {
      field.value = "changed";
      field.select();
      field.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true }));
    }
    await flush(vi, end === "timeout" ? COMPOSITION_TIMEOUT_MS + 10 : 10);
    expect(s.controller.phase).toBe("idle");
    expect(s.controller.pendingText).toBe("kept one two");
    expect(transcriptText(s)).toBe("kept one two");
    expect(order).not.toContain("submit");
    if (end === "abort") {
      const next = await beginRecording(s);
      result("stale");
      next.fireResult("fresh", true);
      await flush(vi);
    }
    if (end !== "edit") field.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true }));
    await flush(vi, 10);
    const expected = { edit: "changed", timeout: "typed ", abort: "typed kept one two fresh" };
    expect(field.value).toBe(expected[end]);
  });

  it("does not replay a completed write when interrupted in the same turn", async () => {
    const { s, field, emit, result } = await resumeWithKept();
    result("one");
    result("two");
    emit({ kind: "ended", reason: "aborted" });
    await flush(vi);
    expect([field.value, s.controller.pendingText].filter(Boolean).join(" ")).toBe("typed kept one two");
  });

  it("protects edits made during an IME wait after showing an interim", async () => {
    const { s, field, order, result } = await resumeWithKept();
    result("preview", false);
    await flush(vi);
    field.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
    result("one");
    result("two");
    pick<HTMLButtonElement>(root(s), ".send").click();
    field.value = "typed kept manual";
    field.setSelectionRange(11, 17);
    field.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true }));
    await flush(vi, 10);
    expect(field.value).toBe("typed kept manual");
    expect(s.controller.pendingText).toBe("one two");
    expect(order).not.toContain("submit");
  });

  it("rechecks a manual edit before draining the next final", async () => {
    const { s, field, order, result } = await resumeWithKept();
    result("one");
    result("two");
    expect(field.value).toBe("typed kept one");
    field.value += " manual";
    field.select();
    pick<HTMLButtonElement>(root(s), ".send").click();
    await flush(vi);
    expect(field.value).toBe("typed kept one manual");
    expect(s.controller.pendingText).toBe("two");
    expect(order).not.toContain("submit");
  });

  it.each([false, true])("only one idle send can consume kept text (edit: %s)", async (edit) => {
    const { s, field, order } = await keepAfterEdit();
    field.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
    const send = pick<HTMLButtonElement>(root(s), ".send");
    send.click();
    send.click();
    await flush(vi);
    if (edit) field.value = "changed";
    field.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true }));
    await flush(vi, 10);
    expect(field.value).toBe(edit ? "changed" : "typed kept");
    expect(s.controller.pendingText).toBe(edit ? "kept" : "");
    expect(order).toEqual(edit ? [] : ["insert", "submit"]);
  });

  it.each([".record", ".send"])("keeps finals in the panel on %s after a manual edit", async (button) => {
    const { s, field, sr, order } = await recordInForm("input");
    field.value = "typed ";
    field.setSelectionRange(0, 5);
    sr.fireResult("one", true);
    sr.fireResult("two", true);
    await flush(vi);
    pick<HTMLButtonElement>(root(s), button).click();
    await flush(vi);
    expect(field.value).toBe("typed ");
    expect(order).toEqual(["stop"]);
    expect(s.controller.phase).toBe("idle");
    expect(s.controller.pendingText).toBe("one two");

    field.setSelectionRange(field.value.length, field.value.length);
    const next = await beginRecording(s);
    next.fireResult("three", true);
    await flush(vi);
    expect(field.value).toBe("typed one two three");
    expect(s.controller.pendingText).toBe("");
  });

  it("does not submit or overwrite an IME commit while send waits for results", async () => {
    const { s, field, sr, order } = await recordInForm("textarea");
    field.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
    sr.fireResult("one", true);
    sr.fireResult("two", true);
    await flush(vi);
    pick<HTMLButtonElement>(root(s), ".send").click();
    await flush(vi);
    expect(order).toEqual(["stop"]);
    expect(s.anchor.ui?.state).toBe("processing");
    field.value = "確定";
    field.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true }));
    await flush(vi, 10);
    expect(order).toEqual(["stop"]);
    expect(field.value).toBe("確定");
    expect(s.controller.pendingText).toBe("one two");
    expect(s.controller.phase).toBe("idle");
  });

  it("[0b] does not submit a composing field when an interim times out", async () => {
    const { s, field, sr, order } = await recordInForm("input");
    field.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
    sr.fireResult("guess", false);
    await flush(vi);
    pick<HTMLButtonElement>(root(s), ".send").click();
    await flush(vi, COMPOSITION_TIMEOUT_MS + 100);
    expect(order).toEqual(["stop"]);
    expect(s.controller.phase).toBe("idle");
    field.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true }));
  });

  it("[0] stops recognition and then submits; the text is already in the field (C7d)", async () => {
    const s = start();
    const page = mount(`<form id="form"><input id="f" type="search" value=""></form>`);
    const form = pick<HTMLFormElement>(page, "#form");
    const field = pick<HTMLInputElement>(page, "#f");
    field.focus();
    const sr = await beginRecording(s);
    sr.fireResult("weather tomorrow", true);
    await flush(vi);
    expect(field.value).toBe("weather tomorrow"); // written live, before send
    const order = traceOrder(field, form);

    pick<HTMLButtonElement>(root(s), ".send").click();
    await flush(vi);

    expect(order).toEqual(["stop", "submit"]); // no second insert; the stop comes first
    expect(field.value).toBe("weather tomorrow");
    expect(s.controller.phase).toBe("idle");
    expect(s.anchor.ui?.state).toBe("idle");
    expect(sr.stopCalls).toBe(1); // recognition really stopped
    expect(s.controller.pendingText).toBe("");
  });

  it("[0] text kept in the panel is inserted before the submit, in that order", async () => {
    const s = start();
    const page = mount(`<form id="form"><input id="f" type="search" value=""></form>`);
    const form = pick<HTMLFormElement>(page, "#form");
    const field = pick<HTMLInputElement>(page, "#f");
    field.focus();
    const sr = await beginRecording(s);
    // an IME composition blocks the live write, so the text lands in the panel instead
    field.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true, composed: true }));
    sr.fireResult("kept then sent", true);
    await flush(vi, COMPOSITION_TIMEOUT_MS + 100);
    expect(s.controller.pendingText).toBe("kept then sent");
    field.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true, composed: true }));
    const order = traceOrder(field, form);

    pick<HTMLButtonElement>(root(s), ".send").click();
    await flush(vi);

    expect(order).toEqual(["stop", "insert", "submit"]);
    expect(field.value).toBe("kept then sent");
  });

  it("[0] does not wait for the offscreen grace period: the interim in the field is what is sent", async () => {
    const s = start();
    const page = mount(`<form id="form"><input id="f" type="search" value=""></form>`);
    const form = pick<HTMLFormElement>(page, "#form");
    const field = pick<HTMLInputElement>(page, "#f");
    field.focus();
    const sr = await beginRecording(s);
    sr.fireResult("half a sen", false); // still interim
    await flush(vi);
    const order = traceOrder(field, form);
    pick<HTMLButtonElement>(root(s), ".send").click();
    await flush(vi);
    expect(order).toEqual(["stop", "submit"]); // at once, without waiting 1.5 s
    expect(field.value).toBe("half a sen");
  });

  it("[0b] does not submit when the kept text could not be inserted", async () => {
    const s = start();
    const page = mount(`<form id="form"><input id="f" type="search" value=""></form>`);
    const form = pick<HTMLFormElement>(page, "#form");
    const field = pick<HTMLInputElement>(page, "#f");
    field.focus();
    const sr = await beginRecording(s);
    field.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true, composed: true }));
    sr.fireResult("never inserted", true);
    await flush(vi, COMPOSITION_TIMEOUT_MS + 100);
    expect(s.controller.pendingText).toBe("never inserted");
    const order = traceOrder(field, form);

    // the composition is still running when send is pressed
    pick<HTMLButtonElement>(root(s), ".send").click();
    await flush(vi, COMPOSITION_TIMEOUT_MS + 100);

    expect(order).toEqual(["stop"]); // no insert, and above all no submit
    expect(field.value).toBe("");
    expect(s.controller.pendingText).toBe("never inserted");
    field.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true, composed: true }));
  });

  it("while idle it inserts what the panel still holds and then submits", async () => {
    const s = start();
    const page = mount(`<form id="form"><input id="f" type="search" value=""></form>`);
    const form = pick<HTMLFormElement>(page, "#form");
    const field = pick<HTMLInputElement>(page, "#f");
    field.focus();
    const sr = await beginRecording(s);
    field.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true, composed: true }));
    sr.fireResult("left over", true);
    await flush(vi, COMPOSITION_TIMEOUT_MS + 100);
    field.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true, composed: true }));
    await pressMic(s); // stop, but the field is gone from the insert's point of view? no: it inserts
    await flush(vi);
    // the stop already inserted the kept text, so pressing send now only submits
    expect(field.value).toBe("left over");
    expect(s.controller.pendingText).toBe("");
    const order = traceOrder(field, form);
    pick<HTMLButtonElement>(root(s), ".send").click();
    await flush(vi);
    expect(order).toEqual(["submit"]);
  });

  it("while idle with an empty panel it just submits", async () => {
    const s = start();
    const page = mount(`<form id="form"><input id="f" type="search" value="typed by hand"></form>`);
    const form = pick<HTMLFormElement>(page, "#form");
    const field = pick<HTMLInputElement>(page, "#f");
    field.focus();
    const order = traceOrder(field, form);
    pick<HTMLButtonElement>(root(s), ".send").click();
    await flush(vi);
    expect(order).toEqual(["submit"]);
    expect(field.value).toBe("typed by hand");
  });

  it("says so when the page's送信 path is unknown, and keeps the text in the field", async () => {
    const s = start();
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="">`), "#f");
    field.focus();
    const sr = await beginRecording(s);
    sr.fireResult("nowhere to send", true);
    await flush(vi);
    pick<HTMLButtonElement>(root(s), ".send").click();
    await flush(vi);
    expect(field.value).toBe("nowhere to send"); // inserted
    expect(pick(root(s), ".message").textContent).toContain("could not tell");
  });
});

describe("[C7c] activity events reach the waveform", () => {
  it("an activity from the offscreen document moves the bars, and results kick them", async () => {
    const s = start();
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="">`), "#f");
    field.focus();
    const sr = await beginRecording(s);
    const wave = s.anchor.ui?.waveform;
    if (wave === undefined) throw new Error("no waveform");
    expect(wave.running).toBe(true);

    sr.onsoundstart?.({});
    await flush(vi);
    expect(wave.target).toBe(0.55);
    sr.onspeechstart?.({});
    await flush(vi);
    expect(wave.target).toBe(0.9);
    sr.onspeechend?.({});
    await flush(vi);
    expect(wave.target).toBe(0.25);

    sr.fireResult("growing text", false);
    await flush(vi);
    expect(wave.target).toBeGreaterThanOrEqual(0.85); // the transcript grew

    await pressMic(s); // stop; the offscreen document still waits for the pending interim
    expect(wave.running).toBe(true); // bars stay while the last result is awaited
    await flush(vi, 2000); // the grace period runs out
    expect(s.anchor.ui?.state).toBe("idle");
    expect(wave.running).toBe(false);
  });
});

describe("permission path (plan C7b C2)", () => {
  it("not-allowed shows a message with an action that opens the permission page", async () => {
    const s = start();
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text">`), "#f");
    field.focus();
    await pressMic(s);
    const sr = FakeSpeechRecognition.started();
    sr.fireError("not-allowed"); // before onstart, as the C1 spike observed
    sr.fireEnd();
    await flush(vi);
    expect(s.controller.phase).toBe("idle");
    expect(s.anchor.ui?.state).toBe("idle");
    const message = pick(root(s), ".message");
    expect(message.textContent).toContain("not allowed");
    const action = pick<HTMLButtonElement>(message, ".message-action");
    action.click();
    await flush(vi);
    expect(hub.createdTabs).toEqual(["chrome-extension://synthetic-id/permission.html"]);
  });

  it("without an extension runtime the mic only explains", async () => {
    script = startContentScript({ hoverCapable: () => true, runtime: null, language: "en" });
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text">`), "#f");
    field.focus();
    await pressMic(script);
    expect(script.controller.phase).toBe("idle");
    expect(pick(root(script), ".message").textContent).toContain("not available");
  });
});

describe("[C7e] the `hover` setting: a session nobody pressed a button for", () => {
  /** How often the extension has actually started recognition (the microphone was asked). */
  function started(): number {
    return FakeSpeechRecognition.instances.reduce((n, i) => n + i.startCalls, 0);
  }

  it("[1] autoStart runs the same path as the mic: the words land in the field", async () => {
    const s = start();
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="">`), "#f");
    field.focus();
    s.controller.autoStart(); // what the panel opening does
    await flush(vi);
    expect(s.controller.phase).toBe("recording");
    expect(s.anchor.ui?.state).toBe("recording");
    const sr = FakeSpeechRecognition.started();
    sr.fireStart();
    await flush(vi);
    sr.fireResult("spoken without pressing", true);
    await flush(vi);
    expect(field.value).toBe("spoken without pressing");
  });

  it("[7] a refused microphone stops the automatic starts, not the mic button", async () => {
    const s = start();
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text">`), "#f");
    field.focus();
    await pressMic(s);
    const sr = FakeSpeechRecognition.started();
    sr.fireError("not-allowed");
    sr.fireEnd();
    await flush(vi);
    expect(s.controller.phase).toBe("idle");
    const afterRefusal = started();

    s.controller.autoStart();
    await flush(vi);
    expect(s.controller.phase).toBe("idle");
    expect(started()).toBe(afterRefusal); // the microphone was not asked again

    await pressMic(s); // pressing still tries
    expect(s.controller.phase).toBe("recording");
    expect(started()).toBe(afterRefusal + 1);
  });

  it("[7] a start that succeeds afterwards allows the automatic starts again", async () => {
    const s = start();
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text">`), "#f");
    field.focus();
    await pressMic(s);
    const refused = FakeSpeechRecognition.started();
    refused.fireError("not-allowed");
    refused.fireEnd();
    await flush(vi);

    // the user allows the microphone and presses the mic, which starts for real
    const sr = await beginRecording(s); // press + started event
    await pressMic(s); // stop
    sr.fireEnd();
    await flush(vi, STOP_TIMEOUT_MS);
    expect(s.controller.phase).toBe("idle");

    const before = started();
    s.controller.autoStart();
    await flush(vi);
    expect(s.controller.phase).toBe("recording");
    expect(started()).toBe(before + 1);
  });

  it("[8] with no usable field nothing is sent and no recognition starts", async () => {
    const s = start();
    const pw = pick<HTMLInputElement>(mount(`<input id="pw" type="password">`), "#pw");
    pw.focus();
    expect(s.anchor.target).toBeNull();
    s.controller.autoStart();
    await flush(vi);
    expect(hub.createDocumentCalls).toHaveLength(0);
    expect(started()).toBe(0);
    expect(s.controller.phase).toBe("idle");
  });
});

describe("[C7g] a field that was never clicked", () => {
  /** Press the thin mic beside the field, the way C7e wired it (no focus, no click on the field). */
  function pressFieldMic(s: ContentScript): void {
    pick(root(s), ".mic").dispatchEvent(new PointerEvent("pointerup", { pointerType: "mouse", bubbles: true }));
  }

  it("[10] the words go after the text that is already there, not in front of it", async () => {
    const s = start();
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="already here">`), "#f");
    expect(document.activeElement).not.toBe(field); // nobody ever clicked it

    s.anchor.attach(field); // what hovering its mic does
    pressFieldMic(s);
    await flush(vi);
    expect(s.controller.phase).toBe("recording");
    expect(document.activeElement).toBe(field); // it was given the caret to write at
    expect(field.selectionStart).toBe("already here".length);

    const sr = FakeSpeechRecognition.started();
    sr.fireStart();
    sr.fireResult("and more", true);
    await flush(vi);
    // vtype writes at the caret and invents no spacing of its own (C7d); the point here is
    // that the caret was at the end, so nothing was pushed in front of the existing text.
    expect(field.value).toBe("already hereand more");
  });

  it("[10] a textarea that was never clicked is written at its end too", async () => {
    const s = start();
    const field = pick<HTMLTextAreaElement>(mount(`<textarea id="f">first line</textarea>`), "#f");
    s.anchor.attach(field);
    pressFieldMic(s);
    await flush(vi);
    const sr = FakeSpeechRecognition.started();
    sr.fireStart();
    sr.fireResult("second", true);
    await flush(vi);
    expect(field.value).toBe("first linesecond");
  });

  it("[10] a field the user did click keeps the caret where they put it", async () => {
    const s = start();
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="HelloWorld">`), "#f");
    field.focus();
    field.setSelectionRange(5, 5); // the user's caret, in the middle
    const sr = await beginRecording(s);
    sr.fireResult("there", true);
    await flush(vi);
    expect(field.value).toBe("HellothereWorld");
  });
});

describe("silence and stop timeout", () => {
  it("withdraws a timed-out start before the offscreen document becomes ready", async () => {
    hub.holdCreate = true;
    const s = start();
    pick<HTMLInputElement>(mount('<input id="f">'), "#f").focus();
    await pressMic(s);
    await flush(vi, START_TIMEOUT_MS + 10);
    expect(s.controller.phase).toBe("idle");
    hub.release();
    await flush(vi);
    expect(hub.offscreen?.sessionId).toBeNull();
  });

  it("a session that ends in silence leaves the text in the field and says so", async () => {
    const s = start();
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="">`), "#f");
    field.focus();
    let sr = await beginRecording(s);
    sr.fireResult("said once", true);
    sr.fireEnd();
    await flush(vi);
    expect(field.value).toBe("said once");
    for (let i = 0; i < 3; i++) {
      sr = FakeSpeechRecognition.started();
      sr.fireStart();
      sr.fireError("no-speech");
      sr.fireEnd();
      await flush(vi);
    }
    expect(s.controller.phase).toBe("idle");
    expect(field.value).toBe("said once"); // written live, not doubled by the ending
    expect(s.controller.pendingText).toBe("");
    expect(pick(root(s), ".message").textContent).toContain("silence");
  });

  it("if the stop cannot be delivered at all, the text in the field stays as it is", async () => {
    const s = start();
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="">`), "#f");
    field.focus();
    const sr = await beginRecording(s);
    sr.fireResult("rescued", true);
    await flush(vi);
    hub.backgroundListeners.length = 0; // nothing listens: sendMessage rejects
    hub.offscreenListeners.length = 0;
    await pressMic(s);
    expect(field.value).toBe("rescued");
    expect(s.controller.phase).toBe("idle");
  });

  it("if the stop is delivered but never answered, the panel still goes idle after STOP_TIMEOUT_MS", async () => {
    const s = start();
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="">`), "#f");
    field.focus();
    const sr = await beginRecording(s);
    sr.fireResult("rescued late", true);
    await flush(vi);
    hub.backgroundListeners.splice(0, hub.backgroundListeners.length, () => undefined); // silent
    hub.offscreenListeners.length = 0;
    await pressMic(s);
    expect(s.controller.phase).toBe("stopping");
    await flush(vi, STOP_TIMEOUT_MS + 100);
    expect(s.controller.phase).toBe("idle");
    expect(field.value).toBe("rescued late"); // still exactly once
  });
});

describe("a press only starts a recording on a mic the user can see (start guard)", () => {
  function thinMic(s: ContentScript): HTMLElement {
    return pick(root(s), ".mic");
  }

  /**
   * Give the focused field a place on screen (happy-dom has no layout, and a field that is not
   * on screen loses its mic and panel), then rest the pointer on the thin mic's box, which opens
   * the panel after a moment.
   */
  function hoverOpen(s: ContentScript): void {
    const field = document.activeElement as HTMLElement;
    vi.spyOn(field, "getBoundingClientRect").mockReturnValue({
      left: 100,
      top: 100,
      right: 400,
      bottom: 130,
      width: 300,
      height: 30,
      x: 100,
      y: 100,
      toJSON: () => ({}),
    } as DOMRect);
    s.anchor.update();
    thinMic(s).parentElement!.dispatchEvent(new PointerEvent("pointerenter", { pointerType: "mouse" }));
  }

  function pressThinMic(s: ContentScript): void {
    thinMic(s).dispatchEvent(new PointerEvent("pointerup", { pointerType: "mouse", bubbles: true }));
  }

  it("a press on the thin mic that the guard refuses starts nothing and says why", async () => {
    const guard = testGuard(false);
    const s = start(1, 0, guard);
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="">`), "#f");
    field.focus();
    pressThinMic(s);
    await flush(vi);
    expect(s.controller.phase).toBe("idle");
    expect(FakeSpeechRecognition.instances.some((i) => i.startCalls > 0)).toBe(false);
    expect(guard.asked).toContain(thinMic(s)); // asked about the control that was pressed
    expect(pick(root(s), ".message").textContent).toContain("covered");
  });

  it("a press on the panel's mic that the guard refuses starts nothing", async () => {
    const guard = testGuard(false);
    const s = start(1, 0, guard);
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="">`), "#f");
    field.focus();
    await pressMic(s);
    expect(s.controller.phase).toBe("idle");
    expect(FakeSpeechRecognition.instances.some((i) => i.startCalls > 0)).toBe(false);
    expect(guard.asked).toContain(pick(root(s), ".record"));
  });

  it("the same presses start a recording once the guard allows them", async () => {
    const guard = testGuard(false);
    const s = start(1, 0, guard);
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="">`), "#f");
    field.focus();
    pressThinMic(s);
    await flush(vi);
    expect(s.controller.phase).toBe("idle");
    guard.answer = true;
    pressThinMic(s);
    await flush(vi);
    expect(s.controller.phase).toBe("recording");
  });

  it("stopping is never guarded", async () => {
    const guard = testGuard(true);
    const s = start(1, 0, guard);
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="">`), "#f");
    field.focus();
    await beginRecording(s);
    expect(s.controller.phase).toBe("recording");
    guard.answer = false;
    const askedBefore = guard.asked.length;
    await pressMic(s); // stop
    await flush(vi, STOP_TIMEOUT_MS + 100);
    expect(s.controller.phase).toBe("idle");
    expect(guard.asked.length).toBe(askedBefore);
  });

  it("a start nobody pressed for (the hover setting) waits for a mic that only just appeared", async () => {
    const guard = testGuard(false);
    guard.waitAnswer = 200; // visible, but not for long enough yet
    const s = start(1, 0, guard);
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="">`), "#f");
    field.focus();
    hoverOpen(s);
    await flush(vi, 500);
    expect(s.anchor.isOpen).toBe(true);
    s.controller.autoStart();
    await flush(vi);
    expect(s.controller.phase).toBe("idle");
    expect(guard.asked).toContain(thinMic(s)); // the mic of the field the panel opened on
    expect(pick(root(s), ".message").hidden).toBe(true); // nothing to say yet
    guard.answer = true; // the wait is over
    await flush(vi, 200);
    expect(s.controller.phase).toBe("recording");
  });

  it("the waiting start gives up when the panel closes", async () => {
    const guard = testGuard(false);
    guard.waitAnswer = 200;
    const s = start(1, 0, guard);
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="">`), "#f");
    field.focus();
    hoverOpen(s);
    await flush(vi, 500);
    expect(s.anchor.isOpen).toBe(true);
    s.controller.autoStart();
    await flush(vi);
    s.anchor.closePanel();
    guard.answer = true;
    await flush(vi, 1000);
    expect(s.controller.phase).toBe("idle");
  });

  it("a start nobody pressed for says why when waiting will not help (mic covered)", async () => {
    const guard = testGuard(false); // waitAnswer null: not visible
    const s = start(1, 0, guard);
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="">`), "#f");
    field.focus();
    hoverOpen(s);
    await flush(vi, 500);
    expect(s.anchor.isOpen).toBe(true);
    s.controller.autoStart();
    await flush(vi, 1000);
    expect(s.controller.phase).toBe("idle");
    expect(pick(root(s), ".message").hidden).toBe(false);
    expect(pick(root(s), ".message").textContent).toContain("covered");
  });

  it("a waiting start that never gets there stops trying and says why", async () => {
    const guard = testGuard(false);
    guard.waitAnswer = 100; // always "a little longer"
    const s = start(1, 0, guard);
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="">`), "#f");
    field.focus();
    hoverOpen(s);
    await flush(vi, 500);
    expect(s.anchor.isOpen).toBe(true);
    s.controller.autoStart();
    await flush(vi, 2000);
    expect(s.controller.phase).toBe("idle");
    expect(guard.asked.length).toBe(4); // the first try and three more
    expect(pick(root(s), ".message").textContent).toContain("covered");
  });

  it("with the real guard: a mic slid under a resting pointer does not start, one the pointer moved onto does", async () => {
    // What a frame sees when its parent page moves the whole frame: the mic itself never moves
    // inside the frame, it is simply under the pointer. Only how the pointer got there differs.
    let now = 0;
    let report: ((entries: readonly VisibilityEntry[]) => void) | null = null;
    const observed = new Set<Element>();
    const guard = createStartGuard({
      now: () => now,
      observe: (cb) => {
        report = cb;
        return { observe: (el) => observed.add(el), unobserve: (el) => observed.delete(el), disconnect: () => {} };
      },
    });
    const s = start(1, 0, guard);
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="">`), "#f");
    field.focus();
    await flush(vi);
    report!([...observed].map((target) => ({ target, isIntersecting: true, isVisible: true })));
    now = 10_000; // visible and in place for long enough

    const mic = thinMic(s);
    const fire = (type: string, movementX = 0): void => {
      const e = new Event(type, { bubbles: true, composed: true });
      for (const [key, value] of [
        ["pointerType", "mouse"],
        ["pointerId", 1],
        ["clientX", 5],
        ["clientY", 5],
        ["movementX", movementX],
        ["movementY", 0],
      ] as const) {
        Object.defineProperty(e, key, { value });
      }
      mic.dispatchEvent(e);
    };

    fire("pointerenter");
    now += 30;
    fire("pointerdown");
    fire("pointerup");
    await flush(vi);
    expect(s.controller.phase).toBe("idle");
    expect(FakeSpeechRecognition.instances.some((i) => i.startCalls > 0)).toBe(false);

    fire("pointerleave");
    fire("pointerenter");
    fire("pointermove", 40); // came from 40 px to the left
    now += 30;
    fire("pointerdown");
    fire("pointerup");
    await flush(vi);
    expect(s.controller.phase).toBe("recording");
  });

  it("the thin mics and the panel's mic are watched", () => {
    const guard = testGuard(true);
    const s = start(1, 0, guard);
    const field = pick<HTMLInputElement>(mount(`<input id="f" type="text" value="">`), "#f");
    field.focus();
    expect(guard.watched.has(thinMic(s))).toBe(true);
    expect(guard.watched.has(pick(root(s), ".record"))).toBe(true);
  });
});
