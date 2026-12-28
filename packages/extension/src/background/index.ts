// Background service worker (plan C7b C1 / C2). A router, not a session owner:
//
// - creates the offscreen document on demand (one, reasons USER_MEDIA), guarding concurrent
//   creation and a service-worker restart that finds one already open;
// - relays content -> offscreen (start / stop) and offscreen -> the owning tab *and frame*
//   (tabs.sendMessage with {frameId}: the content script runs in every frame);
// - tells the offscreen document to abort when the owning tab closes or cannot be reached;
// - opens the microphone permission page on install and when a content script asks;
// - relays the toolbar icon to the tab's top frame (C9), which is where the site's own origin
//   is known: vtype asks for neither host permissions nor `tabs`, so the background never
//   learns what site a tab is on and does not need to.
//
// Session state (which session is current, who owns it) lives in the offscreen document, which
// keeps running while Chrome stops and restarts this worker. Nothing here needs to survive a
// restart of its own.
//
// It does touch `chrome.storage`, for one thing only: the diagnostic log (off by default), which
// is written here because this is the single context every session event passes through.

import { appendDiag, describeSessionEvent } from "../shared/diagnostics";
import type { InputMode, ReplacementRule } from "vtype-core";
import {
  DEFAULT_INPUT_MODE,
  DEFAULT_REMOVE_JAPANESE_SPACES,
  readDiagnostics,
  readInputMode,
  readRemoveJapaneseSpaces,
  readReplacements,
  watchDiagnostics,
  watchInputMode,
  watchRemoveJapaneseSpaces,
  watchReplacements,
  type StorageView,
} from "../shared/settings";
import {
  OFFSCREEN_PATH,
  PERMISSION_PATH,
  TOGGLE_SITE_ACK,
  isContentToBackground,
  isOffscreenToBackground,
  type BackgroundToContent,
  type BackgroundToContentToggleSite,
  type BackgroundToOffscreen,
  type Owner,
  type SessionEvent,
  type TabOwner,
} from "../shared/messages";

interface MessageSender {
  tab?: { id?: number };
  frameId?: number;
}

interface ChromeEvent<L> {
  addListener(listener: L): void;
}

/** The part of the extension API the background uses (instead of @types/chrome). */
export interface BackgroundChrome {
  runtime: {
    getURL(path: string): string;
    sendMessage(message: unknown): Promise<unknown>;
    onMessage: ChromeEvent<(message: unknown, sender: MessageSender) => void>;
    onInstalled: ChromeEvent<(details: { reason: string }) => void>;
    getContexts?: (filter: { contextTypes: string[]; documentUrls?: string[] }) => Promise<unknown[]>;
    /** C9: the way to the excluded list where no content script can be reached. */
    openOptionsPage?: () => Promise<void>;
  };
  /** C9: the toolbar icon. Absent in older tests and in a browser without `action`. */
  action?: {
    onClicked: ChromeEvent<(tab: { id?: number }) => void>;
  };
  tabs: {
    sendMessage(tabId: number, message: unknown, options?: { frameId?: number }): Promise<unknown>;
    create(props: { url: string }): Promise<unknown>;
    onRemoved: ChromeEvent<(tabId: number) => void>;
  };
  offscreen: {
    createDocument(params: { url: string; reasons: string[]; justification: string }): Promise<void>;
    hasDocument?: () => Promise<boolean>;
    closeDocument?: () => Promise<void>;
  };
  /** Absent in a browser without it and in the older tests; the diagnostic log is then off. */
  storage?: StorageView;
}

export interface Background {
  /** How the last ensureOffscreen() found the document: for tests and diagnostics. */
  readonly lastOffscreenCheck: "getContexts" | "hasDocument" | "created" | "awaited" | null;
  ensureOffscreen(): Promise<void>;
}

export interface BackgroundOptions {
  /** Idle duration in ms before closing offscreen document after sessions end. 0 to disable. Default: 30000ms. */
  idleCloseMs?: number;
}

