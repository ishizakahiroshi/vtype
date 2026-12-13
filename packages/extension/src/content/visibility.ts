// Whether a press on one of vtype's own buttons may start a recording.
//
// The mics are on every page, in every frame, so the page decides what is drawn around them.
// A page can make a mic invisible without touching it (a transparent iframe holding the field,
// something drawn over the mic) or move it under the pointer just before a click. A press that
// reaches the mic in either case was not meant for it, and a recording must not start from it.
//
// The browser answers this itself: IntersectionObserver v2 (`trackVisibility`) reports
// `isVisible` only when nothing covers the element and nothing makes it transparent, across
// frames as well. A press may start a recording when the control it landed on has been visible
// for VISIBLE_FOR_MS and has not moved for STILL_FOR_MS — the same idea as Chrome's own guard
// on its permission prompts. Only *starting* is guarded: stopping must always work.
//
// "Has not moved" is only known for moves inside this frame (the anchor reports them). A parent
// page can move the whole frame, and nothing inside the frame sees that. So a press by a pointer
// that hovers (mouse, pen) must also show that the pointer came to the control and not the other
// way round: either the pointer moved onto it (a pointermove that started outside the control),
// or it has rested on it for POINTER_REST_MS. A control slid under a pointer that keeps still
// gets neither. Touch has no hover, so a tap cannot show this (see the note at `pressed`).
//
// Without IntersectionObserver v2 nothing can be known, so nothing starts.

/** How long a control must have been fully visible before a press on it may start a recording. */
export const VISIBLE_FOR_MS = 500;
/** How long a control must have stayed where it is before a press on it may start a recording. */
export const STILL_FOR_MS = 500;
/** How long a pointer that did not move onto the control must rest on it before pressing. */
export const POINTER_REST_MS = 500;
/** The smallest delay IntersectionObserver v2 accepts with trackVisibility. */
const OBSERVER_DELAY_MS = 100;

export interface StartGuard {
  /** Start watching a control that can start a recording. */
  watch(el: Element): void;
  unwatch(el: Element): void;
  /** The control was put somewhere else on screen. */
  moved(el: Element): void;
  /** Whether a press on `el` right now may start a recording. */
  allows(el: Element): boolean;
  /**
   * Milliseconds until `allows(el)` turns true if nothing changes in the meantime (0: it is
   * true now), or null when waiting cannot make it true (not visible, no IntersectionObserver
   * v2, or the press going on was refused).
   */
  wait(el: Element): number | null;
  dispose(): void;
}

interface Seen {
  visible: boolean;
  /** When `visible` last turned true. */
  since: number;
  /** When the control was last moved (or started being watched). */
  movedAt: number;
  /** When a hovering pointer came over the control, or null while none is over it. */
  hoverSince: number | null;
  /** A hovering pointer moved onto the control from outside it (and it has not moved since). */
  arrived: boolean;
  /**
   * The press going on (between pointerdown and the end of its pointerup / click), and whether
   * it showed that the pointer came to the control. A tap counts as shown: touch has no hover,
   * so a tap cannot tell a control that was slid under the finger from one that was not.
   */
  pressed: { ok: boolean } | null;
  readonly listeners: ReadonlyArray<readonly [string, EventListener]>;
}

/** The parts of an IntersectionObserver entry the guard reads. */
export interface VisibilityEntry {
  readonly target: Element;
  readonly isIntersecting: boolean;
  readonly isVisible?: boolean;
}

export interface VisibilityObserver {
  observe(el: Element): void;
  unobserve(el: Element): void;
  disconnect(): void;
}

export type VisibilityObserverFactory = (
  callback: (entries: readonly VisibilityEntry[]) => void,
  options: { trackVisibility: true; delay: number; threshold: number },
) => VisibilityObserver;

export interface StartGuardOptions {
  doc?: Document;
  /** Milliseconds, monotonic. Default: performance.now(). */
  now?: () => number;
  /** Default: IntersectionObserver v2 from the document's window, or nothing when it has none. */
  observe?: VisibilityObserverFactory | null;
}

/** IntersectionObserver v2 of this window, or null when the browser does not have it. */
function nativeObserver(doc: Document): VisibilityObserverFactory | null {
  const view = doc.defaultView as
    | (Window & { IntersectionObserver?: typeof IntersectionObserver; IntersectionObserverEntry?: { prototype: object } })
    | null;
  const Ctor = view?.IntersectionObserver;
  const Entry = view?.IntersectionObserverEntry;
  if (typeof Ctor !== "function" || Entry === undefined || !("isVisible" in Entry.prototype)) return null;
  return (callback, options) =>
    new Ctor((entries) => callback(entries as unknown as VisibilityEntry[]), options as IntersectionObserverInit);
}

/** A pointer that can hover: mouse and pen. Touch cannot (and an unknown type is not trusted to). */
function hovers(e: Event): boolean {
  const type = (e as PointerEvent).pointerType;
  return type === "mouse" || type === "pen";
}

