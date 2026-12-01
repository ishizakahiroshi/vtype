import { afterEach, describe, expect, it, vi } from "vitest";
import {
  POINTER_REST_MS,
  STILL_FOR_MS,
  VISIBLE_FOR_MS,
  createStartGuard,
  type VisibilityEntry,
  type VisibilityObserverFactory,
} from "../src/content/visibility";

/** An IntersectionObserver v2 stand-in whose reports the test sends by hand. */
function fakeObserver(): {
  factory: VisibilityObserverFactory;
  report(entries: VisibilityEntry[]): void;
  observed: Set<Element>;
  options: unknown;
} {
  let callback: ((entries: readonly VisibilityEntry[]) => void) | null = null;
  const observed = new Set<Element>();
  const fake = {
    options: undefined as unknown,
    observed,
    factory: ((cb, options) => {
      callback = cb;
      fake.options = options;
      return {
        observe: (el: Element) => observed.add(el),
        unobserve: (el: Element) => observed.delete(el),
        disconnect: () => observed.clear(),
      };
    }) as VisibilityObserverFactory,
    report(entries: VisibilityEntry[]): void {
      callback?.(entries);
    },
  };
  return fake;
}

describe("start guard (the press must land on a control the user can see)", () => {
  it("asks the browser for v2 visibility, over the whole control", () => {
    const io = fakeObserver();
    const guard = createStartGuard({ now: () => 0, observe: io.factory });
    const el = document.createElement("button");
    guard.watch(el);
    expect(io.observed.has(el)).toBe(true);
    expect(io.options).toEqual({ trackVisibility: true, delay: 100, threshold: 1 });
  });

  it("allows a press only after the control has been visible and still long enough", () => {
    let t = 1000;
    const io = fakeObserver();
    const guard = createStartGuard({ now: () => t, observe: io.factory });
    const el = document.createElement("button");
    guard.watch(el);
    expect(guard.allows(el)).toBe(false); // nothing reported yet
    t = 1100;
    io.report([{ target: el, isIntersecting: true, isVisible: true }]);
    t = 1100 + VISIBLE_FOR_MS - 1;
    expect(guard.allows(el)).toBe(false);
    t = 1100 + Math.max(VISIBLE_FOR_MS, STILL_FOR_MS);
    expect(guard.allows(el)).toBe(true);
  });

  it("refuses a control that is covered or made transparent (isVisible false)", () => {
    let t = 0;
    const io = fakeObserver();
    const guard = createStartGuard({ now: () => t, observe: io.factory });
    const el = document.createElement("button");
    guard.watch(el);
    io.report([{ target: el, isIntersecting: true, isVisible: true }]);
    t = 5000;
    expect(guard.allows(el)).toBe(true);
    io.report([{ target: el, isIntersecting: true, isVisible: false }]);
    expect(guard.allows(el)).toBe(false);
    // Visible again: the wait starts over.
    t = 5100;
    io.report([{ target: el, isIntersecting: true, isVisible: true }]);
    t = 5100 + VISIBLE_FOR_MS - 1;
    expect(guard.allows(el)).toBe(false);
  });

  it("refuses a control that is off screen, even if reported visible", () => {
    let t = 0;
    const io = fakeObserver();
    const guard = createStartGuard({ now: () => t, observe: io.factory });
    const el = document.createElement("button");
    guard.watch(el);
    io.report([{ target: el, isIntersecting: false, isVisible: true }]);
    t = 5000;
    expect(guard.allows(el)).toBe(false);
  });

  it("refuses a control that has just been moved under the pointer", () => {
    let t = 0;
    const io = fakeObserver();
    const guard = createStartGuard({ now: () => t, observe: io.factory });
    const el = document.createElement("button");
    guard.watch(el);
    io.report([{ target: el, isIntersecting: true, isVisible: true }]);
    t = 5000;
    guard.moved(el);
    t = 5000 + STILL_FOR_MS - 1;
    expect(guard.allows(el)).toBe(false);
    t = 5000 + STILL_FOR_MS;
    expect(guard.allows(el)).toBe(true);
  });

  it("refuses everything when the browser has no IntersectionObserver v2", () => {
    const guard = createStartGuard({ now: () => 99_999, observe: null });
    const el = document.createElement("button");
    guard.watch(el);
    expect(guard.allows(el)).toBe(false);
  });

  it("refuses a control it is not watching", () => {
    const io = fakeObserver();
    const guard = createStartGuard({ now: () => 99_999, observe: io.factory });
    expect(guard.allows(document.createElement("button"))).toBe(false);
  });

  it("wait() says how long until a press would be allowed, or null when waiting cannot help", () => {
    let t = 0;
    const io = fakeObserver();
    const guard = createStartGuard({ now: () => t, observe: io.factory });
    const el = document.createElement("button");
    guard.watch(el);
    expect(guard.wait(el)).toBeNull(); // not seen yet
    t = 100;
    io.report([{ target: el, isIntersecting: true, isVisible: true }]);
    t = 300;
    expect(guard.wait(el)).toBe(Math.max(VISIBLE_FOR_MS - 200, STILL_FOR_MS - 300));
    t = 5000;
    expect(guard.wait(el)).toBe(0);
    io.report([{ target: el, isIntersecting: true, isVisible: false }]);
    expect(guard.wait(el)).toBeNull();
  });

  it("happy-dom has no v2, so the default guard refuses", () => {
    const guard = createStartGuard({ doc: document, now: () => 99_999 });
    const el = document.createElement("button");
    document.body.append(el);
    guard.watch(el);
    expect(guard.allows(el)).toBe(false);
    guard.dispose();
    el.remove();
  });
});

