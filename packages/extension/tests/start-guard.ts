import type { StartGuard } from "../src/content/visibility";

/**
 * A start guard for tests, whose answer the test sets. happy-dom has no IntersectionObserver v2,
 * so the real guard would never let a recording start; tests that are not about the guard use
 * `allowAll()`.
 */
export interface TestGuard extends StartGuard {
  /** What `allows` answers from now on. */
  answer: boolean;
  /** What `wait` answers while `answer` is false (true always answers 0). */
  waitAnswer: number | null;
  /** Every element `allows` was asked about, in order. */
  readonly asked: Element[];
  readonly watched: ReadonlySet<Element>;
  readonly movedCount: Map<Element, number>;
}

export function testGuard(answer: boolean): TestGuard {
  const watched = new Set<Element>();
  const movedCount = new Map<Element, number>();
  const guard: TestGuard = {
    answer,
    waitAnswer: null,
    asked: [],
    watched,
    movedCount,
    watch: (el) => {
      watched.add(el);
    },
    unwatch: (el) => {
      watched.delete(el);
    },
    moved: (el) => {
      movedCount.set(el, (movedCount.get(el) ?? 0) + 1);
    },
    allows: (el) => {
      guard.asked.push(el);
      return guard.answer;
    },
    wait: () => (guard.answer ? 0 : guard.waitAnswer),
    dispose: () => {
      watched.clear();
    },
  };
  return guard;
}

export function allowAll(): TestGuard {
  return testGuard(true);
}
