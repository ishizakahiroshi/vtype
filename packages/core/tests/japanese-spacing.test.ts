// Japanese spacing (Issue #5): the pure rule, the browser recognizer's option, and how the
// transform keeps replacement rules and katakana mode working. Every browser API is a synthetic
// fake injected through options; no real browser is used.
import { describe, expect, it } from 'vitest';
import {
  createSpeechRecognizer,
  isJapaneseChar,
  isJapaneseLang,
  removeJapaneseSpaces,
  transformTranscript,
  transformTranscriptSync,
  type SpeechRecognitionConstructor,
  type SpeechRecognitionLike,
  type SpeechRecognizerOptions,
  type SpeechRecognizerResult,
} from '../src/index.js';

// --- the rule ----------------------------------------------------------------

describe('removeJapaneseSpaces', () => {
  // The table agreed in Issue #5.
  it.each([
    ['音声 入力 テスト 音声 入力 テスト', '音声入力テスト音声入力テスト'],
    ['GitHub の 設定 を 確認 する', 'GitHubの設定を確認する'],
    ['Visual Studio Code を 開く', 'Visual Studio Codeを開く'],
    ['Windows 11 を 使って います', 'Windows 11を使っています'],
    ['12 月 1 日', '12月1日'],
    ['東京　大阪', '東京　大阪'],
    ['Visual Studio Code', 'Visual Studio Code'],
  ])('%s -> %s', (input, expected) => {
    expect(removeJapaneseSpaces(input)).toBe(expected);
  });

  it('removes a run of several spaces, and spaces next to Japanese punctuation and symbols', () => {
    expect(removeJapaneseSpaces('音声   入力')).toBe('音声入力');
    expect(removeJapaneseSpaces('はい 、 そうです 。')).toBe('はい、そうです。');
    expect(removeJapaneseSpaces('100% の 確率')).toBe('100%の確率');
    expect(removeJapaneseSpaces('「 テスト 」')).toBe('「テスト」');
    expect(removeJapaneseSpaces('ｶﾀｶﾅ です')).toBe('ｶﾀｶﾅです');
    expect(removeJapaneseSpaces('𠮷野 家')).toBe('𠮷野家');
  });

  it('keeps full-width spaces, line breaks, tabs and the spaces at either end', () => {
    expect(removeJapaneseSpaces(' 音声 入力 ')).toBe(' 音声入力 ');
    expect(removeJapaneseSpaces('音声\n 入力')).toBe('音声\n 入力');
    expect(removeJapaneseSpaces('音声 \n入力')).toBe('音声 \n入力');
    expect(removeJapaneseSpaces('音声\t入力')).toBe('音声\t入力');
    expect(removeJapaneseSpaces('東京　 大阪')).toBe('東京　 大阪');
  });

  it('keeps spaces between words that are not Japanese, including full-width letters', () => {
    expect(removeJapaneseSpaces('hello world 123')).toBe('hello world 123');
    expect(removeJapaneseSpaces('Ｖｉｓｕａｌ Ｓｔｕｄｉｏ')).toBe('Ｖｉｓｕａｌ Ｓｔｕｄｉｏ');
    expect(removeJapaneseSpaces('C++ と Rust')).toBe('C++とRust');
  });

  it('gives the same text when applied again, and leaves text without spaces alone', () => {
    const once = removeJapaneseSpaces('GitHub の 設定 を Visual Studio Code で 開く');
    expect(once).toBe('GitHubの設定をVisual Studio Codeで開く');
    expect(removeJapaneseSpaces(once)).toBe(once);
    expect(removeJapaneseSpaces('')).toBe('');
    expect(removeJapaneseSpaces('音声入力')).toBe('音声入力');
  });

  it('tells Japanese characters and languages', () => {
    expect(['あ', 'ア', '漢', '々', 'ー', '、', '！', 'ｱ'].every(isJapaneseChar)).toBe(true);
    expect(['a', '1', '%', ' ', '　', 'Ａ', '１', ''].some(isJapaneseChar)).toBe(false);
    expect(['ja', 'ja-JP', 'JA-jp', 'ja-Hira'].every(isJapaneseLang)).toBe(true);
    expect(['', 'en-US', 'jav', 'jam', 'zh-CN', 'ko-KR'].some((l) => isJapaneseLang(l))).toBe(false);
    expect(isJapaneseLang(null)).toBe(false);
    expect(isJapaneseLang(undefined)).toBe(false);
  });
});

// --- the recognizer ------------------------------------------------------------

type Handler = (ev: unknown) => void;

function makeFakeSpeechRecognition() {
  const instances: FakeSR[] = [];
  class FakeSR implements SpeechRecognitionLike {
    lang = '';
    continuous = false;
    interimResults = false;
    maxAlternatives = 1;
    onstart: Handler | null = null;
    onaudiostart: Handler | null = null;
    onsoundstart: Handler | null = null;
    onspeechstart: Handler | null = null;
    onspeechend: Handler | null = null;
    onsoundend: Handler | null = null;
    onaudioend: Handler | null = null;
    onresult: SpeechRecognitionLike['onresult'] = null;
    onnomatch: Handler | null = null;
    onerror: SpeechRecognitionLike['onerror'] = null;
    onend: Handler | null = null;
    started = false;
    constructor() {
      instances.push(this);
    }
    start(): void {
      this.started = true;
    }
    stop(): void {}
    abort(): void {}
    addEventListener(): void {}
    removeEventListener(): void {}
    result(transcript: string, isFinal: boolean): void {
      const r = Object.assign([{ transcript }], { isFinal });
      this.onresult?.({ resultIndex: 0, results: [r] });
    }
  }
  return { ctor: FakeSR as unknown as SpeechRecognitionConstructor, instances };
}