/** Whether the pointer was outside `el` just before this move (its position minus the move). */
function cameFromOutside(el: Element, e: Event): boolean {
  const p = e as PointerEvent;
  const dx = p.movementX ?? 0;
  const dy = p.movementY ?? 0;
  if (dx === 0 && dy === 0) return false; // no movement of its own: not an arrival
  const x = p.clientX - dx;
  const y = p.clientY - dy;
  const r = el.getBoundingClientRect();
  return x < r.left || x >= r.right || y < r.top || y >= r.bottom;
}

export function createStartGuard(options: StartGuardOptions = {}): StartGuard {
  const doc = options.doc ?? document;
  const now = options.now ?? (() => performance.now());
  const factory = options.observe !== undefined ? options.observe : nativeObserver(doc);
  const seen = new Map<Element, Seen>();

  const observer =
    factory === null
      ? null
      : factory(
          (entries) => {
            const at = now();
            for (const entry of entries) {
              const state = seen.get(entry.target);
              if (state === undefined) continue;
              // isVisible is false whenever the element is covered or not fully opaque.
              const visible = entry.isIntersecting && entry.isVisible === true;
              if (visible && !state.visible) state.since = at;
              state.visible = visible;
            }
          },
          // threshold 1: the whole control has to be on screen, not a sliver of it.
          { trackVisibility: true, delay: OBSERVER_DELAY_MS, threshold: 1 },
        );

  function listenersFor(el: Element): Array<readonly [string, EventListener]> {
    const state = (): Seen | undefined => seen.get(el);
    const endPress = (): void => {
      // After everything this press runs (its pointerup and the click that follows it).
      setTimeout(() => {
        const s = state();
        if (s !== undefined) s.pressed = null;
      }, 0);
    };
    return [
      [
        "pointerenter",
        (e) => {
          const s = state();
          if (s !== undefined && hovers(e)) s.hoverSince = now();
        },
      ],
      [
        "pointerleave",
        () => {
          const s = state();
          if (s === undefined) return;
          s.hoverSince = null;
          s.arrived = false;
        },
      ],
      [
        "pointermove",
        (e) => {
          const s = state();
          if (s === undefined || !hovers(e)) return;
          if (s.hoverSince === null) s.hoverSince = now();
          if (!s.arrived && cameFromOutside(el, e)) s.arrived = true;
        },
      ],
      [
        "pointerdown",
        (e) => {
          const s = state();
          if (s === undefined) return;
          if (!hovers(e)) {
            s.pressed = { ok: true };
            return;
          }
          const rested = s.hoverSince !== null && now() - s.hoverSince >= POINTER_REST_MS;
          s.pressed = { ok: s.arrived || rested };
        },
      ],
      ["pointerup", endPress],
      ["pointercancel", endPress],
      [
        "keydown",
        () => {
          const s = state();
          if (s !== undefined) s.pressed = null; // a key press is not a pointer press
        },
      ],
    ];
  }

  function wait(el: Element): number | null {
    if (observer === null) return null;
    const state = seen.get(el);
    if (state === undefined || !state.visible) return null;
    const at = now();
    let pointerWait = 0;
    if (state.pressed !== null) {
      if (!state.pressed.ok) return null;
    } else if (state.hoverSince !== null && !state.arrived) {
      // Nobody pressed (the `hover` setting starts by itself) but a pointer is on the control
      // without having moved onto it: it may have been slid under the pointer, so the pointer
      // has to rest on it as long as a press would need.
      pointerWait = POINTER_REST_MS - (at - state.hoverSince);
    }
    return Math.max(0, VISIBLE_FOR_MS - (at - state.since), STILL_FOR_MS - (at - state.movedAt), pointerWait);
  }

  return {
    watch(el: Element): void {
      if (seen.has(el)) return;
      const listeners = listenersFor(el);
      seen.set(el, {
        visible: false,
        since: 0,
        movedAt: now(),
        hoverSince: null,
        arrived: false,
        pressed: null,
        listeners,
      });
      // Capture: recorded before any handler on the control runs for the same event.
      for (const [type, listener] of listeners) el.addEventListener(type, listener, true);
      observer?.observe(el);
    },
    unwatch(el: Element): void {
      const state = seen.get(el);
      if (state === undefined) return;
      seen.delete(el);
      for (const [type, listener] of state.listeners) el.removeEventListener(type, listener, true);
      observer?.unobserve(el);
    },
    moved(el: Element): void {
      const state = seen.get(el);
      if (state === undefined) return;
      state.movedAt = now();
      // The control moved, so a pointer over it now did not get there by moving onto it.
      state.arrived = false;
      if (state.hoverSince !== null) state.hoverSince = state.movedAt;
    },
    allows(el: Element): boolean {
      return wait(el) === 0;
    },
    wait,
    dispose(): void {
      observer?.disconnect();
      for (const [el, state] of seen) {
        for (const [type, listener] of state.listeners) el.removeEventListener(type, listener, true);
      }
      seen.clear();
    },
  };
}
