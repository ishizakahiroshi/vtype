import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { SILENT_CYCLE_LIMIT, STOP_GRACE_MS } from "../src/offscreen/offscreen";
import { FakeChromeHub, FakeSpeechRecognition, flush } from "./fake-chrome";

// The offscreen document with the real vtype-core recognizer over a fake SpeechRecognition.
// Content scripts are represented by listeners registered on the hub; the background is real.

let hub: FakeChromeHub;
const received = new Map<string, Array<{ sessionId: string; event: Record<string, unknown> }>>();

function listen(tabId: number, frameId: number): void {
  const key = `${tabId}:${frameId}`;
  received.set(key, []);
  hub.contentRuntime(tabId, frameId).onMessage.addListener((m) => {
    received.get(key)?.push(m as { sessionId: string; event: Record<string, unknown> });
  });
}

function events(tabId: number, frameId = 0): Array<Record<string, unknown>> {
  return (received.get(`${tabId}:${frameId}`) ?? []).map((m) => m.event);
}

function finalsAndEnds() {
  return hub.eventsTo(1, 0).filter(({ event }) => event.kind === "ended" || event.isFinal === true);
}

async function startSession(tabId: number, sessionId: string, frameId = 0): Promise<FakeSpeechRecognition> {
  await hub.contentRuntime(tabId, frameId).sendMessage({ target: "background", type: "start", sessionId });
  await flush(vi);
  const sr = FakeSpeechRecognition.started();
  sr.fireStart();
  await flush(vi);
  return sr;
}

async function stopSession(tabId: number, sessionId: string): Promise<void> {
  await hub.contentRuntime(tabId, 0).sendMessage({ target: "background", type: "stop", sessionId });
  await flush(vi);
}

beforeEach(() => {
  vi.useFakeTimers();
  FakeSpeechRecognition.reset();
  received.clear();
  hub = new FakeChromeHub();
  hub.startBackground();
  listen(1, 0);
  listen(2, 0);
});

afterEach(() => {
  vi.useRealTimers();
});

