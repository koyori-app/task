import { codePointLength } from '@/lib/code-points';

/** コメント本文の上限（code point 単位）。backend の `payload::task_comments::MAX_COMMENT_LEN` と同じ値 */
export const COMMENT_MAX_LENGTH = 65_536;

// Rust の `str::trim` が落とす Unicode の White_Space。JavaScript の `trim` は U+FEFF を落とし、
// U+0085 を落とさないので、そのままでは「空白だけ」の判定が API とずれる
const WHITE_SPACE =
  '[\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]';
const EDGE_WHITE_SPACE = new RegExp(`^${WHITE_SPACE}+|${WHITE_SPACE}+$`, 'g');

/** 前後の空白を backend（Rust の `str::trim`）と同じ集合で落とす。 */
export function trimCommentBody(value: string): string {
  return value.replace(EDGE_WHITE_SPACE, '');
}

/** 送る本文が上限を超えていれば、入力欄に出す理由を返す。 */
export function commentBodyError(body: string): string | undefined {
  return codePointLength(body) > COMMENT_MAX_LENGTH
    ? `${COMMENT_MAX_LENGTH.toLocaleString('ja-JP')}文字以内で入力してください。`
    : undefined;
}
