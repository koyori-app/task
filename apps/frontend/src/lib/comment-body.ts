import { codePointLength } from '@/lib/code-points';

/** コメント本文の上限（code point 単位）。backend の `payload::task_comments::MAX_COMMENT_LEN` と同じ値 */
export const COMMENT_MAX_LENGTH = 65_536;

// Rust の `str::trim` が落とす Unicode の White_Space。JavaScript の `trim` は U+FEFF を落とし、
// U+0085 を落とさないので、そのままでは「空白だけ」の判定が API とずれる。
// 正規表現で端の連続を落とすと、途中に長い空白が続く文字列で二乗の手間になるので、両端から一字ずつ見る
const WHITE_SPACE = new Set([
  '\t',
  '\n',
  '\v',
  '\f',
  '\r',
  ' ',
  '\u0085',
  '\u00a0',
  '\u1680',
  '\u2000',
  '\u2001',
  '\u2002',
  '\u2003',
  '\u2004',
  '\u2005',
  '\u2006',
  '\u2007',
  '\u2008',
  '\u2009',
  '\u200a',
  '\u2028',
  '\u2029',
  '\u202f',
  '\u205f',
  '\u3000',
]);

/** 前後の空白を backend（Rust の `str::trim`）と同じ集合で落とす。 */
export function trimCommentBody(value: string): string {
  let start = 0;
  let end = value.length;
  while (start < end && WHITE_SPACE.has(value.charAt(start))) start++;
  while (end > start && WHITE_SPACE.has(value.charAt(end - 1))) end--;
  return value.slice(start, end);
}

/** 送る本文が上限を超えていれば、入力欄に出す理由を返す。 */
export function commentBodyError(body: string): string | undefined {
  return codePointLength(body) > COMMENT_MAX_LENGTH
    ? `${COMMENT_MAX_LENGTH.toLocaleString('ja-JP')}文字以内で入力してください。`
    : undefined;
}
