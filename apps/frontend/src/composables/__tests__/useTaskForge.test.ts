import { afterEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { ref } from 'vue';

import { useOperationStates } from '../useOperationStates';
import {
  forgeOperationScope,
  forgeRefetchInterval,
  useTaskForgePullRequestActions,
} from '../useTaskForge';

afterEach(() => vi.unstubAllGlobals());

type State = Parameters<typeof forgeRefetchInterval>[0];
const withIssue = (issue: unknown) => ({ issue }) as State['data'];
const synced = withIssue({ pending_push: false });
const pending = withIssue({ pending_push: true });
const failure = (status?: number) => Object.assign(new Error('forge'), { status });

describe('useTaskForgePullRequestActions', () => {
  it.each(['別のタスクへ移る', '画面が無くなる'])(
    '%sと PR の操作の失敗だけを消し、同じタスクのほかの操作の失敗は残す',
    async (how) => {
      vi.stubGlobal('fetch', async () =>
        Response.json({ pull_requests: [], commits: [], branches: [] }),
      );
      const taskId = ref('TASK-1');
      let states!: ReturnType<typeof useOperationStates>;
      const wrapper = mount(
        {
          setup() {
            states = useOperationStates();
            useTaskForgePullRequestActions({ tenantId: 't', projectId: 'p', taskId });
            return () => null;
          },
        },
        { global: { plugins: [[VueQueryPlugin, { queryClient: new QueryClient() }]] } },
      );
      const scope = forgeOperationScope('t', 'p', 'TASK-1');
      const forge = ['role/pr-1/', 'unlink/pr-1/', 'link/'];
      const others = ['delete/', 'comment/new/'];
      for (const kind of [...forge, ...others]) {
        await states.run(`${scope}${kind}`, () => Promise.reject(new Error('失敗')));
      }

      if (how === '画面が無くなる') wrapper.unmount();
      else taskId.value = 'TASK-2';
      await flushPromises();
      const left = [...forge, ...others].filter((kind) => states.state(`${scope}${kind}`));
      expect(left).toEqual(others);
    },
  );
});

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
