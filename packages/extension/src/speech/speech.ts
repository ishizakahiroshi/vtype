// The desktop app's speech page (standalone plan C2).
//
// The desktop app (packages/native) serves this page on 127.0.0.1 and opens it in a Chrome of
// its own, so it can recognise speech without the extension. Recognition is the offscreen
// document's createOffscreen, unchanged: this file only hands it a `chrome.runtime` look-alike
// whose messages travel over a WebSocket to the desktop app, and speaks the same JSON as the
// extension's Native Messaging bridge (shared/native-messages.ts), so the Rust side keeps its
// vocabulary.
//
//   page URL   http://127.0.0.1:<port>/t/<token>/speech[?consent=1][&setup=1|&stay=1|&taskbar=0]
//   WebSocket  ws://127.0.0.1:<port>/t/<token>/ws      (the page's own directory + "ws")
//   dictionary /t/<token>/dict/                        (relative, so reading.ts works as is)
//
// First run: nothing is recognised before the user agrees that their voice goes to Google
// through Chrome's speech recognition (Microsoft Store policy 10.5.2). The desktop app keeps the
// answer in its config.json and vouches for it in the page bootstrap. The same step asks whether
// vtype starts when the user signs in (ticked unless unticked); the answer goes with `consent` and
// the desktop app switches it. The microphone is then allowed by the desktop app itself, in its
// own Chrome profile: Chrome's per-site prompt means nothing to someone using a desktop app, and
// its "allow this time" would not survive the window being started again.
//
// The window: the first-run window (`setup=1`) only asks for consent and then closes itself; a page
// cannot move its own window off screen (Chrome pulls `window.moveTo` back onto it), so the
// desktop app starts it again off screen. An off-screen page that finds consent or the microphone
// missing closes itself and comes back on screen. If the microphone grant did not hold, the page
// comes back as a window that stays (`stay=1`): it asks for the microphone and never closes itself.
//
// The off-screen window still has a taskbar button (with vtype's icon). Nothing on the page can be
// seen, so a click on that button asks the desktop app to open its settings instead. Only a focus
// that follows a blur counts: Chrome may hand the window the focus when it starts it. On Windows
// the desktop app takes the button away (`taskbar=0`); the window can still get the focus there,
// when the window in front closes, and that is not the user asking for anything.
//
// A lost WebSocket is retried from 1 s, doubling up to 30 s. A recording that loses the desktop
// app is stopped: nobody is left to type what it hears.

import {
  normalizeReplacementRules,
  type InputMode,
  type ReadingProvider,
  type ReplacementRule,
  type SpeechRecognizer,
} from "vtype-core";
import { createOffscreen, type Offscreen, type OffscreenOptions } from "../offscreen/offscreen";
import { createReadingProvider } from "../offscreen/reading";
import { pageLang, translator } from "../shared/i18n";
import { checkMicrophone, type GetUserMedia } from "../shared/microphone";
import {
  NATIVE_OWNER,
  isOffscreenToBackground,
  type BackgroundToOffscreen,
} from "../shared/messages";
import {
  isNativeToExtension,
  toNativeEvent,
  type ExtensionToNative,
} from "../shared/native-messages";
import { describeBrowser } from "../shared/report";
import { DEFAULT_INPUT_MODE } from "../shared/settings";

export const RETRY_FIRST_MS = 1000;
export const RETRY_MAX_MS = 30_000;
const FIRST_HELLO_GRACE_MS = 10_000;
/** What the page calls itself in its `hello` (the desktop app has no extension version to show). */
export const PAGE_VERSION = "desktop-page";
/** How long the first-run window stays up after the setup is done, so the user sees it worked. */
export const SETUP_CLOSE_MS = 1500;
const CONSENT_ACK_MS = 10_000;

/** The part of a WebSocket the page uses. */
export interface SocketLike {
  readonly readyState: number;
  send(data: string): void;
  close(): void;
  onopen: ((ev: unknown) => void) | null;
  onmessage: ((ev: { data: unknown }) => void) | null;
  onclose: ((ev: unknown) => void) | null;
  onerror: ((ev: unknown) => void) | null;
}

