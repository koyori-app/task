import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { defineComponent, ref, type Ref } from 'vue';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin, focusManager } from '@tanstack/vue-query';
import type { paths } from '@/generated/api';

import { useOperationStates } from '../useOperationStates';
import {
  useTaskSubtasks,
  type TaskSubtaskFilters,
  type UseTaskSubtasksParams,
} from '../useTaskSubtasks';

const { control, requestLog, fetchMock, createdChildren } = vi.hoisted(() => {
  const control: {
    holdPost: boolean;
    releasePost: (() => void) | null;
    rejectPost: boolean;
    rejectNextPage: boolean;
  } = { holdPost: false, releasePost: null, rejectPost: false, rejectNextPage: false };
  const requestLog: { method: string; url: string; body?: unknown }[] = [];

  function response(body: unknown, status = 200) {
    return new Response(JSON.stringify(body), {
      status,
      headers: { 'Content-Type': 'application/json' },
    });
  }

  const parent = {
    id: 'parent-0',
    project_id: 'project-1',
    seq_id: 10,
    title: '上位タスク',
    status_id: 'status-1',
    priority: 'Medium',
    progress_pct: 0,
    is_archived: false,
    assignees: [],
    labels: [],
    created_at: '2026-09-01T00:00:00Z',
    updated_at: '2026-09-01T00:00:00Z',
  };
  const child = {
    ...parent,
    id: 'child-1',
    seq_id: 12,
    title: '既存の子',
    parent_task_id: 'parent-1',
  };
  const createdChildren: (typeof child & { label_ids: string[] })[] = [];

  const fetchMock = async (request: Request) => {
    const entry: { method: string; url: string; body?: unknown } = {
      method: request.method,
      url: request.url,
    };
    if (request.method === 'POST') entry.body = await request.clone().json();
    requestLog.push(entry);

    if (request.method === 'GET' && request.url.includes('/relations')) {
      return response({ parent, subtasks: [child], blocks: [], blocked_by: [] });
    }
    if (request.method === 'GET') {
      const query = new URL(request.url).searchParams;
      const nextPage = query.has('cursor');
      if (nextPage && control.rejectNextPage)
        return response({ message: 'temporary failure' }, 503);
      const label = query.get('label_id') ?? 'all';
      const visibleCreated = createdChildren.filter(
        (task) => !query.has('label_id') || task.label_ids.includes(query.get('label_id')!),
      );
      const tasks = [
        ...visibleCreated,
        ...Array.from({ length: 203 }, (_, i) => ({ ...child, id: `${label}-${202 - i}` })),
      ];
      return response({
        tasks: nextPage ? tasks.slice(200) : tasks.slice(0, 200),
        total: tasks.length,
        next_cursor: nextPage ? null : 'next-page',
      });
    }
    if (request.method === 'POST') {
      if (control.holdPost) {
        await new Promise<void>((resolve) => {
          control.releasePost = resolve;
        });
      }
      if (control.rejectPost) return response({ message: 'temporary failure' }, 503);
      const body = entry.body as { title: string; label_ids?: string[] };
      const created = {
        ...child,
        id: `created-${createdChildren.length}`,
        title: body.title,
        label_ids: body.label_ids ?? [],
      };
      createdChildren.push(created);
      return response({ ...created, custom_field_values: [] }, 201);
    }
    return response({});
  };

  return { control, requestLog, fetchMock, createdChildren };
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

enableAutoUnmount(afterEach);

describe('useTaskSubtasks', () => {
  let queryClient: QueryClient;
  let subtasks: ReturnType<typeof useTaskSubtasks>;
  let operations: ReturnType<typeof useOperationStates>;

  function mountHost(
    filters?: Ref<TaskSubtaskFilters>,
    parentTaskId = ref<string | null>(null),
    extra: Partial<UseTaskSubtasksParams> = {},
  ) {
    const Host = defineComponent({
      setup() {
        operations = useOperationStates();
        subtasks = useTaskSubtasks({
          tenantId: 'tenant-1',
          projectId: 'project-1',
          taskId: 'TASK-11',
          taskUuid: 'parent-1',
          parentTaskId,
          filters,
          ...extra,
        });
        return () => null;
      },
    });
    return mount(Host, { global: { plugins: [[VueQueryPlugin, { queryClient }]] } });
  }

  beforeEach(() => {
    queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    control.holdPost = false;
    control.releasePost = null;
    control.rejectPost = false;
    control.rejectNextPage = false;
    requestLog.length = 0;
    createdChildren.length = 0;
  });

  it('親と直下の子を relations API から取得する', async () => {
    mountHost();
    await flushPromises();

    expect(subtasks.parentTask.value?.title).toBe('上位タスク');
    expect(subtasks.subtasks.value.map((task) => task.title)).toEqual(['既存の子']);
    expect(requestLog[0].url).toContain('/tasks/TASK-11/relations');
  });

  it('親 UUID と継承ステータスを付けて作成し、relations を取り直す', async () => {
    mountHost();
    await flushPromises();
    const getCountBefore = requestLog.filter((entry) => entry.method === 'GET').length;

    await expect(subtasks.createSubtask('  新しい子  ', 'status-1')).resolves.toBe(true);

    const post = requestLog.find((entry) => entry.method === 'POST');
    expect(post?.body).toEqual({
      title: '新しい子',
      status_id: 'status-1',
      parent_task_id: 'parent-1',
    });
    expect(requestLog.filter((entry) => entry.method === 'GET').length).toBeGreaterThan(
      getCountBefore,
    );
  });

  it('子を作るとガントの期間なしの数を取り直す（日付の無い子は期間なしに入る）', async () => {
    mountHost();
    await flushPromises();
    const unscheduledKey = [
      'get',
      '/v1/tenants/{tenant_id}/schedule/unscheduled',
      { params: { query: { limit: 200 } } },
    ];
    queryClient.setQueryData(unscheduledKey, { total: 0, tasks: [], members: [] });

    await expect(subtasks.createSubtask('新しい子', 'status-1')).resolves.toBe(true);

    expect(queryClient.getQueryState(unscheduledKey)?.isInvalidated).toBe(true);
  });

  it('送信中の二重作成を止める', async () => {
    mountHost();
    await flushPromises();
    control.holdPost = true;

    const first = subtasks.createSubtask('1件目', 'status-1');
    await flushPromises();
    await expect(subtasks.createSubtask('2件目', 'status-1')).resolves.toBe(false);

    control.holdPost = false;
    control.releasePost?.();
    await expect(first).resolves.toBe(true);
    expect(requestLog.filter((entry) => entry.method === 'POST')).toHaveLength(1);
  });

  it('作成時の選択ラベルを引き継ぎ、再取得後も子を表示する', async () => {
    const filters = ref<TaskSubtaskFilters>({ label_id: 'X', is_archived: false });
    mountHost(filters);
    await flushPromises();

    for (const label of ['X', 'Y', undefined]) {
      filters.value = { label_id: label, is_archived: false };
      await flushPromises();
      const title = `new-${label ?? 'all'}`;
      await expect(subtasks.createSubtask(title, 'status-1')).resolves.toBe(true);
      expect(requestLog.findLast((entry) => entry.method === 'POST')?.body).toEqual({
        title,
        status_id: 'status-1',
        parent_task_id: 'parent-1',
        ...(label ? { label_ids: [label] } : {}),
      });
      expect(subtasks.subtasks.value.some((task) => task.title === title)).toBe(true);
      if (label === 'Y') {
        expect(subtasks.subtasks.value.some((task) => task.title === 'new-X')).toBe(false);
      }
    }
  });

  it('親を持つタスクには孫を作らず、親IDの変更にも追従する', async () => {
    const parentTaskId = ref<string | null>(null);
    mountHost(undefined, parentTaskId);
    await flushPromises();
    parentTaskId.value = 'ancestor-id';
    await expect(subtasks.createSubtask('作れない孫', 'status-1')).resolves.toBe(false);
    expect(requestLog.filter((entry) => entry.method === 'POST')).toEqual([]);
    expect(subtasks.createPending.value).toBe(false);

    parentTaskId.value = null;
    await expect(subtasks.createSubtask('作れる子', 'status-1')).resolves.toBe(true);
    expect(requestLog.filter((entry) => entry.method === 'POST')).toHaveLength(1);
  });

  it('一時障害では false と再試行可能なエラーを返す', async () => {
    mountHost();
    await flushPromises();
    control.rejectPost = true;

    await expect(subtasks.createSubtask('失敗する子', 'status-1')).resolves.toBe(false);
    expect(subtasks.createError.value).toBe('サブタスクを作成できませんでした');
    expect(subtasks.createPending.value).toBe(false);
  });

  it('一覧条件を全ページへ渡し、条件変更で未絞り込みのキャッシュを混ぜない', async () => {
    mountHost();
    await flushPromises();
    const filters = ref<TaskSubtaskFilters>({
      label_id: 'X',
      status_id: 'todo',
      is_archived: false,
    });
    mountHost(filters);
    await flushPromises();
    expect(subtasks.subtasks.value).toHaveLength(203);
    expect(subtasks.subtasks.value[0].id).toBe('X-0');
    expect(subtasks.subtasks.value[202].id).toBe('X-202');
    const requests = requestLog.filter((r) => !r.url.includes('/relations'));
    expect(requests).toHaveLength(2);
    for (const request of requests) {
      const query = new URL(request.url).searchParams;
      expect(query.get('label_id')).toBe('X');
      expect(query.get('status_id')).toBe('todo');
      expect(query.get('is_archived')).toBe('false');
      expect(query.get('parent_task_id')).toBe('parent-1');
      expect(query.has('root_only')).toBe(false);
    }
    expect(new URL(requests[1].url).searchParams.get('cursor')).toBe('next-page');

    filters.value = { label_id: 'Y', status_id: 'done', is_archived: true };
    await flushPromises();
    expect(subtasks.subtasks.value[0].id).toBe('Y-0');
    const lastQuery = new URL(requestLog.at(-1)!.url).searchParams;
    expect(lastQuery.get('status_id')).toBe('done');
    expect(lastQuery.get('is_archived')).toBe('true');
  });

  it('後続ページの失敗を空の成功にせず、再試行で全件を取り直す', async () => {
    control.rejectNextPage = true;
    mountHost(ref({ is_archived: false }));
    await flushPromises();
    expect(subtasks.error.value).toBe(true);
    expect(subtasks.subtasks.value).toEqual([]);
    control.rejectNextPage = false;
    subtasks.refetch();
    await flushPromises();
    expect(subtasks.error.value).toBe(false);
    expect(subtasks.subtasks.value).toHaveLength(203);
  });

  it('テナントが未解決の間は取得結果が無い（pending）として扱い、取れたら外れる', async () => {
    const tenantId = ref<string | null>(null);
    mountHost(ref({ is_archived: false }), ref(null), { tenantId });
    await flushPromises();
    expect(subtasks.pending.value).toBe(true);
    expect(subtasks.loading.value).toBe(false);
    expect(requestLog).toHaveLength(0);

    tenantId.value = 'tenant-1';
    await flushPromises();
    expect(subtasks.pending.value).toBe(false);
    expect(subtasks.subtasks.value).toHaveLength(203);
  });

  it('取得に失敗しても pending のままにはならず、error で見分けられる', async () => {
    control.rejectNextPage = true;
    mountHost(ref({ is_archived: false }));
    await flushPromises();
    expect(subtasks.pending.value).toBe(false);
    expect(subtasks.error.value).toBe(true);
  });

  describe('queryOptions', () => {
    async function focusAgain() {
      focusManager.setFocused(false);
      focusManager.setFocused(true);
      await flushPromises();
    }

    it.each([
      ['relations', undefined],
      ['一覧条件つき', ref<TaskSubtaskFilters>({ is_archived: false })],
    ])('%s: 指定が無ければフォーカス復帰で取り直す', async (_name, filters) => {
      mountHost(filters);
      await flushPromises();
      const before = requestLog.length;

      await focusAgain();
      expect(requestLog.length).toBeGreaterThan(before);
    });

    it.each([
      ['relations', undefined],
      ['一覧条件つき', ref<TaskSubtaskFilters>({ is_archived: false })],
    ])(
      '%s: refetchOnWindowFocus: false ならフォーカス復帰で取り直さない',
      async (_name, filters) => {
        mountHost(filters, ref(null), {
          queryOptions: { staleTime: 30_000, refetchOnWindowFocus: false },
        });
        await flushPromises();
        const before = requestLog.length;

        await focusAgain();
        expect(requestLog).toHaveLength(before);
      },
    );

    it('行の変更による invalidate では staleTime 内でも取り直す', async () => {
      mountHost(undefined, ref(null), {
        queryOptions: { staleTime: 30_000, refetchOnWindowFocus: false },
      });
      await flushPromises();
      const before = requestLog.length;

      await queryClient.invalidateQueries({ queryKey: ['get'] });
      await flushPromises();
      expect(requestLog.length).toBeGreaterThan(before);
    });
  });

  describe('処理中と失敗を宛先（親のタスク）ごとに持つ', () => {
    const posts = () => requestLog.filter((entry) => entry.method === 'POST');
    function mountSwitchable() {
      const task = { taskId: ref('TASK-11'), taskUuid: ref('parent-1') };
      mountHost(undefined, undefined, task);
      const moveTo = async (taskId: string, taskUuid: string) => {
        task.taskId.value = taskId;
        task.taskUuid.value = taskUuid;
        await flushPromises();
      };
      return moveTo;
    }

    it('応答待ちの間に別の親へ移ると、移った先では処理中にならず、作成を送れる', async () => {
      const moveTo = mountSwitchable();
      await flushPromises();
      control.holdPost = true;
      const first = subtasks.createSubtask('1件目', 'status-1');
      await flushPromises();
      const releaseFirst = control.releasePost;
      expect(subtasks.createPending.value).toBe(true);

      await moveTo('TASK-12', 'parent-2');
      expect(subtasks.createPending.value).toBe(false);
      control.holdPost = false;
      await expect(subtasks.createSubtask('別の親の子', 'status-1')).resolves.toBe(true);
      expect(
        posts().map((entry) => (entry.body as { parent_task_id: string }).parent_task_id),
      ).toEqual(['parent-1', 'parent-2']);

      await moveTo('TASK-11', 'parent-1');
      expect(subtasks.createPending.value).toBe(true);
      releaseFirst?.();
      await expect(first).resolves.toBe(true);
      expect(subtasks.createPending.value).toBe(false);
    });

    it('同じ親を見る別の画面でも処理中になり、応答までに二重に作らない', async () => {
      mountHost();
      const sender = subtasks;
      await flushPromises();
      control.holdPost = true;
      const first = sender.createSubtask('1件目', 'status-1');
      await flushPromises();

      mountHost();
      await flushPromises();
      expect(subtasks.createPending.value).toBe(true);
      await expect(subtasks.createSubtask('2件目', 'status-1')).resolves.toBe(false);

      control.holdPost = false;
      control.releasePost?.();
      await expect(first).resolves.toBe(true);
      expect(posts()).toHaveLength(1);
    });

    it('失敗の後は、表に何も残さない', async () => {
      mountHost();
      await flushPromises();
      control.rejectPost = true;
      await subtasks.createSubtask('失敗する子', 'status-1');
      expect(operations.state('tenant-1/project-1/TASK-11/subtask-create/')).toBeUndefined();
    });

    it('移る前に送った作成の失敗を、移った先にも、戻った後にも出さない', async () => {
      const moveTo = mountSwitchable();
      await flushPromises();
      control.holdPost = true;
      control.rejectPost = true;
      const first = subtasks.createSubtask('失敗する子', 'status-1');
      await flushPromises();

      await moveTo('TASK-12', 'parent-2');
      await moveTo('TASK-11', 'parent-1');
      control.releasePost?.();
      await expect(first).resolves.toBe(false);
      // 移ったときに前の表示は捨てている。後から届いた失敗を出し直さない
      expect(subtasks.createError.value).toBeNull();
    });

    it('出ている失敗は、別の親へ移ると消える', async () => {
      const moveTo = mountSwitchable();
      await flushPromises();
      control.rejectPost = true;
      await subtasks.createSubtask('失敗する子', 'status-1');
      expect(subtasks.createError.value).toBe('サブタスクを作成できませんでした');

      await moveTo('TASK-12', 'parent-2');
      expect(subtasks.createError.value).toBeNull();
    });

    it('移った先で送った作成の失敗は、そのタスクに出す', async () => {
      const moveTo = mountSwitchable();
      await flushPromises();
      await moveTo('TASK-12', 'parent-2');
      control.rejectPost = true;
      await expect(subtasks.createSubtask('失敗する子', 'status-1')).resolves.toBe(false);
      expect(subtasks.createError.value).toBe('サブタスクを作成できませんでした');
    });
  });
});
