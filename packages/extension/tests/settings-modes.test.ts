// Input modes end to end: storage -> background -> offscreen -> the owning tab. The recognizer is
// the real vtype-core one over a fake SpeechRecognition (fake-chrome.ts).

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  INPUT_MODE_KEY,
  JAPANESE_SPACES_KEY,
  REPLACEMENTS_KEY,
  readInputMode,
  readRemoveJapaneseSpaces,
  readReplacements,
  writeInputMode,
  writeRemoveJapaneseSpaces,
  writeReplacements,
} from "../src/shared/settings";
import { FakeChromeHub, FakeSpeechRecognition, flush } from "./fake-chrome";
import { stubStorage, type Stub } from "./stub-storage";

let hub: FakeChromeHub;
let store: Stub;
const received: Array<Record<string, unknown>> = [];

function setup(initial: { sync?: Record<string, unknown>; local?: Record<string, unknown> } = {}): void {
  store = stubStorage(initial);
  hub = new FakeChromeHub();
  hub.startBackground(store.view);
  hub.contentRuntime(1, 0).onMessage.addListener((m) => {
    received.push((m as { event: Record<string, unknown> }).event);
  });
}

async function start(sessionId = "s1"): Promise<FakeSpeechRecognition> {
  await hub.contentRuntime(1, 0).sendMessage({ target: "background", type: "start", sessionId });
  await flush(vi);
  const sr = FakeSpeechRecognition.started();
  sr.fireStart();
  await flush(vi);
  return sr;
}

const results = (): Array<{ transcript: unknown; isFinal: unknown }> =>
  received.filter((e) => e.kind === "result").map((e) => ({ transcript: e.transcript, isFinal: e.isFinal }));

beforeEach(() => {
  vi.useFakeTimers();
  FakeSpeechRecognition.reset();
  received.length = 0;
});

afterEach(() => {
  vi.useRealTimers();
});

describe("the stored settings", () => {
  it("default to normal mode and no table, and ignore what they cannot read", async () => {
    expect(await readInputMode(stubStorage().view)).toBe("normal");
    expect(await readInputMode(stubStorage({ sync: { [INPUT_MODE_KEY]: "klingon" } }).view)).toBe("normal");
    expect(await readInputMode(stubStorage({}, true).view)).toBe("normal");
    expect(await readReplacements(stubStorage({ local: { [REPLACEMENTS_KEY]: "junk" } }).view)).toEqual([]);
    expect(await readInputMode(null)).toBe("normal");
  });

  it("keep the mode in sync and the table in local", async () => {
    const s = stubStorage();
    expect(await writeInputMode(s.view, "kana")).toBe(true);
    expect(await writeReplacements(s.view, [{ from: "a", to: "b" }, { from: "", to: "x" }])).toBe(true);
    expect(s.sync[INPUT_MODE_KEY]).toBe("kana");
    expect(s.local[REPLACEMENTS_KEY]).toEqual([{ from: "a", to: "b" }]);
    expect(s.sync[REPLACEMENTS_KEY]).toBeUndefined();
  });
});

describe("a session in each mode", () => {
  it("behaves as before when nothing is stored (normal, no table)", async () => {
    setup();
    const sr = await start();
    expect(sr.lang).toBe("ja-JP");
    sr.fireResult("ぶいたいぷ", false);
    sr.fireResult("ぶいたいぷです", true);
    await flush(vi);
    expect(results()).toEqual([
      { transcript: "ぶいたいぷ", isFinal: false },
      { transcript: "ぶいたいぷです", isFinal: true },
    ]);
  });

  it("recognizes English in en mode", async () => {
    setup({ sync: { [INPUT_MODE_KEY]: "en" } });
    const sr = await start();
    expect(sr.lang).toBe("en-US");
  });

  it("delivers interim and final results in katakana in kana mode", async () => {
    setup({ sync: { [INPUT_MODE_KEY]: "kana" } });
    const sr = await start();
    expect(sr.lang).toBe("ja-JP");
    sr.fireResult("てすと", false);
    sr.fireResult("てすとです", true);
    await flush(vi);
    expect(results()).toEqual([
      { transcript: "テスト", isFinal: false },
      { transcript: "テストデス", isFinal: true },
    ]);
  });

  it("applies the replacement table, and keeps a replaced word as registered in kana mode", async () => {
    setup({
      sync: { [INPUT_MODE_KEY]: "kana" },
      local: { [REPLACEMENTS_KEY]: [{ from: "ぶいたいぷ", to: "vtype" }] },
    });
    const sr = await start();
    sr.fireResult("ぶいたいぷをつかう", true);
    await flush(vi);
    expect(results()).toEqual([{ transcript: "vtypeヲツカウ", isFinal: true }]);
  });

  it("follows a mode changed in the options page for the next session", async () => {
    setup();
    await writeInputMode(store.view, "en");
    await flush(vi);
    const sr = await start();
    expect(sr.lang).toBe("en-US");
  });

  it("removes the spaces between Japanese words in katakana mode too", async () => {
    setup({ sync: { [INPUT_MODE_KEY]: "kana" } });
    const sr = await start();
    sr.fireResult("てすと です", true);
    await flush(vi);
    expect(results()).toEqual([{ transcript: "テストデス", isFinal: true }]);
  });

  it.each([1, 2])("keeps the dictionary result ahead of the end after %i stop requests", async (stops) => {
    setup({ sync: { [INPUT_MODE_KEY]: "kana" } });
    let release!: () => void;
    const gate = new Promise<void>((r) => (release = r));
    hub.reading = async (text) => {
      await gate;
      return text.replace("東京", "とうきょう");
    };
    const sr = await start();
    sr.fireResult("東京に", false);
    sr.fireResult("東京に行く", true);
    for (let i = 0; i < stops; i++) {
      await hub.contentRuntime(1, 0).sendMessage({ target: "background", type: "stop", sessionId: "s1" });
      await flush(vi);
    }
    // The final has not been sent yet, so neither may the `ended` behind it.
    expect(received.map((e) => e.kind)).toEqual(["started", "result"]);
    release();
    await flush(vi);
    const kinds = received.map((e) => e.kind);
    expect(kinds.slice(-2)).toEqual(["result", "ended"]);
    expect(results().at(-1)).toEqual({ transcript: "トウキョウニ行ク", isFinal: true });
  });
});

