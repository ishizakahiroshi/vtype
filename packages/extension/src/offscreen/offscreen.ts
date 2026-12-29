// Offscreen document: the only place that runs speech recognition (plan C7b C1).
//
// Uses vtype-core's browser engine (createSpeechRecognizer; no Whisper in v1). The recognition
// language is this document's navigator.language.
//
// Session rules
// - One session at a time. A start for a new session first ends the old one with
//   `superseded` (reported to the old owner), then aborts its recognition.
// - Recording lasts until the user presses the mic again. vtype-core runs Chrome's recognizer
//   with continuous = false (not configurable), so Chrome ends each recognition after one
//   utterance or ~8 s of silence. While the session is open, every such end starts the next
//   recognition cycle. After SILENT_CYCLE_LIMIT cycles in a row without any text the session
//   ends with `silence` (a forgotten recording must not keep the microphone forever).
// - Fatal errors (not-allowed, network, audio-capture, aborted, ...) end the session with
//   `error` and the code. `no-speech` is a silent cycle, not an error.
// - Stop the mic immediately. Chrome can still deliver a final from the stopped instance
//   (isCurrent: false), even for speech too short to produce an interim. When there was
//   sound, wait up to STOP_GRACE_MS for the result. A silent stop ends immediately.
// - An explicitly stopped session can finish while another records. Its last result is
//   routed by recognitionId to its original owner. Abort and supersession cancel capture.

//
// Input modes (native plan C2): each session carries a mode and a replacement table from the
// background. The mode picks the recognition language (recognitionLangFor), and every result is
// shaped before it is sent: interim results synchronously, final ones through the optional
// ReadingProvider (kanji -> katakana), which is asynchronous. Every event of a session is sent
// through one promise chain, so a final that waits for the dictionary is never overtaken by the
// `ended` that follows it.
//
// Japanese spaces (Issue #5): the session also says whether the spaces some recognition paths put
// between Japanese words are removed. The recognizer removes them (vtype-core's option, read from
// the open session), and the shaping is told so, so that a replacement written with the spaces
// still matches.

import {
  createSpeechRecognizer,
  isJapaneseLang,
  recognitionLangFor,
  transformTranscript,
  transformTranscriptSync,
  type InputMode,
  type ReadingProvider,
  type ReplacementRule,
  type SpeechRecognizer,
  type SpeechRecognizerError,
} from "vtype-core";
import {
  isBackgroundToOffscreen,
  type EndReason,
  type OffscreenToBackground,
  type Owner,
  type SessionEvent,
} from "../shared/messages";
import { createReadingProvider } from "./reading";

export const SILENT_CYCLE_LIMIT = 3;
export const STOP_GRACE_MS = 1500;
const BACKGROUND_SOUND_GRACE_MS = 250;

/** Recognizer errors that only mean "nothing was heard" and keep the session going. */
const SILENT_ERRORS: ReadonlySet<string> = new Set(["no-speech"]);

interface OffscreenChrome {
  runtime: {
    sendMessage(message: unknown): Promise<unknown>;
    onMessage: { addListener(listener: (message: unknown) => void): void };
  };
}

type ResultEvent = Extract<SessionEvent, { kind: "result" }>;

interface Session {
  readonly id: string;
  readonly owner: Owner;
  readonly mode: InputMode;
  readonly rules: readonly ReplacementRule[];
  /** Remove the spaces between Japanese words (for a Japanese language only). */
  readonly removeJapaneseSpaces: boolean;
  /** Every message of this session goes out through this chain, in order. */
  outbox: Promise<void>;
  /** Results from recognition instances before this one belong to an earlier session. */
  firstRecognitionId: number;
  currentRecognitionId: number;
  started: boolean;
  /** A recognition cycle was started and has not ended yet. */
  cycleActive: boolean;
  userStopping: boolean;
  silentCycles: number;
  heardTextThisCycle: boolean;
  lastError: SpeechRecognizerError | null;
  /** One deadline per stopped cycle. A fresh recording must not prolong it. */
  readonly pending: Map<number, { interim: boolean; speech?: boolean; timer?: ReturnType<typeof setTimeout> }>;
  /** Later cycles can finish before an earlier one. Emit their finals in spoken order. */
  readonly finals: ResultEvent[];
}