export function createBackground(chrome: BackgroundChrome, options: BackgroundOptions = {}): Background {
  const offscreenUrl = chrome.runtime.getURL(OFFSCREEN_PATH);
  const idleCloseMs = options.idleCloseMs ?? 30_000;
  let creating: Promise<void> | null = null;
  let lastOffscreenCheck: Background["lastOffscreenCheck"] = null;
  const activeSessions = new Map<string, Owner>();
  let preparing: { sessionId: string; owner: TabOwner } | null = null;
  let idleTimer: ReturnType<typeof setTimeout> | null = null;

  function cancelIdleClose(): void {
    if (idleTimer !== null) {
      clearTimeout(idleTimer);
      idleTimer = null;
    }
  }

  function scheduleIdleClose(): void {
    if (idleCloseMs <= 0 || typeof chrome.offscreen.closeDocument !== "function") return;
    cancelIdleClose();
    idleTimer = setTimeout(() => {
      idleTimer = null;
      if (activeSessions.size === 0 && typeof chrome.offscreen.closeDocument === "function") {
        void chrome.offscreen.closeDocument().catch(() => undefined);
      }
    }, idleCloseMs);
  }

  async function offscreenExists(): Promise<boolean> {
    // getContexts (Chrome 116+) is the documented way; hasDocument is the older API.
    if (typeof chrome.runtime.getContexts === "function") {
      const contexts = await chrome.runtime.getContexts({
        contextTypes: ["OFFSCREEN_DOCUMENT"],
        documentUrls: [offscreenUrl],
      });
      lastOffscreenCheck = "getContexts";
      return contexts.length > 0;
    }
    if (typeof chrome.offscreen.hasDocument === "function") {
      lastOffscreenCheck = "hasDocument";
      return chrome.offscreen.hasDocument();
    }
    return false;
  }

  async function ensureOffscreen(): Promise<void> {
    if (creating !== null) {
      await creating;
      lastOffscreenCheck = "awaited";
      return;
    }
    if (await offscreenExists()) return;
    if (creating !== null) {
      // Another call started creating while we were checking.
      await creating;
      lastOffscreenCheck = "awaited";
      return;
    }
    creating = chrome.offscreen
      .createDocument({
        url: offscreenUrl,
        reasons: ["USER_MEDIA"],
        justification: "Run the browser's speech recognition for voice input into web text fields.",
      })
      .then(() => {
        // A newly created document cannot report the end of a lost document's sessions.
        for (const [id, owner] of activeSessions) {
          if (id !== preparing?.sessionId) unavailable(id, owner);
        }
        if (preparing === null) scheduleIdleClose();
      })
      .catch(async (err: unknown) => {
        // A restarted worker can race a document that already exists; that is fine.
        if (!(await offscreenExists())) throw err;
      });
    try {
      await creating;
      lastOffscreenCheck = "created";
    } finally {
      creating = null;
    }
  }

  // The diagnostic log (off by default, shared/diagnostics.ts). The background is where every
  // session event passes, and it is one context, so it is the only place that has to serialise
  // the writes. The flag is read once and then followed, so switching it off stops the log on
  // the next event rather than at the next recording.
  const storage = chrome.storage ?? null;
  let diagnostics = false;
  void readDiagnostics(storage).then((on) => {
    diagnostics = on;
  });
  watchDiagnostics(storage, (on) => {
    diagnostics = on;
  });

  function diag(line: string): void {
    if (!diagnostics) return;
    void appendDiag(storage, line);
  }

  // Input mode, replacement table and Japanese spaces (native plan C2, Issue #5): the offscreen
  // document can only use chrome.runtime, so the background reads them and hands them over with
  // every start. They are followed like the diagnostic flag; a start waits for the first read, so
  // a worker that Chrome just restarted does not start in the wrong mode.
  // A change that arrives while the first read is still out is newer than what that read returns.
  let inputMode: InputMode = DEFAULT_INPUT_MODE;
  let rules: ReplacementRule[] = [];
  let japaneseSpaces = DEFAULT_REMOVE_JAPANESE_SPACES;
  let modeChanged = false;
  let rulesChanged = false;
  let spacesChanged = false;
  const inputSettingsRead = Promise.all([
    readInputMode(storage).then((mode) => {
      if (!modeChanged) inputMode = mode;
    }),
    readReplacements(storage).then((next) => {
      if (!rulesChanged) rules = next;
    }),
    readRemoveJapaneseSpaces(storage).then((on) => {
      if (!spacesChanged) japaneseSpaces = on;
    }),
  ]);
  watchInputMode(storage, (mode) => {
    modeChanged = true;
    inputMode = mode;
  });
  watchReplacements(storage, (next) => {
    rulesChanged = true;
    rules = next;
  });
  watchRemoveJapaneseSpaces(storage, (on) => {
    spacesChanged = true;
    japaneseSpaces = on;
  });

  function toOffscreen(message: BackgroundToOffscreen): Promise<unknown> {
    return chrome.runtime.sendMessage(message);
  }

  /**
   * Deliver a session event to the tab's frame that owns the session. The extension's sessions
   * all belong to a tab; a `native` owner is the desktop app's own speech page (src/speech/),
   * which runs the offscreen code in its own page and never reaches this worker.
   */
  function toContent(owner: Owner, sessionId: string, event: SessionEvent): Promise<unknown> {
    if (owner.kind !== "tab") return Promise.resolve();
    const message: BackgroundToContent = { target: "content", type: "session-event", sessionId, event };
    return chrome.tabs.sendMessage(owner.tabId, message, { frameId: owner.frameId });
  }

  function openPermissionPage(): void {
    void chrome.tabs.create({ url: chrome.runtime.getURL(PERMISSION_PATH) }).catch(() => undefined);
  }

  function finished(sessionId: string): void {
    activeSessions.delete(sessionId);
    if (activeSessions.size === 0) scheduleIdleClose();
  }

  function unavailable(sessionId: string, owner: Owner): void {
    finished(sessionId);
    void toContent(owner, sessionId, { kind: "ended", reason: "error", code: "offscreen-unavailable" }).catch(
      () => undefined,
    );
  }

  // A stop, a closed tab or a newer start can arrive before the document or settings are ready.
  function withdraw(reason: "user" | "aborted" | "superseded"): void {
    if (preparing === null) return;
    const { sessionId, owner } = preparing;
    preparing = null;
    finished(sessionId);
    if (reason !== "aborted") void toContent(owner, sessionId, { kind: "ended", reason }).catch(() => undefined);
  }

  async function start(sessionId: string, owner: TabOwner): Promise<void> {
    if (activeSessions.has(sessionId)) return;
    withdraw("superseded");
    cancelIdleClose();
    activeSessions.set(sessionId, owner);
    const request = { sessionId, owner };
    preparing = request;
    diag(`start requested tab=${owner.tabId} frame=${owner.frameId}`);
    try {
      await ensureOffscreen();
      await inputSettingsRead;
      if (preparing !== request) return;
      preparing = null;
      await toOffscreen({
        target: "offscreen",
        type: "start",
        sessionId,
        owner,
        mode: inputMode,
        rules,
        removeJapaneseSpaces: japaneseSpaces,
      });
    } catch {
      if (!activeSessions.has(sessionId)) return;
      if (preparing === request) preparing = null;
      unavailable(sessionId, owner);
    }
  }

  async function stop(sessionId: string, owner: Owner): Promise<void> {
    diag("stop requested");
    if (preparing?.sessionId === sessionId) return withdraw("user");
    try {
      await toOffscreen({ target: "offscreen", type: "stop", sessionId });
    } catch {
      // No offscreen document is listening: there is no recording to stop. Let the content
      // script finish with what it already has instead of waiting.
      finished(sessionId);
      await toContent(owner, sessionId, { kind: "ended", reason: "user" }).catch(() => undefined);
    }
  }

  chrome.runtime.onMessage.addListener((message, sender) => {
    if (isContentToBackground(message)) {
      if (message.type === "open-permission") {
        openPermissionPage();
        return;
      }
      const tabId = sender.tab?.id;
      if (tabId === undefined) return; // not from a tab's content script
      const owner: TabOwner = { kind: "tab", tabId, frameId: sender.frameId ?? 0 };
      if (message.type === "start") void start(message.sessionId, owner);
      else void stop(message.sessionId, owner);
      return;
    }
    if (isOffscreenToBackground(message)) {
      // The offscreen document is in no tab. A content script is, and must not speak for it: the
      // message names the tab and frame the text goes to.
      if (sender.tab !== undefined) return;
      const { sessionId, owner, event } = message;
      diag(describeSessionEvent(event));
      if (event.kind === "ended") finished(sessionId);
      else activeSessions.set(sessionId, owner); // the worker may have restarted during recognition
      toContent(owner, sessionId, event).catch(() => {
        // The tab navigated away or its frame is gone: nobody will ever stop this session.
        if (event.kind !== "ended") void toOffscreen({ target: "offscreen", type: "abort", sessionId }).catch(() => undefined);
      });
      return;
    }
  });

  /**
   * C9: the toolbar icon switches vtype off on the site in the tab, and on again. Sent to the
   * top frame only: an iframe would answer for its own, different origin.
   *
   * Nothing answers on a page with no content script (a chrome:// page, or a tab opened before
   * vtype was installed), and there the options page is the way to the list.
   *
   * The page answers with TOGGLE_SITE_ACK, and only that answer counts as delivered: a send
   * that no listener answers is reported as a failure by Chrome even where it arrived, so
   * without the answer the options page would open on every press.
   */
  function toggleSite(tabId: number): void {
    const message: BackgroundToContentToggleSite = { target: "content", type: "toggle-site" };
    void chrome.tabs
      .sendMessage(tabId, message, { frameId: 0 })
      .then((reply) => {
        if (reply !== TOGGLE_SITE_ACK) openOptionsPage();
      })
      .catch(() => openOptionsPage());
  }

  /** Where the excluded list can be reached when no page answered for itself. */
  function openOptionsPage(): void {
    void chrome.runtime.openOptionsPage?.().catch(() => undefined);
  }

  chrome.action?.onClicked.addListener((tab) => {
    const tabId = tab?.id;
    if (tabId === undefined) return;
    toggleSite(tabId);
  });

  chrome.tabs.onRemoved.addListener((tabId) => {
    if (preparing?.owner.tabId === tabId) withdraw("aborted");
    void toOffscreen({ target: "offscreen", type: "abort", tabId }).catch(() => undefined);
  });

  chrome.runtime.onInstalled.addListener((details) => {
    if (details.reason === "install") openPermissionPage();
  });

  return {
    get lastOffscreenCheck() {
      return lastOffscreenCheck;
    },
    ensureOffscreen,
  };
}

const extensionChrome = (globalThis as { chrome?: BackgroundChrome & { runtime: { id?: string } } }).chrome;
if (extensionChrome?.runtime?.id !== undefined) createBackground(extensionChrome);
