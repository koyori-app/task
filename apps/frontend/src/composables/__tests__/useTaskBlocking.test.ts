import { beforeEach, describe, expect, it, vi } from 'vitest';
import { defineComponent, ref, type Ref } from 'vue';
import { flushPromises, mount } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import type { paths } from '@/generated/api';

import { useOperationStates } from '../useOperationStates';
import { useTaskBlocking } from '../useTaskBlocking';

const { control, requestLog, fetchMock } = vi.hoisted(() => {
  const control: {
    holdPost: boolean;
    releasePost: (() => void) | null;
    failStatus: number | null;
    failMessage: string;
    networkError: boolean;
  } = {
    holdPost: false,
    releasePost: null,
    failStatus: null,
    failMessage: 'failed',
    networkError: false,
  };
  const requestLog: { method: string; url: string; body?: unknown }[] = [];

  function response(body: unknown, status = 200) {
    return new Response(status === 204 ? null : JSON.stringify(body), {
      status,
      headers: { 'Content-Type': 'application/json' },
    });
  }

  const base = {
    project_id: 'project-1',
    status_id: 'status-1',
    priority: 'Medium',
    progress_pct: 0,
    is_archived: false,
    assignees: [],
    labels: [],
    created_at: '2026-09-01T00:00:00Z',
    updated_at: '2026-09-01T00:00:00Z',
  };

  const fetchMock = async (request: Request) => {
    const entry: { method: string; url: string; body?: unknown } = {
      method: request.method,
      url: request.url,
    };
    if (request.method === 'POST') entry.body = await request.clone().json();
    requestLog.push(entry);

    if (request.method === 'GET' && request.url.includes('/relations')) {
      return response({
        subtasks: [],
        blocks: [
          { ...base, id: 'blocked-1', seq_id: 21, title: '止めている先', relation_id: 'rel-1' },
        ],
        blocked_by: [
          { ...base, id: 'blocker-1', seq_id: 22, title: '止めてくる元', relation_id: 'rel-2' },
        ],
      });
    }
    if (request.method === 'POST' || request.method === 'DELETE') {
      if (control.holdPost) {
        await new Promise<void>((resolve) => {
          control.releasePost = resolve;
        });
      }
      if (control.networkError) throw new TypeError('Failed to fetch');
      if (control.failStatus) return response({ message: control.failMessage }, control.failStatus);
      return request.method === 'POST'
        ? response({ relation_id: 'rel-new' }, 201)
        : response(null, 204);
    }
    return response({});
  };

  return { control, requestLog, fetchMock };
});

vi.mock('@/lib/api-vue-query', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/lib/api-vue-query')>();
  const { default: createFetchClient } = await import('openapi-fetch');
  return {
    ...actual,
    fetchClient: createFetchClient<paths>({
      baseUrl: 'http://test.local/api',
      fetch: (request: Request) => fetchMock(request),
    }),
  };
});