describe("offscreen recognition session", () => {
  it("forwards started, interim and final results to the owner", async () => {
    const sr = await startSession(1, "s1");
    sr.fireResult("hel", false);
    sr.fireResult("hello", true);
    await flush(vi);
    expect(events(1)).toEqual([
      { kind: "started", recognitionId: expect.any(Number) },
      { kind: "result", recognitionId: expect.any(Number), isCurrent: true, transcript: "hel", isFinal: false },
      { kind: "result", recognitionId: expect.any(Number), isCurrent: true, transcript: "hello", isFinal: true },
    ]);
    expect(sr.lang).toBe("ja-JP");
    expect(hub.offscreen?.sessionId).toBe("s1");
  });

  it("[C7c] forwards the recognizer's activity events to the owner", async () => {
    const sr = await startSession(1, "s1");
    sr.onaudiostart?.({});
    sr.onsoundstart?.({});
    sr.onspeechstart?.({});
    sr.onspeechend?.({});
    sr.onaudioend?.({});
    await flush(vi);
    expect(events(1).filter((e) => e.kind === "activity").map((e) => e.activity)).toEqual([
      "audiostart",
      "soundstart",
      "speechstart",
      "speechend",
      "audioend",
    ]);
    expect(events(1).every((e) => e.kind !== "activity" || typeof e.recognitionId === "number")).toBe(true);
  });

  it("[C7c] activity events of an instance older than the session are dropped", async () => {
    const first = await startSession(1, "s1");
    await hub.contentRuntime(2, 0).sendMessage({ target: "background", type: "start", sessionId: "s2" });
    await flush(vi);
    const before = events(2).length;
    first.onsoundstart?.({}); // the superseded instance still fires
    await flush(vi);
    expect(events(2).length).toBe(before);
  });

  it.each(["stop", "supersede", "error"])("isolates a pending recognition after %s", async (action) => {
    await hub.contentRuntime(1, 0).sendMessage({ target: "background", type: "start", sessionId: "s1" });
    await flush(vi);
    const old = FakeSpeechRecognition.started(); // no native start event yet
    if (action === "stop") await stopSession(1, "s1");
    if (action === "error") old.fireError("audio-capture");
    const next = await startSession(2, "s2");
    old.fireResult("同文", true);
    old.fireEnd();
    next.fireResult("同文", true);
    await flush(vi);
    expect(events(2).filter((e) => e.kind === "result").map((e) => e.transcript)).toEqual(["同文"]);
    expect(FakeSpeechRecognition.started()).toBe(next);
  });

  it.each([1, 2])("ignores a late error after cancelling at cycle %i", async (cycles) => {
    const old = await startSession(1, "s1");
    if (cycles === 2) {
      old.fireEnd();
      await flush(vi);
      FakeSpeechRecognition.started().fireStart();
    }
    const next = await startSession(2, "s2");
    old.fireError("aborted");
    old.fireEnd();
    await flush(vi);
    expect(FakeSpeechRecognition.started()).toBe(next);
    expect(hub.offscreen?.recognizer.isRecording()).toBe(true);
  });

  it("a late final cannot clear the next recording's processing state", async () => {
    const old = await startSession(1, "s1");
    await stopSession(1, "s1");
    const next = await startSession(2, "s2");
    next.onaudioend?.({});
    old.fireResult("old", true);
    await flush(vi);
    expect(hub.offscreen?.recognizer.getState().processing).toBe(true);
    expect(events(2).some((e) => e.kind === "result")).toBe(false);
  });

  it("user stop with nothing pending ends at once with reason user", async () => {
    const sr = await startSession(1, "s1");
    sr.fireResult("done", true);
    await stopSession(1, "s1");
    expect(sr.stopCalls).toBe(1);
    expect(events(1).at(-1)).toEqual({ kind: "ended", reason: "user" });
    expect(hub.offscreen?.sessionId).toBeNull();
  });

  it.each(["interim", "no interim", "end before stop", "end after stop"])(
    "delivers a short utterance once before ending (%s)",
    async (trace) => {
      const sr = await startSession(1, "s1");
      sr.onspeechstart?.({});
      if (trace === "interim") sr.fireResult("短", false);
      sr.onspeechend?.({});
      await flush(vi, 40);
      if (trace === "end before stop") sr.fireEnd();
      await stopSession(1, "s1");
      expect(sr.stopCalls).toBe(trace === "end before stop" ? 0 : 1);
      expect(hub.offscreen?.recognizer.isActive()).toBe(false);
      if (trace === "end after stop") sr.fireEnd();
      await flush(vi, 100);
      sr.fireResult("短文", true);
      sr.fireEnd();
      await flush(vi);
      expect(events(1).filter((e) => e.kind === "result")).toHaveLength(trace === "interim" ? 2 : 1);
      expect(finalsAndEnds()).toMatchObject([
        { sessionId: "s1", event: { kind: "result", recognitionId: 1, isCurrent: false, transcript: "短文" } },
        { sessionId: "s1", event: { kind: "ended", reason: "user" } },
      ]);
      expect(FakeSpeechRecognition.instances.filter((r) => r.startCalls > 0)).toHaveLength(1);
    },
  );

  it.each(["silent", "not started", "no match", "already final"])("stops immediately when %s", async (trace) => {
    await hub.contentRuntime(1, 0).sendMessage({ target: "background", type: "start", sessionId: "s1" });
    await flush(vi);
    const sr = FakeSpeechRecognition.started();
    if (trace !== "not started") {
      sr.fireStart();
      sr.onaudiostart?.({});
    }
    if (trace !== "silent") sr.onsoundstart?.({});
    if (trace === "no match") sr.onnomatch?.({});
    if (trace === "already final") sr.fireResult("", true);
    await flush(vi, 40);
    await stopSession(1, "s1");
    expect(sr.stopCalls).toBe(1);
    expect(events(1).filter((e) => e.kind === "ended")).toEqual([{ kind: "ended", reason: "user" }]);
  });

  it.each(["sound", "speech"])("keeps a delayed final after %s without an interim", async (kind) => {
    const sr = await startSession(1, "s1");
    if (kind === "speech") sr.onspeechstart?.({});
    else sr.onsoundstart?.({});
    await stopSession(1, "s1");
    await flush(vi, STOP_GRACE_MS - 100);
    sr.fireResult("late words", true);
    await flush(vi);
    expect(finalsAndEnds().map(({ event }) => event.transcript ?? event.reason)).toEqual(["late words", "user"]);
  });

  it("bounds the wait for speech without an interim, even on a repeated stop", async () => {
    const sr = await startSession(1, "s1");
    sr.onspeechstart?.({});
    await stopSession(1, "s1");
    sr.fireResult("late interim", false);
    await flush(vi, 100);
    expect(events(1).filter((e) => e.kind === "result" || e.kind === "ended")).toHaveLength(0);
    await stopSession(1, "s1");
    await flush(vi, STOP_GRACE_MS - 90);
    sr.fireResult("too late", true);
    await flush(vi, STOP_GRACE_MS);
    expect(sr.stopCalls).toBe(1);
    expect(finalsAndEnds()).toMatchObject([{ sessionId: "s1", event: { kind: "ended", reason: "user" } }]);
  });

  it.each([
    { delay: 40, end: "natural", expected: [1, "user"] },
    { delay: 300, end: "natural", expected: ["user"] },
    { delay: 40, end: "no-speech", expected: ["user"] },
  ])("only waits for recent sound across an auto-restart ($end, $delay ms)", async ({ delay, end, expected }) => {
    const first = await startSession(1, "s1");
    first.onsoundstart?.({});
    if (end === "no-speech") first.fireError(end);
    first.fireEnd();
    await flush(vi);
    const second = FakeSpeechRecognition.started();
    second.fireStart();
    await flush(vi, delay);
    await stopSession(1, "s1");
    expect(second.stopCalls).toBe(1);
    await flush(vi, 100);
    first.fireResult("short", true);
    await flush(vi);
    expect(finalsAndEnds().map(({ event }) => event.recognitionId ?? event.reason)).toEqual(expected);
  });

  it("ends once if the native stop delivers a final synchronously", async () => {
    const sr = await startSession(1, "s1");
    sr.onspeechstart?.({});
    sr.stop = () => sr.fireResult("short", true);
    await stopSession(1, "s1");
    await flush(vi, STOP_GRACE_MS);
    expect(finalsAndEnds().map(({ event }) => event.kind)).toEqual(["result", "ended"]);
  });

  it("a final from a settled cycle cannot take the place of the one being stopped", async () => {
    const first = await startSession(1, "s1");
    first.fireResult("first", true);
    first.fireEnd();
    await flush(vi);
    const second = FakeSpeechRecognition.started();
    second.fireStart();
    second.onspeechstart?.({});
    first.onspeechstart?.({}); // a late activity must not change which final we wait for
    await stopSession(1, "s1");
    first.fireResult("stale", true);
    await flush(vi, 100);
    second.fireResult("second", true);
    await flush(vi);
    expect(finalsAndEnds().map(({ event }) => event.transcript ?? event.reason)).toEqual(["first", "second", "user"]);
  });

  it.each(["restart", "aborted"])("routes a stopped tail only to the old session on %s", async (reason) => {
    const old = await startSession(1, "s1");
    old.onspeechstart?.({});
    await stopSession(1, "s1");
    if (reason === "aborted") {
      await hub.backgroundChrome().runtime.sendMessage({ target: "offscreen", type: "abort", sessionId: "s1" });
    }
    const next = await startSession(1, "s2");
    expect(next.abortCalls).toBe(0);
    await flush(vi, 100);
    old.fireResult("old", true);
    old.fireResult("old", true); // duplicate after the requested final was delivered
    old.fireEnd();
    next.fireResult("new", true);
    await flush(vi, STOP_GRACE_MS);
    // Each session has its own ordered outbox. Their deliveries may interleave.
    const deliveries = finalsAndEnds();
    expect(deliveries).toHaveLength(reason === "aborted" ? 2 : 3);
    expect(deliveries.filter((m) => m.sessionId === "s1").map((m) => m.event)).toMatchObject(
      reason === "aborted" ? [{ kind: "ended", reason: "aborted" }] : [
        { kind: "result", isCurrent: false, transcript: "old" },
        { kind: "ended", reason: "user" },
      ],
    );
    expect(deliveries.filter((m) => m.sessionId === "s2")).toMatchObject([
      { sessionId: "s2", event: { kind: "result", isCurrent: true, transcript: "new" } },
    ]);
    expect(hub.offscreen?.sessionId).toBe("s2");
  });

  it.each(["deliver", "abort", "expire"])("isolates a stopped tab while another records (%s)", async (action) => {
    const first = await startSession(1, "s1");
    first.onspeechstart?.({});
    await stopSession(1, "s1");
    const second = await startSession(2, "s2");
    await stopSession(1, "s1"); // redundant request during the old session's grace period
    if (action === "abort") {
      await hub.backgroundChrome().runtime.sendMessage({ target: "offscreen", type: "abort", tabId: 1 });
    }
    await flush(vi, action === "expire" ? STOP_GRACE_MS + 50 : 100);
    first.fireResult("first", true);
    second.fireResult("second", true);
    await flush(vi, STOP_GRACE_MS);
    expect(finalsAndEnds().map(({ event }) => event.transcript ?? event.reason)).toEqual(
      action === "deliver" ? ["first", "user"] : [action === "abort" ? "aborted" : "user"],
    );
    expect(events(2).map((e) => e.transcript ?? e.kind)).toEqual(["started", "second"]);
    expect(hub.offscreen?.sessionId).toBe("s2");
  });

  it("user stop with a pending interim waits for the late final of the old instance (isCurrent: false)", async () => {
    const sr = await startSession(1, "s1");
    sr.fireResult("こんに", false);
    await stopSession(1, "s1");
    expect(events(1).some((e) => e.kind === "ended")).toBe(false);
    sr.fireResult("こんにちは", true); // Chrome delivers it after stop() from the replaced instance
    await flush(vi);
    const tail = events(1).slice(-2);
    expect(tail[0]).toMatchObject({ kind: "result", transcript: "こんにちは", isFinal: true, isCurrent: false });
    expect(tail[1]).toEqual({ kind: "ended", reason: "user" });
  });

  it.each(["before", "after"])("keeps both finals when the newer one arrives %s stop", async (when) => {
    const first = await startSession(1, "s1");
    first.fireResult("同", false);
    first.fireEnd();
    await flush(vi);
    const second = FakeSpeechRecognition.started();
    second.fireStart();
    second.fireResult("同", false);
    if (when === "before") second.fireResult("同文", true);
    await stopSession(1, "s1");
    if (when === "after") second.fireResult("同文", true);
    await flush(vi, 10);
    first.fireResult("同文", true);
    await flush(vi);
    expect(events(1).slice(-3)).toMatchObject([
      { kind: "result", isFinal: true, transcript: "同文", recognitionId: 1 },
      { kind: "result", isFinal: true, transcript: "同文", recognitionId: 2 },
      { kind: "ended", reason: "user" },
    ]);
  });

  it.each(["sound", "interim"])("delivers finals in recording order when the earlier %s settles last", async (hint) => {
    const first = await startSession(1, "s1");
    if (hint === "sound") first.onsoundstart?.({});
    else first.fireResult("pre", false);
    first.fireEnd();
    await flush(vi);
    const second = FakeSpeechRecognition.started();
    second.fireStart();
    second.onspeechstart?.({});
    second.fireResult("second", true);
    await flush(vi, 100);
    first.fireResult("first", true);
    await stopSession(1, "s1");
    expect(finalsAndEnds().map(({ event }) => event.transcript ?? event.reason)).toEqual(["first", "second", "user"]);
  });

  it("does not hold back a later final forever when an earlier sound is abandoned", async () => {
    const first = await startSession(1, "s1");
    first.onsoundstart?.({});
    first.fireEnd();
    await flush(vi);
    const second = FakeSpeechRecognition.started();
    second.fireStart();
    second.fireResult("second", true);
    await flush(vi, 350);
    expect(finalsAndEnds().map(({ event }) => event.transcript)).toEqual(["second"]);
  });

  it("the grace period is bounded", async () => {
    const sr = await startSession(1, "s1");
    sr.fireResult("pending", false);
    await stopSession(1, "s1");
    await flush(vi, STOP_GRACE_MS - 100);
    expect(events(1).some((e) => e.kind === "ended")).toBe(false);
    await flush(vi, 200);
    expect(events(1).at(-1)).toEqual({ kind: "ended", reason: "user" });
  });

  it("Chrome ending a recognition by itself starts the next cycle (recording lasts until the user stops)", async () => {
    const first = await startSession(1, "s1");
    first.fireResult("one", true);
    first.fireEnd();
    await flush(vi);
    const second = FakeSpeechRecognition.started();
    expect(second).not.toBe(first);
    expect(second.startCalls).toBe(1);
    second.fireStart();
    second.fireResult("two", true);
    await flush(vi);
    expect(events(1).filter((e) => e.kind === "result").map((e) => e.transcript)).toEqual(["one", "two"]);
    expect(events(1).some((e) => e.kind === "ended")).toBe(false);
    expect(events(1).filter((e) => e.kind === "started")).toHaveLength(1);
  });

  it(`ends with silence after ${SILENT_CYCLE_LIMIT} cycles in a row without text; text resets the count`, async () => {
    let sr = await startSession(1, "s1");
    sr.fireError("no-speech");
    sr.fireEnd();
    await flush(vi);
    sr = FakeSpeechRecognition.started();
    sr.fireStart();
    sr.fireResult("heard", true); // resets
    sr.fireEnd();
    await flush(vi);
    for (let i = 0; i < SILENT_CYCLE_LIMIT; i++) {
      expect(events(1).some((e) => e.kind === "ended")).toBe(false);
      sr = FakeSpeechRecognition.started();
      sr.fireStart();
      sr.fireError("no-speech");
      sr.fireEnd();
      await flush(vi);
    }
    expect(events(1).at(-1)).toEqual({ kind: "ended", reason: "silence" });
  });

  it("not-allowed ends the session with the code (offscreen cannot prompt; C1 spike)", async () => {
    await hub.contentRuntime(1, 0).sendMessage({ target: "background", type: "start", sessionId: "s1" });
    await flush(vi);
    const sr = FakeSpeechRecognition.started();
    sr.fireError("not-allowed");
    sr.fireEnd();
    await flush(vi);
    expect(events(1).at(-1)).toEqual({ kind: "ended", reason: "error", code: "not-allowed" });
    expect(FakeSpeechRecognition.instances.filter((i) => i.startCalls > 0)).toHaveLength(1); // no retry loop
  });

  it("a late error from an older instance does not end the session", async () => {
    const first = await startSession(1, "s1");
    first.fireEnd(); // natural end: next cycle
    await flush(vi);
    const second = FakeSpeechRecognition.started();
    second.fireStart();
    first.fireError("network"); // late, from the replaced instance: ends the current recording in core
    await flush(vi);
    expect(events(1).some((e) => e.kind === "ended")).toBe(false);
    const third = FakeSpeechRecognition.started();
    expect(third).not.toBe(second);
  });

  it("stop for an unknown session is answered with ended:user so the page does not wait", async () => {
    const sr = await startSession(1, "s1");
    sr.fireResult("x", true);
    await stopSession(1, "s1");
    const before = events(1).length;
    await stopSession(1, "s1"); // again: the session is already gone
    expect(events(1).slice(before)).toEqual([{ kind: "ended", reason: "user" }]);
  });
});