const OPEN = 1;

export type PageStep = "consent" | "microphone" | "ready";

export interface SpeechPageOptions {
  /** Opens the WebSocket. Default: `new WebSocket(url)`. */
  connect?: (url: string) => SocketLike;
  /** The page's own URL. Default: `location.href`. */
  href?: string;
  doc?: Document | null;
  language?: string;
  getUserMedia?: GetUserMedia;
  queryMicrophone?: () => Promise<string>;
  /** Passed through to createOffscreen (tests give a fake recognizer). */
  recognizer?: SpeechRecognizer;
  createRecognizer?: OffscreenOptions["createRecognizer"];
  baseLang?: () => string;
  reading?: ReadingProvider;
  /** Closes this window. Default: `window.close()` (it works for the `--app` window). */
  closeWindow?: () => void;
  /** Where the window's `focus` / `blur` arrive. Default: `window`. */
  win?: Pick<EventTarget, "addEventListener"> | null;
  /** In-memory credential embedded by the desktop app's server. Default: its bootstrap global. */
  sessionKey?: string;
  /** Consent as the desktop app's server vouched for it. Default: its bootstrap global. */
  consented?: boolean;
}

export interface SpeechPage {
  readonly offscreen: Offscreen;
  readonly step: PageStep;
  /** The user agreed (the "agree and start" button). */
  consent(): Promise<void>;
  /** Ask for the microphone (the button on the microphone step). */
  requestMicrophone(): Promise<void>;
}

/** `ws://host/.../ws` for a page at `http://host/.../speech`, with its in-memory session key. */
export function socketUrl(href: string, sessionKey?: string): string {
  const url = new URL(href);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  url.pathname = url.pathname.replace(/[^/]*$/, "ws");
  url.search = "";
  if (sessionKey !== undefined && sessionKey !== "") url.searchParams.set("session", sessionKey);
  url.hash = "";
  return url.toString();
}

interface PageBootstrap {
  sessionKey?: unknown;
  consented?: unknown;
}

function bootstrap(): PageBootstrap {
  return ((globalThis as { __VTYPE_BOOTSTRAP__?: PageBootstrap }).__VTYPE_BOOTSTRAP__ ?? {}) as PageBootstrap;
}