describe("Japanese spaces (Issue #5)", () => {
  it("are removed unless switched off, also where nothing was stored or nothing can be read", async () => {
    expect(await readRemoveJapaneseSpaces(stubStorage().view)).toBe(true);
    expect(await readRemoveJapaneseSpaces(stubStorage({}, true).view)).toBe(true);
    expect(await readRemoveJapaneseSpaces(null)).toBe(true);
    expect(await readRemoveJapaneseSpaces(stubStorage({ sync: { [JAPANESE_SPACES_KEY]: "junk" } }).view)).toBe(true);
    expect(await readRemoveJapaneseSpaces(stubStorage({ sync: { [JAPANESE_SPACES_KEY]: false } }).view)).toBe(false);
  });

  it("are kept in sync, and read back as stored", async () => {
    const s = stubStorage();
    expect(await writeRemoveJapaneseSpaces(s.view, false)).toBe(true);
    expect(s.sync[JAPANESE_SPACES_KEY]).toBe(false);
    expect(s.local[JAPANESE_SPACES_KEY]).toBeUndefined();
    expect(await readRemoveJapaneseSpaces(s.view)).toBe(false);
    expect(await writeRemoveJapaneseSpaces(s.view, true)).toBe(true);
    expect(await readRemoveJapaneseSpaces(s.view)).toBe(true);
    expect(await writeRemoveJapaneseSpaces(stubStorage({}, true).view, false)).toBe(false);
    expect(await writeRemoveJapaneseSpaces(null, false)).toBe(false);
  });

  it("go from interim and final results when nothing is stored", async () => {
    setup();
    const sr = await start();
    sr.fireResult("音声 入力", false);
    sr.fireResult("GitHub の 設定 を 確認 する", true);
    await flush(vi);
    expect(results()).toEqual([
      { transcript: "音声入力", isFinal: false },
      { transcript: "GitHubの設定を確認する", isFinal: true },
    ]);
  });

  it("stay as recognized when switched off", async () => {
    setup({ sync: { [JAPANESE_SPACES_KEY]: false } });
    const sr = await start();
    sr.fireResult("音声 入力", false);
    sr.fireResult("音声 入力 テスト", true);
    await flush(vi);
    expect(results()).toEqual([
      { transcript: "音声 入力", isFinal: false },
      { transcript: "音声 入力 テスト", isFinal: true },
    ]);
  });

  it("are left alone in English", async () => {
    setup({ sync: { [INPUT_MODE_KEY]: "en" } });
    const sr = await start();
    sr.fireResult("音声 入力 Visual Studio Code", true);
    await flush(vi);
    expect(results()).toEqual([{ transcript: "音声 入力 Visual Studio Code", isFinal: true }]);
  });

  it("do not stop a replacement written with them, nor remove the spaces a replacement writes", async () => {
    setup({
      local: {
        [REPLACEMENTS_KEY]: [
          { from: "ブイ タイプ", to: "vtype" },
          { from: "まる", to: "● " },
        ],
      },
    });
    const sr = await start();
    sr.fireResult("ブイ タイプ を 使う", false);
    sr.fireResult("まる ブイ タイプ を 使う", true);
    await flush(vi);
    expect(results()).toEqual([
      { transcript: "vtypeを使う", isFinal: false },
      { transcript: "● vtypeを使う", isFinal: true },
    ]);
  });

  it("go from the late final that arrives after the user stopped", async () => {
    setup();
    const sr = await start();
    sr.fireResult("音声 入", false);
    await hub.contentRuntime(1, 0).sendMessage({ target: "background", type: "stop", sessionId: "s1" });
    await flush(vi);
    sr.fireResult("音声 入力", true); // from the replaced instance
    await flush(vi);
    const tail = received.slice(-2);
    expect(tail[0]).toMatchObject({ kind: "result", transcript: "音声入力", isFinal: true, isCurrent: false });
    expect(tail[1]).toEqual({ kind: "ended", reason: "user" });
  });

  it("follow the setting changed in the options page for the next session", async () => {
    setup();
    await writeRemoveJapaneseSpaces(store.view, false);
    await flush(vi);
    const sr = await start();
    sr.fireResult("音声 入力", true);
    await flush(vi);
    expect(results()).toEqual([{ transcript: "音声 入力", isFinal: true }]);
    expect(hub.toOffscreen.at(-1)).toMatchObject({ type: "start", removeJapaneseSpaces: false });
  });
});