function recognizer(options: Partial<SpeechRecognizerOptions> = {}) {
  const sr = makeFakeSpeechRecognition();
  const rec = createSpeechRecognizer({ lang: 'ja-JP', SpeechRecognition: sr.ctor, isChromium: true, ...options });
  const results: SpeechRecognizerResult[] = [];
  rec.on('result', (r) => results.push(r));
  const started = () => {
    rec.start();
    const instance = sr.instances.at(-1)!;
    instance.onstart?.({});
    return instance;
  };
  return { rec, sr, results, started, texts: () => results.map((r) => r.transcript) };
}

describe('createSpeechRecognizer removeJapaneseSpaces', () => {
  it('is on by default for Japanese, for interim and final results alike', () => {
    const { started, results, texts } = recognizer();
    const instance = started();
    instance.result('音声 入力', false);
    instance.result('音声 入力 テスト', true);
    expect(texts()).toEqual(['音声入力', '音声入力テスト']);
    expect(results.map((r) => r.isFinal)).toEqual([false, true]);
  });

  it('passes the transcript through unchanged when off', () => {
    const { started, texts } = recognizer({ removeJapaneseSpaces: false });
    const instance = started();
    instance.result('音声 入力', false);
    instance.result('音声 入力 テスト', true);
    expect(texts()).toEqual(['音声 入力', '音声 入力 テスト']);
  });

  it('never changes another language', () => {
    const { started, texts } = recognizer({ lang: 'en-US' });
    started().result('音声 入力 and more', true);
    expect(texts()).toEqual(['音声 入力 and more']);
  });

  it('passes an empty final result through', () => {
    const { started, results } = recognizer();
    started().result('', true);
    expect(results).toHaveLength(1);
    expect(results[0]).toMatchObject({ transcript: '', isFinal: true });
  });

  it('reads a function on every result, so a setting changed mid-recording applies at once', () => {
    let on = true;
    const { started, texts } = recognizer({ removeJapaneseSpaces: () => on });
    const instance = started();
    instance.result('音声 入力', false);
    on = false;
    instance.result('音声 入力', true);
    expect(texts()).toEqual(['音声入力', '音声 入力']);
  });

  it("goes by the language of the instance that produced the result, also after the recording ended", () => {
    let lang = 'ja-JP';
    const { rec, started, results } = recognizer({ lang: () => lang });
    const first = started();
    rec.stop(); // the instance is replaced; Chrome may still deliver its final result
    lang = 'en-US';
    first.result('音声 入力', true);
    expect(results.at(-1)).toMatchObject({ transcript: '音声入力', isCurrent: false, isFinal: true });

    const second = started();
    expect(second).not.toBe(first);
    second.result('音声 入力', true);
    expect(results.at(-1)).toMatchObject({ transcript: '音声 入力', isCurrent: true });
  });
});

// --- the transform -------------------------------------------------------------

describe('transformTranscript with removeJapaneseSpaces', () => {
  it('is off by default: text and rules as they are', () => {
    const rules = [{ from: 'ブイ タイプ', to: 'vtype' }];
    expect(transformTranscriptSync('音声 入力', { mode: 'normal', rules: [] })).toBe('音声 入力');
    expect(transformTranscriptSync('ブイ タイプ を 使う', { mode: 'normal', rules })).toBe('vtype を 使う');
    expect(transformTranscriptSync('ブイタイプ', { mode: 'normal', rules })).toBe('ブイタイプ');
  });

  it('removes the spaces and still matches a rule written with them', () => {
    const rules = [{ from: 'ブイ タイプ', to: 'vtype' }];
    const options = { mode: 'normal' as const, rules, removeJapaneseSpaces: true };
    // From a recognizer that already removed them, and from one that did not.
    expect(transformTranscriptSync('ブイタイプを使う', options)).toBe('vtypeを使う');
    expect(transformTranscriptSync('ブイ タイプ を 使う', options)).toBe('vtypeを使う');
  });

  it('keeps the spaces a rule writes in its `to`, and English rules as they are', () => {
    const rules = [
      { from: 'まる', to: '● ' },
      { from: 'visual studio code', to: 'VS Code' },
    ];
    const options = { mode: 'normal' as const, rules, removeJapaneseSpaces: true };
    expect(transformTranscriptSync('まる 項目', options)).toBe('● 項目');
    expect(transformTranscriptSync('Visual Studio Code を 開く', options)).toBe('VS Codeを開く');
  });

  it('keeps the first of two rules that become the same without spaces', () => {
    const rules = [
      { from: 'ブイ タイプ', to: 'first' },
      { from: 'ブイタイプ', to: 'second' },
    ];
    expect(transformTranscriptSync('ブイタイプ', { mode: 'normal', rules, removeJapaneseSpaces: true })).toBe('first');
  });

  it('works with katakana mode and its reading, keeping the replaced word as registered', async () => {
    const rules = [{ from: 'ぶい たいぷ', to: 'vtype' }];
    const options = { mode: 'kana' as const, rules, removeJapaneseSpaces: true };
    expect(transformTranscriptSync('ぶい たいぷ を つかう', options)).toBe('vtypeヲツカウ');
    const seen: string[] = [];
    const reading = async (text: string) => {
      seen.push(text);
      return text.replace('東京', 'とうきょう');
    };
    expect(await transformTranscript('ぶいたいぷ で 東京 に 行く', { ...options, reading })).toBe('vtypeデトウキョウニ行ク');
    expect(seen).toEqual(['で東京に行く']);
  });
});
