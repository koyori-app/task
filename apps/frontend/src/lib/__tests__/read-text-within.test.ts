// readTextWithin の試験。Response.text() と同じ本文・同じ「超えた/超えぬ」の判定になることを、
// 日本語・絵文字（サロゲートペア）・BOM・不正な列を塊の境目で切って確かめ、上限を超えた本文は
// 途中で読むのをやめることを、読み取ったバイト数で縛る（時間には依らない）
import { describe, expect, it } from 'vitest';
import { readTextWithin } from '../read-text-within';

/** bytes を size ずつの塊で出し、読み取ったバイト数と解放されたかを記録する本文 */
function chunked(bytes: Uint8Array, size: number) {
  const state = { read: 0, cancelled: false };
  let offset = 0;
  const stream = new ReadableStream<Uint8Array>({
    pull(controller) {
      if (offset >= bytes.length) {
        controller.close();
        return;
      }
      const chunk = bytes.slice(offset, offset + size);
      offset += chunk.length;
      state.read += chunk.length;
      controller.enqueue(chunk);
    },
    cancel() {
      state.cancelled = true;
    },
  });
  return { response: new Response(stream), state };
}

const utf8 = (text: string) => new TextEncoder().encode(text);
const concat = (...parts: Uint8Array<ArrayBuffer>[]) => {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) {
    out.set(p, at);
    at += p.length;
  }
  return out;
};

/** 期待: text() で全部読んでから長さを見た結果 */
async function viaText(bytes: Uint8Array<ArrayBuffer>, limit: number) {
  const text = await new Response(bytes).text();
  return text.length > limit ? null : text;
}

const LIMIT = 8;
const samples: [string, Uint8Array<ArrayBuffer>][] = [
  ['ASCII ちょうど上限', utf8('abcdefgh')],
  ['ASCII 上限 + 1', utf8('abcdefghi')],
  ['日本語ちょうど上限', utf8('日本語の本文です。')],
  ['日本語 上限 + 1', utf8('日本語の本文ですね。')],
  // 7 単位 + 絵文字（2 単位）= 9 単位で超える。絵文字の手前までは 7 で超えない
  ['絵文字が境界をまたぐ', utf8('abcdefg😀')],
  // 6 単位 + 絵文字 = 8 単位でちょうど上限
  ['絵文字でちょうど上限', utf8('abcdef😀')],
  ['BOM 付き（BOM は数えない）', concat(new Uint8Array([0xef, 0xbb, 0xbf]), utf8('abcdefgh'))],
  ['不正な列（U+FFFD）', concat(utf8('abc'), new Uint8Array([0xe3, 0x81]), utf8('def'))],
  ['末尾で多バイトが途切れる', concat(utf8('abcdefg'), new Uint8Array([0xf0, 0x9f]))],
  ['空', new Uint8Array()],
];

describe('readTextWithin', () => {
  it.each(samples)('%s: どの塊の大きさでも text() と同じ本文・同じ判定', async (_, bytes) => {
    const expected = await viaText(bytes, LIMIT);
    for (const size of [1, 2, 3, 4, 5, 7, 64]) {
      const { response } = chunked(bytes, size);
      expect(await readTextWithin(response, LIMIT), `塊 ${size} バイト`).toBe(expected);
    }
  });

  it('上限を超えた本文は途中で読むのをやめて解放する（Content-Length なし）', async () => {
    // 1 MiB を超える日本語（1 文字 3 バイト・1 単位）を 16 KiB ずつ
    const bytes = utf8('あ'.repeat(400_000));
    const { response, state } = chunked(bytes, 16 * 1024);
    expect(await readTextWithin(response, 65_536)).toBeNull();
    expect(state.cancelled).toBe(true);
    // 上限の 65,536 文字 = 196,608 バイトを超えた塊で止まる
    expect(state.read).toBe(212_992);
    expect(state.read).toBeLessThan(bytes.length);
  });

  it('上限以内の本文は最後まで読んで全部を返す', async () => {
    const text = '😀'.repeat(32_768); // 65,536 単位
    const { response, state } = chunked(utf8(text), 16 * 1024);
    expect(await readTextWithin(response, 65_536)).toBe(text);
    expect(state.cancelled).toBe(false);
    expect(state.read).toBe(utf8(text).length);
  });

  it('本文の無い応答は空文字', async () => {
    expect(await readTextWithin(new Response(null), 10)).toBe('');
  });
});