export interface Offscreen {
  readonly recognizer: SpeechRecognizer;
  /** The open session's id, or null. */
  readonly sessionId: string | null;
}

export interface OffscreenOptions {
  chrome: OffscreenChrome;
  /**
   * A ready recognizer (its language and Japanese spaces are then its own), or a factory given
   * the mode-aware language and the open session's Japanese spaces setting.
   */
  recognizer?: SpeechRecognizer;
  createRecognizer?: (lang: () => string, removeJapaneseSpaces: () => boolean) => SpeechRecognizer;
  /** Normal mode's language. Default: this document's navigator.language. */
  baseLang?: () => string;
  /** Kanji -> katakana reading for kana mode. Without it kana mode converts kana only. */
  reading?: ReadingProvider;
}

export function createOffscreen(options: OffscreenOptions): Offscreen {
  const chrome = options.chrome;
  const baseLang = options.baseLang ?? (() => globalThis.navigator?.language || "en-US");
  let session: Session | null = null;
  const stopped = new Map<string, Session>();
  // A repeated stop must not answer ahead of a final still waiting for the dictionary.
  const ending = new Set<string>();
  const langOf = (s: Session | null): string => recognitionLangFor(s?.mode ?? "normal", baseLang());
  const lang = (): string => langOf(session);
  // Transform using the original session's settings in postResult. A later recording
  // may have different spacing preferences by the time a final arrives.
  const japaneseSpaces = (): boolean => false;
  const recognizer =
    options.recognizer ??
    (
      options.createRecognizer ??
      ((l, spaces) => createSpeechRecognizer({ lang: l, removeJapaneseSpaces: spaces }))
    )(lang, japaneseSpaces);
  const reading = options.reading;

  function send(s: Session, event: SessionEvent): void {
    const message: OffscreenToBackground = {
      target: "background",
      type: "session-event",
      sessionId: s.id,
      owner: s.owner,
      event,
    };
    void chrome.runtime.sendMessage(message).catch(() => undefined);
  }

  function post(s: Session, event: SessionEvent): void {
    s.outbox = s.outbox.then(() => send(s, event));
  }

  /** A result, shaped for the session's mode. The final one may wait for the dictionary. */
  function postResult(s: Session, event: ResultEvent): void {
    const options = {
      mode: s.mode,
      rules: s.rules,
      removeJapaneseSpaces: s.removeJapaneseSpaces && isJapaneseLang(langOf(s)),
    };
    if (!event.isFinal || reading === undefined || s.mode !== "kana") {
      post(s, { ...event, transcript: transformTranscriptSync(event.transcript, options) });
      return;
    }
    s.outbox = s.outbox.then(async () => {
      let transcript: string;
      try {
        transcript = await transformTranscript(event.transcript, { ...options, reading });
      } catch {
        // The dictionary failed to load: kana-only conversion is still better than nothing.
        transcript = transformTranscriptSync(event.transcript, options);
      }
      send(s, { ...event, transcript });
    });
  }

  function flushFinals(s: Session): void {
    const firstPending = Math.min(...s.pending.keys());
    s.finals.sort((a, b) => a.recognitionId - b.recognitionId);
    while (s.finals.length && s.finals[0].recognitionId < firstPending) postResult(s, s.finals.shift()!);
  }

  function end(s: Session, reason: EndReason, code?: string): void {
    for (const pending of s.pending.values()) clearTimeout(pending.timer);
    s.pending.clear();
    if (reason === "user" || reason === "silence") flushFinals(s);
    stopped.delete(s.id);
    if (session === s) session = null;
    ending.add(s.id);
    post(s, code === undefined ? { kind: "ended", reason } : { kind: "ended", reason, code });
    void s.outbox.then(() => ending.delete(s.id));
    // stop() already retired the old instance. Aborting again would target the next one.
    if (!s.userStopping && (reason === "superseded" || reason === "aborted")) recognizer.abort();
  }

  function awaitFinal(s: Session, id: number): void {
    const pending = s.pending.get(id);
    if (!pending) return;
    // A stop takes precedence over the shorter wait for a possible noise at
    // an automatic restart. A duplicate stop never reaches this function.
    clearTimeout(pending.timer);
    pending.timer = setTimeout(() => {
      s.pending.delete(id);
      flushFinals(s);
      if (s.userStopping && s.pending.size === 0) end(s, "user");
    }, s.userStopping || pending.interim || pending.speech ? STOP_GRACE_MS : BACKGROUND_SOUND_GRACE_MS);
  }

  function startCycle(s: Session): void {
    if (session !== s || s.userStopping) return;
    s.currentRecognitionId = recognizer.getRecognitionId();
    s.heardTextThisCycle = false;
    s.lastError = null;
    const outcome = recognizer.start();
    if (!outcome.started) {
      end(s, "error", outcome.error ?? "start-failed");
      return;
    }
    s.cycleActive = true;
  }

  recognizer.on("start", ({ recognitionId }) => {
    const s = session;
    if (s === null || recognitionId < s.firstRecognitionId) return;
    if (!s.started) {
      s.started = true;
      post(s, { kind: "started", recognitionId });
    }
  });

  recognizer.on("activity", ({ recognitionId, kind }) => {
    const s = session;
    if (s === null || s.userStopping || recognitionId < s.firstRecognitionId) return;
    if (recognitionId === s.currentRecognitionId && recognizer.isRecording()) {
      if ((kind === "soundstart" || kind === "speechstart") && !s.pending.has(recognitionId)) {
        s.pending.set(recognitionId, { interim: false });
      }
      if (kind === "speechstart") s.pending.get(recognitionId)!.speech = true;
      if (kind === "nomatch" && !s.pending.get(recognitionId)?.interim) s.pending.delete(recognitionId);
    }
    post(s, { kind: "activity", recognitionId, activity: kind });
  });

  recognizer.on("result", (r) => {
    const id = r.recognitionId;
    const s = session && id >= session.firstRecognitionId
      ? session
      : [...stopped.values()].find((old) => old.pending.has(id));
    if (!s || (!r.isFinal && !r.isCurrent) || (s.userStopping && (!r.isFinal || !s.pending.has(id)))) return;
    // An uninterrupted session can still receive an additional final from an
    // earlier cycle with no interim. Keep its original id for the desktop receiver.
    if (!r.isFinal && id < s.currentRecognitionId) return;
    const event: ResultEvent = {
      kind: "result",
      recognitionId: id,
      isCurrent: r.isCurrent,
      transcript: r.transcript,
      isFinal: r.isFinal,
    };
    if (r.isFinal) {
      if (r.transcript.trim() !== "") {
        if (id === s.currentRecognitionId) s.heardTextThisCycle = true;
        s.silentCycles = 0;
      }
      clearTimeout(s.pending.get(id)?.timer);
      s.pending.delete(id);
      s.finals.push(event);
      flushFinals(s);
    } else {
      if (r.transcript !== "") s.pending.set(id, { interim: true });
      postResult(s, event);
    }
    if (s.userStopping && s.pending.size === 0) end(s, "user");
  });

  recognizer.on("error", (e) => {
    const s = session;
    if (s !== null) s.lastError = e;
  });

  /** One recognition cycle is over: end the session or start the next cycle. */
  function cycleEnded(s: Session, endedId: number): void {
    s.cycleActive = false;
    const err = s.lastError;
    s.lastError = null;
    // An error counts only if it came from the instance that just ended. A late error of an
    // older instance that happened to end this recording is treated as a normal end.
    if (err !== null && err.recognitionId === endedId && !SILENT_ERRORS.has(err.code)) {
      end(s, "error", err.code);
      return;
    }
    if (err?.recognitionId === endedId && !s.pending.get(endedId)?.interim) s.pending.delete(endedId);
    awaitFinal(s, endedId);
    if (!s.heardTextThisCycle) s.silentCycles += 1;
    if (s.silentCycles >= SILENT_CYCLE_LIMIT) {
      end(s, "silence");
      return;
    }
    // vtype-core replaces the instance right after emitting `stop`; start the next cycle on
    // the new instance.
    setTimeout(() => startCycle(s), 0);
  }

  recognizer.on("stop", ({ recognitionId }) => {
    const s = session;
    if (s === null || s.userStopping || !s.cycleActive) return;
    cycleEnded(s, recognitionId);
  });

  // vtype-core emits `stop` only for a recording that had started. An error or end that
  // arrives before the native `start` (for example `not-allowed` about 1 ms after start() in
  // an offscreen document without a microphone grant) emits `error` and then only `state`.
  recognizer.on("state", (state) => {
    const s = session;
    if (s === null || s.userStopping || !s.cycleActive) return;
    if (state.starting || state.recording) return;
    cycleEnded(s, s.currentRecognitionId);
  });

  function onStart(
    sessionId: string,
    owner: Owner,
    mode: InputMode,
    rules: readonly ReplacementRule[],
    removeJapaneseSpaces: boolean,
  ): void {
    const old = session;
    if (stopped.has(sessionId) || ending.has(sessionId)) return;
    if (old !== null) {
      if (old.id === sessionId) return; // duplicate start
      if (old.userStopping) stopped.set(old.id, old);
      else end(old, "superseded");
    }
    const s: Session = {
      id: sessionId,
      owner,
      mode,
      rules,
      removeJapaneseSpaces,
      outbox: Promise.resolve(),
      firstRecognitionId: recognizer.getRecognitionId(),
      currentRecognitionId: recognizer.getRecognitionId(),
      started: false,
      cycleActive: false,
      userStopping: false,
      silentCycles: 0,
      heardTextThisCycle: false,
      lastError: null,
      pending: new Map(),
      finals: [],
    };
    session = s;
    // stop() or abort() retired the previous instance synchronously. Start on the next turn.
    setTimeout(() => {
      s.firstRecognitionId = recognizer.getRecognitionId();
      startCycle(s);
    }, 0);
  }

  function onStop(sessionId: string, owner: Owner | null): void {
    if (ending.has(sessionId) || stopped.has(sessionId)) return;
    const s = session;
    if (s === null || s.id !== sessionId) {
      // Unknown session (already ended, or this document was recreated): let the requester
      // finish with what it has.
      if (owner !== null) {
        void chrome.runtime
          .sendMessage({
            target: "background",
            type: "session-event",
            sessionId,
            owner,
            event: { kind: "ended", reason: "user" },
          } satisfies OffscreenToBackground)
          .catch(() => undefined);
      }
      return;
    }
    if (s.userStopping) return;
    s.userStopping = true;
    recognizer.stop();
    if (session !== s) return; // A synchronous final already ended this session.
    if (s.pending.size === 0) end(s, "user");
    else for (const id of s.pending.keys()) awaitFinal(s, id);
  }

  function onAbort(sessionId: string | undefined, tabId: number | undefined): void {
    for (const s of [session, ...stopped.values()]) {
      if (!s) continue;
      if (sessionId !== undefined ? s.id === sessionId : s.owner.kind === "tab" && s.owner.tabId === tabId) {
        end(s, "aborted");
      }
    }
  }

  // Owners of sessions this document no longer knows, so a late stop can still be answered.
  const owners = new Map<string, Owner>();

  chrome.runtime.onMessage.addListener((message) => {
    if (!isBackgroundToOffscreen(message)) return;
    if (message.type === "start") {
      owners.set(message.sessionId, message.owner);
      if (owners.size > 32) owners.delete(owners.keys().next().value as string);
      onStart(message.sessionId, message.owner, message.mode, message.rules, message.removeJapaneseSpaces ?? true);
    } else if (message.type === "stop") {
      onStop(message.sessionId, owners.get(message.sessionId) ?? null);
    } else {
      onAbort(message.sessionId, message.tabId);
    }
  });

  return {
    recognizer,
    get sessionId() {
      return session?.id ?? null;
    },
  };
}

const extensionChrome = (globalThis as { chrome?: OffscreenChrome & { runtime: { id?: string } } }).chrome;
if (extensionChrome?.runtime?.id !== undefined) {
  createOffscreen({ chrome: extensionChrome, reading: createReadingProvider() });
}