export function createSpeechPage(options: SpeechPageOptions = {}): SpeechPage {
  const nav = globalThis.navigator as (Navigator & Parameters<typeof describeBrowser>[0]) | undefined;
  const href = options.href ?? globalThis.location?.href ?? "http://127.0.0.1/speech";
  const connect = options.connect ?? ((url: string) => new WebSocket(url) as unknown as SocketLike);
  const doc = options.doc === undefined ? (globalThis.document ?? null) : options.doc;
  const t = translator(options.language ?? nav?.language);
  const getUserMedia: GetUserMedia | undefined =
    options.getUserMedia ?? (nav?.mediaDevices ? (c) => nav.mediaDevices.getUserMedia(c) : undefined);
  const queryMicrophone =
    options.queryMicrophone ??
    (async () => (await nav!.permissions.query({ name: "microphone" as PermissionName })).state);

  const boot = bootstrap();
  const sessionKey = options.sessionKey ?? (typeof boot.sessionKey === "string" ? boot.sessionKey : undefined);
  const params = new URL(href).searchParams;
  let consented = options.consented ?? boot.consented === true;
  const consentButton = doc?.querySelector<HTMLButtonElement>("#consent-button");
  const autostartBox = doc?.querySelector<HTMLInputElement>("#consent-autostart");
  // Only the current socket can answer. Retries on it all carry the same choice.
  let pendingConsent: { autostart: boolean; inFlight: number } | null = null;
  let consentTimer: ReturnType<typeof setTimeout> | undefined;
  let retryConsent = false;
  const setup = params.get("setup") === "1";
  const stay = params.get("stay") === "1";
  /** The desktop app took the window's taskbar button away (Windows): there is nothing to click. */
  const noTaskbarButton = params.get("taskbar") === "0";
  const closeWindow = options.closeWindow ?? (() => globalThis.close?.());
  /** The microphone's state was read once; until then the page state is not reported. */
  let micKnown = false;
  let requestingMic = false;
  const micButton = doc?.querySelector<HTMLButtonElement>("#microphone-button");
  let closing = false;
  let micGranted = false;
  let mode: InputMode = DEFAULT_INPUT_MODE;
  /** The desktop app's replacement table, from its latest `native-config`. */
  let rules: ReplacementRule[] = [];
  /** Remove the spaces between Japanese words: the desktop app's setting, on when it does not say (Issue #5). */
  let removeJapaneseSpaces = true;
  let sessionId: string | null = null;
  let socket: SocketLike | null = null;
  let connected = false;
  let retryDelay = RETRY_FIRST_MS;
  let sessionCount = 0;

  // ---- the chrome.runtime that createOffscreen talks to -------------------------------------

  const offscreenListeners: Array<(message: unknown) => void> = [];

  function toOffscreen(message: BackgroundToOffscreen): void {
    for (const l of [...offscreenListeners]) l(message);
  }

  const offscreen = createOffscreen({
    chrome: {
      runtime: {
        sendMessage: async (message) => {
          fromOffscreen(message);
          return undefined;
        },
        onMessage: { addListener: (l) => void offscreenListeners.push(l) },
      },
    },
    ...(options.recognizer === undefined ? {} : { recognizer: options.recognizer }),
    ...(options.createRecognizer === undefined ? {} : { createRecognizer: options.createRecognizer }),
    ...(options.baseLang === undefined ? {} : { baseLang: options.baseLang }),
    ...(options.reading === undefined ? {} : { reading: options.reading }),
  });

  function fromOffscreen(message: unknown): void {
    if (!isOffscreenToBackground(message) || message.sessionId !== sessionId) return;
    const event = toNativeEvent(message.event);
    if (event === null) return;
    if (event.kind === "ended") sessionId = null;
    post({
      type: "session",
      event,
      ...(message.event.kind === "activity" || message.event.kind === "result"
        ? { recognitionId: message.event.recognitionId }
        : {}),
      ...(message.event.kind === "result" ? { isCurrent: message.event.isCurrent } : {}),
    });
    if (event.kind === "started" || event.kind === "ended") postState();
  }

  // ---- the desktop app ----------------------------------------------------------------------

  function post(message: ExtensionToNative): boolean {
    if (socket === null || socket.readyState !== OPEN) return false;
    try {
      socket.send(JSON.stringify(message));
      return true;
    } catch {
      return false;
    }
  }

  function postState(): void {
    post({ type: "state", mode, recording: sessionId !== null });
  }

  function postPageState(): void {
    if (connected && micKnown) post({ type: "page-state", consented, micGranted });
  }

  /**
   * The window is in the wrong place for what is needed now: the first-run window is done, or an
   * off-screen page needs the user. It closes; the desktop app starts it again in the right place.
   */
  function placeWindow(): void {
    if (closing || stay || !connected) return;
    if (setup && consented) {
      closing = true;
      setTimeout(closeWindow, SETUP_CLOSE_MS);
    } else if (!setup && micKnown && step() !== "ready") {
      closing = true;
      setTimeout(closeWindow, 200);
    }
  }

  function startSession(requested: InputMode | undefined): void {
    if (sessionId !== null) return;
    if (!consented) {
      // Nothing is recognised before the user agreed; the desktop app shows why.
      post({ type: "session", event: { kind: "ended", reason: "error", code: "consent-required" } });
      return;
    }
    if (setup || (stay && !micGranted)) return;
    sessionCount += 1;
    sessionId = globalThis.crypto?.randomUUID?.() ?? `desktop-${Date.now()}-${sessionCount}`;
    toOffscreen({
      target: "offscreen",
      type: "start",
      sessionId,
      owner: NATIVE_OWNER,
      mode: requested ?? mode,
      rules,
      removeJapaneseSpaces,
    });
  }

  function stopSession(): void {
    if (sessionId === null) return;
    toOffscreen({ target: "offscreen", type: "stop", sessionId });
  }

  function onDesktopMessage(data: unknown): void {
    let message: unknown;
    try {
      message = typeof data === "string" ? JSON.parse(data) : null;
    } catch {
      return;
    }
    if (!isNativeToExtension(message) || (!connected && message.type !== "hello")) return;
    switch (message.type) {
      case "consent-saved":
        if (!pendingConsent?.inFlight) return;
        pendingConsent.inFlight -= 1;
        if (!message.ok && pendingConsent.inFlight > 0) return;
        clearTimeout(consentTimer);
        pendingConsent = null;
        consented = message.ok;
        retryConsent = !message.ok;
        render();
        postPageState();
        placeWindow();
        break;
      case "hello":
        if (connected) return;
        retryDelay = RETRY_FIRST_MS;
        connected = true;
        updateConnectionNotice();
        sendConsent();
        render();
        postState();
        postPageState();
        placeWindow();
        break;
      case "start":
        startSession(message.mode);
        break;
      case "stop":
        stopSession();
        break;
      case "set-mode":
        mode = message.mode;
        postState();
        break;
      case "get-state":
        postState();
        break;
      case "native-config":
        rules = normalizeReplacementRules(message.config.replacements ?? []);
        removeJapaneseSpaces = message.config.removeJapaneseSpaces ?? true;
        break;
      case "open-options":
        break; // the settings page is the desktop app's own
    }
  }

  function open(): void {
    let next: SocketLike;
    try {
      next = connect(socketUrl(href, sessionKey));
    } catch {
      updateConnectionNotice();
      retry();
      return;
    }
    socket = next;
    next.onopen = () => {
      if (socket !== next) return;
      const browser = describeBrowser(nav);
      post({ type: "hello", extensionVersion: PAGE_VERSION, ...(browser === "" ? {} : { browser }) });
    };
    next.onmessage = (ev) => {
      if (socket === next && next.readyState === OPEN) onDesktopMessage(ev.data);
    };
    next.onclose = (event) => {
      if (socket !== next) return;
      socket = null;
      connected = false;
      updateConnectionNotice();
      clearTimeout(consentTimer);
      if (pendingConsent) pendingConsent.inFlight = 0;
      render();
      // A new socket must not inherit a pending final or wait for the old outbox.
      if (sessionId !== null) {
        const id = sessionId;
        sessionId = null;
        toOffscreen({ target: "offscreen", type: "abort", sessionId: id });
      }
      // The user retried while this window was still loading. The daemon has given
      // the newer window the recording request; reconnecting here would compete with it.
      if (typeof event === "object" && event !== null && "code" in event && event.code === 4001) {
        if (!closing) closeWindow();
        closing = true;
        return;
      }
      if (!closing) retry();
    };
    next.onerror = () => undefined; // onclose follows
  }

  function retry(): void {
    setTimeout(open, retryDelay);
    retryDelay = Math.min(retryDelay * 2, RETRY_MAX_MS);
  }

  // ---- first run: consent and microphone ----------------------------------------------------

  function step(): PageStep {
    if (!consented) return "consent";
    // The first-run window only asks for consent; the desktop app allows the microphone.
    if (setup) return "ready";
    return micGranted ? "ready" : "microphone";
  }

  function setText(id: string, text: string, className?: string): void {
    const el = doc?.getElementById(id);
    if (el === null || el === undefined) return;
    el.textContent = text;
    if (className !== undefined) el.className = className;
  }

  function show(id: string, visible: boolean): void {
    const el = doc?.getElementById(id);
    if (el !== null && el !== undefined) el.hidden = !visible;
  }

  function render(): void {
    const s = step();
    show("consent-step", s === "consent");
    const saving = pendingConsent !== null && !retryConsent;
    if (consentButton) consentButton.disabled = saving;
    if (autostartBox) autostartBox.disabled = pendingConsent !== null;
    const status = retryConsent ? t("speech_consent_retry") : saving ? t("speech_consent_saving") : "";
    setText("consent-status", status, retryConsent ? "err" : "");
    show("microphone-step", s === "microphone");
    show("ready-step", s === "ready");
  }

  function updateConnectionNotice(): void {
    clearTimeout(firstHelloTimer);
    setText("connection", connected ? "" : t("speech_disconnected"));
  }

  async function refreshMicrophone(): Promise<void> {
    let granted = false;
    try {
      granted = (await queryMicrophone()) === "granted";
    } catch {
      // The Permissions API is unavailable. The button can still request the microphone.
    }
    // A button press takes precedence over an earlier query.
    if (!requestingMic && !micKnown) reportMicrophone(granted);
  }

  function reportMicrophone(granted: boolean): void {
    micKnown = true;
    micGranted = granted;
    render();
    postPageState();
    placeWindow();
  }

  async function requestMicrophone(): Promise<void> {
    if (closing || requestingMic || step() !== "microphone") return;
    requestingMic = true;
    if (micButton) micButton.disabled = true;
    setText("microphone-status", t("permissionRequesting"), "");
    const result = await checkMicrophone(getUserMedia);
    requestingMic = false;
    if (micButton) micButton.disabled = false;
    const deviceError = result !== "granted" && result !== "denied";
    show("microphone-lead", !deviceError);
    setText("microphone-button", deviceError ? t("permissionRetry") : t("speech_mic_button"));
    const message = {
      granted: "",
      denied: t("speech_mic_denied"),
      missing: t("permissionNoDevice"),
      busy: t("permissionBusy"),
      unavailable: t("panelAudioCapture"),
    }[result];
    setText("microphone-status", message, result === "granted" ? "" : "err");
    reportMicrophone(result === "granted");
  }

  function sendConsent(): void {
    if (!connected || !pendingConsent) return;
    retryConsent = !post({ type: "consent", autostart: pendingConsent.autostart });
    if (retryConsent) return;
    pendingConsent.inFlight += 1;
    consentTimer = setTimeout(() => {
      // A late reply can still arrive. Let the user retry without unlocking the checkbox.
      retryConsent = true;
      render();
    }, CONSENT_ACK_MS);
  }

  async function consent(): Promise<void> {
    if (closing || (!setup && !stay) || consented || (pendingConsent && !retryConsent)) return;
    pendingConsent ??= { autostart: autostartBox?.checked ?? true, inFlight: 0 };
    retryConsent = false;
    sendConsent();
    render();
  }

  if (doc !== null) doc.documentElement.lang = pageLang(options.language ?? nav?.language);
  setText("title", t("speech_title"));
  setText("consent-lead", t("speech_consent_lead"));
  setText("consent-autostart-label", t("settings_autostart"));
  setText("consent-button", t("speech_consent_button"));
  setText("microphone-lead", t("speech_mic_lead"));
  setText("microphone-button", t("speech_mic_button"));
  setText("ready-lead", stay ? t("speech_ready_stay") : t("speech_ready"));
  consentButton?.addEventListener("click", () => void consent());
  micButton?.addEventListener("click", () => void requestMicrophone());
  if (!setup && !stay && !noTaskbarButton) {
    const win = options.win === undefined ? (globalThis.window ?? null) : options.win;
    let blurred = false;
    win?.addEventListener("blur", () => {
      blurred = true;
    });
    win?.addEventListener("focus", () => {
      if (blurred && connected) post({ type: "open-settings" });
    });
  }
  // Give the desktop app time to answer. Opening the socket alone is not a hello.
  const firstHelloTimer = setTimeout(updateConnectionNotice, FIRST_HELLO_GRACE_MS);
  render();
  void refreshMicrophone();
  open();

  return {
    offscreen,
    get step() {
      return step();
    },
    consent,
    requestMicrophone,
  };
}

if (typeof document !== "undefined" && document.getElementById("consent-step") !== null) {
  createSpeechPage({ reading: createReadingProvider() });
}
