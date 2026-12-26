import { afterEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { ref } from 'vue';

import { useOperationStates } from '../useOperationStates';
import { forgeOperationScope, useTaskForgePullRequestActions } from '../useTaskForge';

afterEach(() => vi.unstubAllGlobals());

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
