import { describe, expect, it } from 'vitest';

import { forgeRefetchInterval } from '../useTaskForge';

type State = Parameters<typeof forgeRefetchInterval>[0];
const withIssue = (issue: unknown) => ({ issue }) as State['data'];
const synced = withIssue({ pending_push: false });
const pending = withIssue({ pending_push: true });
const failure = (status?: number) => Object.assign(new Error('forge'), { status });

describe('forgeRefetchInterval', () => {
  it.each<[string, State, number | false]>([
    ['読み込み前', { error: null }, false],
    ['Issue と結び付いていない', { data: withIssue(null), error: null }, false],
    ['最終同期', { data: synced, error: null }, 15_000],
    ['反映待ち', { data: pending, error: null }, 3000],
    ['反映待ちで取得が失敗', { data: pending, error: failure(502) }, 3000],
    ['反映待ちで通信が失敗', { data: pending, error: new TypeError('Failed to fetch') }, 3000],
    ['最初の取得が 502', { error: failure(502) }, 15_000],
    ['404', { data: pending, error: failure(404) }, false],
    ['403', { data: synced, error: failure(403) }, false],
  ])('%s', (_name, state, expected) => {
    expect(forgeRefetchInterval(state)).toBe(expected);
  });
});
