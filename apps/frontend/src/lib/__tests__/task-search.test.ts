import { describe, expect, it } from 'vitest';

import { taskSearchLimitError, trimTaskSearchQuery } from '@/lib/task-search';

const words = (sep: string, n: number) => Array.from({ length: n }, () => 'w').join(sep);

describe('trimTaskSearchQuery', () => {
  it('Rust の str::trim と同じく U+0085 を落とし U+FEFF を残す', () => {
    expect(trimTaskSearchQuery('\u0085\u3000 foo bar\t\u0085')).toBe('foo bar');
    expect(trimTaskSearchQuery('\ufefffoo\ufeff')).toBe('\ufefffoo\ufeff');
  });
});

describe('taskSearchLimitError', () => {
  it('U+0085 は語の区切りとして数える', () => {
    expect(taskSearchLimitError(words('\u0085', 30))).toBeNull();
    expect(taskSearchLimitError(words('\u0085', 31))).toBe('検索語は 30 語以内で入力してください');
  });

  it('U+FEFF は語の区切りとして数えない', () => {
    expect(taskSearchLimitError(words('\ufeff', 31))).toBeNull();
  });

  it('@名 の語も同じ区切りで数える', () => {
    expect(taskSearchLimitError(Array.from({ length: 11 }, () => '@a').join('\u0085'))).toBe(
      '検索語の @名 は 10 語以内で入力してください',
    );
  });
});