describe("start guard: the pointer has to come to the control, not the control to the pointer", () => {
  // A parent page can move the whole frame a mic is in; nothing inside the frame sees that, so
  // the mic never counts as moved. What the frame does see is how the pointer got onto the mic.

  /** A control at (100, 100), 28 px square, visible and in place for long enough. */
  function settled(): {
    guard: ReturnType<typeof createStartGuard>;
    el: HTMLElement;
    clock: { t: number };
    io: ReturnType<typeof fakeObserver>;
  } {
    const clock = { t: 0 };
    const io = fakeObserver();
    const guard = createStartGuard({ now: () => clock.t, observe: io.factory });
    const el = document.createElement("button");
    el.getBoundingClientRect = () =>
      ({ left: 100, top: 100, right: 128, bottom: 128, width: 28, height: 28, x: 100, y: 100 }) as DOMRect;
    guard.watch(el);
    io.report([{ target: el, isIntersecting: true, isVisible: true }]);
    clock.t = 10_000;
    return { guard, el, clock, io };
  }

  function pointer(
    el: Element,
    type: string,
    init: { pointerType?: string; x?: number; y?: number; dx?: number; dy?: number } = {},
  ): void {
    const e = new Event(type, { bubbles: true, composed: true });
    for (const [key, value] of [
      ["pointerType", init.pointerType ?? "mouse"],
      ["clientX", init.x ?? 110],
      ["clientY", init.y ?? 110],
      ["movementX", init.dx ?? 0],
      ["movementY", init.dy ?? 0],
    ] as const) {
      Object.defineProperty(e, key, { value });
    }
    el.dispatchEvent(e);
  }

  afterEach(() => {
    vi.useRealTimers();
  });

  it("refuses a mouse press on a control that arrived under a pointer that kept still", () => {
    const { guard, el, clock } = settled();
    // What a frame sees when its parent slides it under a resting pointer: the pointer is just
    // there (enter, maybe a move with no movement of its own), and then it presses.
    pointer(el, "pointerenter");
    pointer(el, "pointermove");
    clock.t += 50;
    pointer(el, "pointerdown");
    expect(guard.allows(el)).toBe(false);
    expect(guard.wait(el)).toBeNull(); // this press stays refused, however long it is held
  });

  it("refuses it too when the hand trembles a little on the way", () => {
    const { guard, el, clock } = settled();
    pointer(el, "pointerenter", { x: 112, y: 112 });
    pointer(el, "pointermove", { x: 112, y: 112, dx: 2, dy: 1 }); // came from (110, 111): inside
    clock.t += 50;
    pointer(el, "pointerdown", { x: 112, y: 112 });
    expect(guard.allows(el)).toBe(false);
  });

  it("allows a mouse press right away when the pointer moved onto the control", () => {
    const { guard, el, clock } = settled();
    pointer(el, "pointerenter", { x: 105, y: 110 });
    pointer(el, "pointermove", { x: 105, y: 110, dx: 30, dy: 0 }); // came from (75, 110): outside
    clock.t += 20;
    pointer(el, "pointerdown", { x: 105, y: 110 });
    expect(guard.allows(el)).toBe(true);
  });

  it("allows a mouse press after the pointer has rested on the control long enough", () => {
    const { guard, el, clock } = settled();
    pointer(el, "pointerenter");
    clock.t += POINTER_REST_MS;
    pointer(el, "pointerdown");
    expect(guard.allows(el)).toBe(true);
  });

  it("after the control moves, the pointer on it counts from the move", () => {
    vi.useFakeTimers();
    const { guard, el, clock } = settled();
    pointer(el, "pointerenter", { x: 105, y: 110 });
    pointer(el, "pointermove", { x: 105, y: 110, dx: 30, dy: 0 });
    clock.t += POINTER_REST_MS;
    guard.moved(el);
    clock.t += Math.min(STILL_FOR_MS, POINTER_REST_MS) - 1;
    pointer(el, "pointerdown");
    expect(guard.allows(el)).toBe(false);
    pointer(el, "pointerup");
    vi.runAllTimers();
    clock.t += Math.max(STILL_FOR_MS, POINTER_REST_MS) - Math.min(STILL_FOR_MS, POINTER_REST_MS) + 1;
    pointer(el, "pointerdown");
    expect(guard.allows(el)).toBe(true); // it has stayed under the pointer long enough since
  });

  it("forgets the pointer once it leaves", () => {
    const { guard, el, clock } = settled();
    pointer(el, "pointerenter", { x: 105, y: 110 });
    pointer(el, "pointermove", { x: 105, y: 110, dx: 30, dy: 0 });
    pointer(el, "pointerleave");
    clock.t += POINTER_REST_MS;
    pointer(el, "pointerenter");
    clock.t += 10;
    pointer(el, "pointerdown");
    expect(guard.allows(el)).toBe(false);
  });

  it("a start nobody pressed for (hover setting) waits for a pointer that did not move onto the control", () => {
    const { guard, el, clock } = settled();
    pointer(el, "pointerenter");
    clock.t += 100;
    expect(guard.allows(el)).toBe(false);
    expect(guard.wait(el)).toBe(POINTER_REST_MS - 100);
    clock.t += POINTER_REST_MS - 100;
    expect(guard.allows(el)).toBe(true);
  });

  it("a start nobody pressed for goes at once when the pointer moved onto the control", () => {
    const { guard, el } = settled();
    pointer(el, "pointerenter", { x: 105, y: 110 });
    pointer(el, "pointermove", { x: 105, y: 110, dx: 30, dy: 0 });
    expect(guard.allows(el)).toBe(true);
  });

  it("does not hold a tap to it (touch cannot hover)", () => {
    const { guard, el } = settled();
    pointer(el, "pointerenter", { pointerType: "touch" });
    pointer(el, "pointerdown", { pointerType: "touch" });
    expect(guard.allows(el)).toBe(true);
  });

  it("does not hold a key press to it, and a refused press ends with its pointerup", () => {
    vi.useFakeTimers();
    const { guard, el, clock } = settled();
    pointer(el, "pointerenter");
    clock.t += 10;
    pointer(el, "pointerdown");
    expect(guard.allows(el)).toBe(false);
    pointer(el, "pointerup");
    vi.runAllTimers();
    pointer(el, "pointerleave");
    // No press going on now and no pointer on it (a keyboard press, for example).
    expect(guard.allows(el)).toBe(true);
    pointer(el, "pointerdown"); // a mouse press that was not prepared (no pointer had come)
    expect(guard.allows(el)).toBe(false);
    el.dispatchEvent(new Event("keydown"));
    expect(guard.allows(el)).toBe(true); // the key press is what is going on now
  });

  it("stops listening to a control it no longer watches", () => {
    const { guard, el, clock, io } = settled();
    guard.unwatch(el);
    pointer(el, "pointerenter");
    clock.t += 10;
    pointer(el, "pointerdown"); // would be a refused press, if anyone were listening
    guard.watch(el);
    io.report([{ target: el, isIntersecting: true, isVisible: true }]);
    clock.t += Math.max(VISIBLE_FOR_MS, STILL_FOR_MS);
    expect(guard.allows(el)).toBe(true);
  });
});
