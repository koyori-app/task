import { describe, expect, it } from 'vitest';

import { COMMENT_MAX_LENGTH, commentBodyError, trimCommentBody } from '../comment-body';

describe('trimCommentBody', () => {
  it('backend（Rust の str::trim）と同じく U+0085 を空白として落とす', () => {
    expect(trimCommentBody('\u0085')).toBe('');
    expect(trimCommentBody('\u0085本文\u0085')).toBe('本文');
  });

  it('U+FEFF は空白とみなさず残す（JavaScript の trim は落とす）', () => {
    expect(trimCommentBody('\ufeff')).toBe('\ufeff');
    expect('\ufeff'.trim()).toBe('');
  });

  it('日常に入る空白（全角空白・改行・タブ）は落とす', () => {
    expect(trimCommentBody(' \u3000\t\n本文 \u3000\r\n')).toBe('本文');
    expect(trimCommentBody('前 \u3000 後')).toBe('前 \u3000 後');
  });

  it('長く続く空白でも両端から一字ずつ見て切り出す（二乗の手間にならない）', () => {
    const body = 'a' + ' '.repeat(200_000) + 'b';
    const started = performance.now();
    expect(trimCommentBody(body)).toBe(body);
    expect(trimCommentBody(' \u3000'.repeat(100_000) + '本文' + '\u0085'.repeat(100_000))).toBe(
      '本文',
    );
    expect(performance.now() - started).toBeLessThan(1000);
  });
});

describe('commentBodyError', () => {
  it('上限ちょうどは通し、1 字超えたら理由を返す', () => {
    expect(commentBodyError('a'.repeat(COMMENT_MAX_LENGTH))).toBeUndefined();
    expect(commentBodyError('a'.repeat(COMMENT_MAX_LENGTH + 1))).toBe(
      '65,536文字以内で入力してください。',
    );
  });

  it('絵文字は 1 字と数える（UTF-16 の 2 単位ではない）', () => {
    expect(commentBodyError('😀'.repeat(COMMENT_MAX_LENGTH))).toBeUndefined();
  });
});