describe('useTaskBlocking', () => {
  let queryClient: QueryClient;
  let blocking: ReturnType<typeof useTaskBlocking>;
  let operations: ReturnType<typeof useOperationStates>;

  function mountHost(task?: { id: Ref<string>; uuid: Ref<string> }) {
    const Host = defineComponent({
      setup() {
        operations = useOperationStates();
        blocking = useTaskBlocking({
          tenantId: 'tenant-1',
          projectId: 'project-1',
          taskId: task?.id ?? 'TASK-11',
          taskUuid: task?.uuid ?? 'task-1',
        });
        return () => null;
      },
    });
    return mount(Host, { global: { plugins: [[VueQueryPlugin, { queryClient }]] } });
  }

  const posts = () => requestLog.filter((entry) => entry.method === 'POST');
  const relationGets = () =>
    requestLog.filter((entry) => entry.method === 'GET' && entry.url.includes('/relations'));

  beforeEach(() => {
    queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    control.holdPost = false;
    control.releasePost = null;
    control.failStatus = null;
    control.failMessage = 'failed';
    control.networkError = false;
    requestLog.length = 0;
  });

  it('blocks と blocked_by を relations API から取得する', async () => {
    mountHost();
    await flushPromises();

    expect(requestLog[0].url).toContain('/tasks/TASK-11/relations');
    expect(blocking.blocks.value.map((e) => [e.title, e.relation_id])).toEqual([
      ['止めている先', 'rel-1'],
    ]);
    expect(blocking.blockedBy.value.map((e) => [e.title, e.relation_id])).toEqual([
      ['止めてくる元', 'rel-2'],
    ]);
  });

  it('blocks で追加すると POST の body が { type: blocks, target_task_id } になり、relations と履歴を取り直す', async () => {
    mountHost();
    await flushPromises();
    const invalidate = vi.spyOn(queryClient, 'invalidateQueries');
    const getsBefore = relationGets().length;

    await expect(blocking.addRelation('blocks', 'other-1')).resolves.toBe(true);

    expect(posts()[0].body).toEqual({ type: 'blocks', target_task_id: 'other-1' });
    expect(posts()[0].url).toContain('/tasks/TASK-11/relations');
    expect(relationGets().length).toBeGreaterThan(getsBefore);
    const keys = invalidate.mock.calls.map((call) => JSON.stringify(call[0]));
    expect(keys.some((key) => key.includes('/activities'))).toBe(true);
  });

  it('blocked_by で追加すると type が blocked_by になる', async () => {
    mountHost();
    await flushPromises();
    await expect(blocking.addRelation('blocked_by', 'other-2')).resolves.toBe(true);
    expect(posts()[0].body).toEqual({ type: 'blocked_by', target_task_id: 'other-2' });
  });

  it.each([
    [409, 'conflict', '循環する関係や同じ関係は設定できません'],
    // 並行する更新と重なってやり直しを使い切った 409 は、循環と言わない
    [
      409,
      'ほかの更新と重なりました。もう一度お試しください',
      'ほかの更新と重なりました。もう一度お試しください',
    ],
    [404, 'not-found', 'タスクが見つかりません。削除された可能性があります'],
    [503, 'failed', 'ブロック関係を更新できませんでした'],
  ])('追加が %i（%s）なら文言を出し false を返す', async (status, body, message) => {
    mountHost();
    await flushPromises();
    control.failStatus = status;
    control.failMessage = body;

    await expect(blocking.addRelation('blocks', 'other-1')).resolves.toBe(false);
    expect(blocking.mutationError.value).toBe(message);
    expect(blocking.mutating.value).toBe(false);
  });

  it('自分自身を相手にした追加は送らない', async () => {
    mountHost();
    await flushPromises();
    await expect(blocking.addRelation('blocks', 'task-1')).resolves.toBe(false);
    expect(posts()).toEqual([]);
  });

  it('飛行中の 2 件目は送らず false', async () => {
    mountHost();
    await flushPromises();
    control.holdPost = true;

    const first = blocking.addRelation('blocks', 'other-1');
    await flushPromises();
    expect(blocking.mutating.value).toBe(true);
    await expect(blocking.addRelation('blocked_by', 'other-2')).resolves.toBe(false);

    control.holdPost = false;
    control.releasePost?.();
    await expect(first).resolves.toBe(true);
    expect(posts()).toHaveLength(1);
  });

  it('removeRelation は DELETE /relations/{relation_id} を呼び、relations を取り直す', async () => {
    mountHost();
    await flushPromises();
    const getsBefore = relationGets().length;

    await expect(blocking.removeRelation('rel-1')).resolves.toBe(true);

    const del = requestLog.find((entry) => entry.method === 'DELETE');
    expect(del?.url).toContain('/tasks/TASK-11/relations/rel-1');
    expect(relationGets().length).toBeGreaterThan(getsBefore);
  });

  describe('ガントの依存の矢印（予定の関係の口）', () => {
    const scheduleRelationsKey = [
      'get',
      '/v1/tenants/{tenant_id}/schedule/relations',
      { params: { query: { from: '2026-11-02', to: '2026-11-22' } } },
    ];
    const seed = () =>
      queryClient.setQueryData(scheduleRelationsKey, { relations: [], truncated: false });
    const invalidated = () => queryClient.getQueryState(scheduleRelationsKey)?.isInvalidated;

    it('関係を足すと取り直す', async () => {
      mountHost();
      await flushPromises();
      seed();
      await expect(blocking.addRelation('blocks', 'other-1')).resolves.toBe(true);
      expect(invalidated()).toBe(true);
    });

    it('関係を外すと取り直す', async () => {
      mountHost();
      await flushPromises();
      seed();
      await expect(blocking.removeRelation('rel-1')).resolves.toBe(true);
      expect(invalidated()).toBe(true);
    });

    it('外そうとした関係が既に無い（404）時も取り直す', async () => {
      mountHost();
      await flushPromises();
      seed();
      control.failStatus = 404;
      await expect(blocking.removeRelation('rel-1')).resolves.toBe(false);
      expect(invalidated()).toBe(true);
    });
  });

  describe('一覧の行のブロック関係の印と絞り込み', () => {
    const listKey = [
      'get',
      '/v1/tenants/{tenant_id}/projects/{project_id}/tasks',
      { params: { query: { q: '-is:blocked' } } },
    ];
    const taskKey = ['get', '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}', {}];
    const seed = () => {
      queryClient.setQueryData(listKey, { tasks: [], total: 0 });
      queryClient.setQueryData(taskKey, {});
    };
    const invalidated = () => [
      queryClient.getQueryState(listKey)?.isInvalidated,
      queryClient.getQueryState(taskKey)?.isInvalidated,
    ];

    it('関係を足すと一覧と詳細を取り直す', async () => {
      mountHost();
      await flushPromises();
      seed();
      await expect(blocking.addRelation('blocks', 'other-1')).resolves.toBe(true);
      expect(invalidated()).toEqual([true, true]);
    });

    it('関係を外すと一覧と詳細を取り直す', async () => {
      mountHost();
      await flushPromises();
      seed();
      await expect(blocking.removeRelation('rel-1')).resolves.toBe(true);
      expect(invalidated()).toEqual([true, true]);
    });

    it('外そうとした関係が既に無い（404）時も一覧と詳細を取り直す', async () => {
      mountHost();
      await flushPromises();
      seed();
      control.failStatus = 404;
      await expect(blocking.removeRelation('rel-1')).resolves.toBe(false);
      expect(invalidated()).toEqual([true, true]);
    });
  });

  it('削除の失敗は文言を出し false で、relations は取り直さない', async () => {
    mountHost();
    await flushPromises();
    const getsBefore = relationGets().length;
    control.failStatus = 503;

    await expect(blocking.removeRelation('rel-1')).resolves.toBe(false);
    expect(blocking.mutationError.value).toBe('ブロック関係を外せませんでした');
    await flushPromises();
    expect(relationGets()).toHaveLength(getsBefore);
  });

  it('削除が 404（別の人が先に外した）なら実情に合う文言を出し、relations を取り直す', async () => {
    mountHost();
    await flushPromises();
    const getsBefore = relationGets().length;
    control.failStatus = 404;

    await expect(blocking.removeRelation('rel-1')).resolves.toBe(false);

    expect(blocking.mutationError.value).toBe('この関係は既に外されています');
    expect(relationGets().length).toBeGreaterThan(getsBefore);
    expect(blocking.mutating.value).toBe(false);
  });

  it.each([
    ['追加の失敗応答', 'add', false],
    ['追加の通信失敗', 'add', true],
    ['削除の失敗応答', 'remove', false],
    ['削除の通信失敗', 'remove', true],
  ] as const)(
    '送信中に別のタスクへ移ると、移る前の%sを移った先に出さない',
    async (_label, op, networkError) => {
      const task = { id: ref('TASK-11'), uuid: ref('task-1') };
      mountHost(task);
      await flushPromises();
      control.holdPost = true;

      const result =
        op === 'add' ? blocking.addRelation('blocks', 'other-1') : blocking.removeRelation('rel-1');
      await flushPromises();
      task.id.value = 'TASK-12';
      task.uuid.value = 'task-2';
      await flushPromises();

      control.failStatus = 409;
      control.networkError = networkError;
      control.releasePost?.();
      await expect(result).resolves.toBe(false);

      expect(blocking.mutationError.value).toBeNull();
      expect(blocking.mutating.value).toBe(false);
    },
  );

  it('移った先で送った要求の失敗は、そのタスクに出す', async () => {
    const task = { id: ref('TASK-11'), uuid: ref('task-1') };
    mountHost(task);
    await flushPromises();
    task.id.value = 'TASK-12';
    task.uuid.value = 'task-2';
    await flushPromises();
    control.failStatus = 503;

    await expect(blocking.addRelation('blocks', 'other-1')).resolves.toBe(false);
    expect(blocking.mutationError.value).toBe('ブロック関係を更新できませんでした');
  });

  describe('処理中を宛先（タスク）ごとに持つ', () => {
    it('応答待ちの間に別のタスクへ移ると、移った先では処理中にならず、追加を送れる', async () => {
      const task = { id: ref('TASK-11'), uuid: ref('task-1') };
      mountHost(task);
      await flushPromises();
      control.holdPost = true;
      const first = blocking.addRelation('blocks', 'other-1');
      await flushPromises();
      const releaseFirst = control.releasePost;
      expect(blocking.mutating.value).toBe(true);

      task.id.value = 'TASK-12';
      task.uuid.value = 'task-2';
      await flushPromises();
      expect(blocking.mutating.value).toBe(false);
      control.holdPost = false;
      await expect(blocking.addRelation('blocks', 'other-2')).resolves.toBe(true);
      expect(posts().map((entry) => entry.url.includes('/tasks/TASK-12/'))).toEqual([false, true]);

      // 元のタスクへ戻ると、まだ応答待ち
      task.id.value = 'TASK-11';
      task.uuid.value = 'task-1';
      await flushPromises();
      expect(blocking.mutating.value).toBe(true);
      releaseFirst?.();
      await expect(first).resolves.toBe(true);
      expect(blocking.mutating.value).toBe(false);
    });

    it('同じタスクを見る別の画面でも処理中になり、応答までに二重に送らない', async () => {
      mountHost();
      const sender = blocking;
      await flushPromises();
      control.holdPost = true;
      const first = sender.addRelation('blocks', 'other-1');
      await flushPromises();

      mountHost();
      await flushPromises();
      expect(blocking.mutating.value).toBe(true);
      await expect(blocking.addRelation('blocks', 'other-1')).resolves.toBe(false);
      await expect(blocking.removeRelation('rel-1')).resolves.toBe(false);

      control.holdPost = false;
      control.releasePost?.();
      await expect(first).resolves.toBe(true);
      expect(posts()).toHaveLength(1);
      expect(blocking.mutating.value).toBe(false);
    });

    it('止められた 2 件目は、出ている失敗を消さない', async () => {
      mountHost();
      await flushPromises();
      control.failStatus = 503;
      await blocking.addRelation('blocks', 'other-1');
      expect(blocking.mutationError.value).toBe('ブロック関係を更新できませんでした');
      const failed = blocking;

      // 別の画面が同じタスクへ送っている間
      mountHost();
      await flushPromises();
      control.failStatus = null;
      control.holdPost = true;
      const held = blocking.addRelation('blocks', 'other-2');
      await flushPromises();
      await expect(failed.addRelation('blocks', 'other-3')).resolves.toBe(false);
      expect(failed.mutationError.value).toBe('ブロック関係を更新できませんでした');

      control.holdPost = false;
      control.releasePost?.();
      await held;
    });

    it.each([
      ['成功', null, false],
      ['拒否', 409, false],
      ['通信の切断', null, true],
    ] as const)('%sの後は処理中が戻り、表に失敗を残さない', async (_label, status, network) => {
      mountHost();
      await flushPromises();
      control.failStatus = status;
      control.networkError = network;

      await blocking.addRelation('blocks', 'other-1');
      await blocking.removeRelation('rel-1');

      expect(blocking.mutating.value).toBe(false);
      expect(operations.state('tenant-1/project-1/TASK-11/blocking/')).toBeUndefined();
    });
  });
});
