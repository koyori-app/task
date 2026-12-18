import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { defineComponent } from 'vue';
import { flushPromises, mount } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin, useQuery } from '@tanstack/vue-query';

import type { paths } from '@/generated/api';
import type { ProjectUuid, TenantUuid } from '@/lib/api-ids';
import { coveredBy, resetMutationIds } from '@/lib/task-mutation-ids';
import { useProjectEvents } from '../useProjectEvents';
import { useTaskBlocking } from '../useTaskBlocking';
import { useTaskRowMutations } from '../useTaskRowMutations';

/**
 * 自分の変更（HTTP）と、その変更の SSE の合図を同じ QueryClient で動かし、
 * 一覧の取り直しの回数と中身を見る（TASK-651・655）。
 */

type ServerTask = {
  id: string;
  status_id: string;
  parent_task_id: string | null;
  priority: 'Low' | 'High';
};

// vi.mock の factory から参照するため hoisted に置く
const { server, control, requestLog, fetchMock } = vi.hoisted(() => {
  const server = {
    tasks: new Map<string, ServerTask>(),
    /** blocker が完了していなければ blocked が待ちになる */
    relations: [] as { id: string; blocker: string; blocked: string }[],
  };
  const control = {
    /** 書き込みの応答を保留する */
    hold: false,
    held: [] as (() => void)[],
    fail: false,
    networkError: false,
  };
  const requestLog: { method: string; url: string; mutationId?: string }[] = [];

  const json = (body: unknown, status = 200) =>
    new Response(status === 204 ? null : JSON.stringify(body), {
      status,
      headers: { 'Content-Type': 'application/json' },
    });

  const fetchMock = async (request: Request) => {
    const url = new URL(request.url);
    const method = request.method.toUpperCase();
    requestLog.push({
      method,
      url: url.pathname,
      mutationId: request.headers.get('X-Task-Mutation-Id') ?? undefined,
    });
    if (method === 'GET') {
      if (url.pathname.endsWith('/relations')) {
        return json({ subtasks: [], blocks: [], blocked_by: [] });
      }
      return json({ tasks: [], total: 0, activities: [] });
    }
    const body = method === 'DELETE' ? undefined : await request.clone().json();
    if (control.hold) await new Promise<void>((resolve) => control.held.push(resolve));
    if (control.networkError) throw new TypeError('Failed to fetch');
    if (control.fail) return json({ message: 'boom' }, 500);

    const [, taskId, , relationId] =
      url.pathname.match(/\/tasks\/([^/]+)(\/relations(?:\/([^/]+))?)?$/) ?? [];
    const task = server.tasks.get(taskId);
    if (method === 'PUT' && task) {
      Object.assign(task, body);
      return json({ ...task, labels: [], assignees: [] });
    }
    if (method === 'POST' && url.pathname.endsWith('/relations')) {
      const { type, target_task_id } = body as { type: string; target_task_id: string };
      const [blocker, blocked] =
        type === 'blocks' ? [taskId, target_task_id] : [target_task_id, taskId];
      server.relations.push({ id: `rel-${server.relations.length + 1}`, blocker, blocked });
      return json({}, 201);
    }
    if (method === 'DELETE' && relationId) {
      const index = server.relations.findIndex((relation) => relation.id === relationId);
      if (index < 0) return json({ message: 'not found' }, 404);
      server.relations.splice(index, 1);
      return json(null, 204);
    }
    return json({ message: 'unexpected' }, 500);
  };

  return { server, control, requestLog, fetchMock };
});

vi.mock('@/lib/api-vue-query', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/lib/api-vue-query')>();
  const { default: createFetchClient } = await import('openapi-fetch');
  const { createClient } = await import('@koyori-app/openapi-vue-query');
  const testFetchClient = createFetchClient<paths>({
    baseUrl: 'http://test.local/api',
    fetch: (req: Request) => fetchMock(req),
  });
  return {
    ...actual,
    fetchClient: testFetchClient,
    apiClient: createClient<paths>(testFetchClient),
  };
});

class MockEventSource {
  static readonly CLOSED = 2;
  static instances: MockEventSource[] = [];
  readyState = 1;
  close = vi.fn();
  private listeners = new Map<string, ((event?: { data: string }) => void)[]>();
  constructor(readonly url: string) {
    MockEventSource.instances.push(this);
  }
  addEventListener(type: string, listener: (event?: { data: string }) => void) {
    this.listeners.set(type, [...(this.listeners.get(type) ?? []), listener]);
  }
  emit(type: string, data?: unknown) {
    const event = data === undefined ? undefined : { data: JSON.stringify(data) };
    for (const listener of this.listeners.get(type) ?? []) listener(event);
  }
}

const LIST = '/v1/tenants/{tenant_id}/projects/{project_id}/tasks';
const listKey = (query: Record<string, unknown>, projectId = 'project-1', ...rest: string[]) => [
  'get',
  LIST,
  { params: { path: { tenant_id: 'tenant-1', project_id: projectId }, query } },
  ...rest,
];

/** 表示中の一覧。A は parent-a の子、B は parent-b の子で A に依存する */
const LISTS = {
  done: listKey({ status_id: 'done' }),
  todo: listKey({ status_id: 'todo' }),
  doing: listKey({ status_id: 'doing' }),
  todoHigh: listKey({ status_id: 'todo', q: 'priority:high' }),
  todoLow: listKey({ status_id: 'todo', q: 'priority:low' }),
  blocked: listKey({ q: 'is:blocked' }),
  hiddenBlocked: listKey({ limit: 1, q: 'is:blocked' }),
  parentA: listKey({ parent_task_id: 'parent-a' }, 'project-1', 'subtasks'),
  parentB: listKey({ parent_task_id: 'parent-b' }, 'project-1', 'subtasks'),
  otherProject: listKey({ status_id: 'todo' }, 'project-2'),
};
type ListName = keyof typeof LISTS;
const IN_PROJECT = (Object.keys(LISTS) as ListName[]).filter((name) => name !== 'otherProject');

function isBlocked(task: ServerTask) {
  return server.relations.some(
    (relation) =>
      relation.blocked === task.id && server.tasks.get(relation.blocker)?.status_id !== 'done',
  );
}

/** 一覧の口の代わり。キーの条件でサーバーのタスクを絞る */
function listTasks(key: unknown[]) {
  const { path, query } = (
    key[2] as { params: { path: { project_id: string }; query: Record<string, unknown> } }
  ).params;
  if (path.project_id !== 'project-1') return { tasks: [], total: 0 };
  const terms = String(query.q ?? '').split(' ');
  const tasks = [...server.tasks.values()]
    .filter((task) => !query.status_id || task.status_id === query.status_id)
    .filter((task) => !query.parent_task_id || task.parent_task_id === query.parent_task_id)
    .filter((task) => !terms.includes('is:blocked') || isBlocked(task))
    .filter((task) => !terms.includes('priority:high') || task.priority === 'High')
    .filter((task) => !terms.includes('priority:low') || task.priority === 'Low')
    .map((task) => ({ ...task, blocked: isBlocked(task) }));
  return { tasks: query.limit ? tasks.slice(0, Number(query.limit)) : tasks, total: tasks.length };
}

describe('自分の変更と SSE の合図を合わせた一覧の取り直し', () => {
  let queryClient: QueryClient;
  let rows: ReturnType<typeof useTaskRowMutations>;
  let blocking: ReturnType<typeof useTaskBlocking>;
  let calls: Record<ListName, number>;

  const ids = (name: ListName) =>
    (queryClient.getQueryData(LISTS[name]) as { tasks: { id: string }[] }).tasks.map((t) => t.id);
  const totalOf = (name: ListName) =>
    (queryClient.getQueryData(LISTS[name]) as { total: number }).total;
  const relationGets = () =>
    requestLog.filter((entry) => entry.method === 'GET' && entry.url.endsWith('/relations')).length;
  const lastMutationId = () => requestLog.filter((entry) => entry.mutationId).at(-1)!.mutationId!;
  const emitTasks = (mutationId?: string) =>
    MockEventSource.instances
      .at(-1)!
      .emit('tasks', { kind: 'tasks_changed', mutation_id: mutationId });

  async function settle(ms = 0) {
    await vi.advanceTimersByTimeAsync(ms);
    await flushPromises();
    await vi.advanceTimersByTimeAsync(0);
    await flushPromises();
  }

  /** 一覧を表示し、最初の open の取り直しまで済ませてから回数を 0 に戻す */
  async function mountPage(tasks: ServerTask[]) {
    for (const task of tasks) server.tasks.set(task.id, { ...task });
    calls = Object.fromEntries(Object.keys(LISTS).map((name) => [name, 0])) as typeof calls;
    const Page = defineComponent({
      setup() {
        useProjectEvents('tenant-1' as TenantUuid, 'project-1' as ProjectUuid);
        for (const [name, key] of Object.entries(LISTS) as [ListName, unknown[]][]) {
          useQuery({
            queryKey: key,
            queryFn: () => {
              calls[name] += 1;
              return listTasks(key);
            },
          });
        }
        rows = useTaskRowMutations({ tenantId: 'tenant-1', projectId: 'project-1' });
        blocking = useTaskBlocking({
          tenantId: 'tenant-1',
          projectId: 'project-1',
          taskId: 'task-a',
          taskUuid: 'task-a',
        });
        return () => null;
      },
    });
    mount(Page, { global: { plugins: [[VueQueryPlugin, { queryClient }]] } });
    await settle();
    MockEventSource.instances.at(-1)!.emit('open');
    await settle(300);
    for (const name of Object.keys(calls) as ListName[]) calls[name] = 0;
    requestLog.length = 0;
  }

  /** A（完了。依存の辺は応答に見えない）と、A に依存する B（別の群・別の親） */
  const taskA = (status_id = 'done', priority: ServerTask['priority'] = 'Low'): ServerTask => ({
    id: 'task-a',
    status_id,
    parent_task_id: 'parent-a',
    priority,
  });
  const taskB: ServerTask = {
    id: 'task-b',
    status_id: 'doing',
    parent_task_id: 'parent-b',
    priority: 'Low',
  };
  const rowOf = (task: ServerTask) =>
    ({ ...task, labels: [], assignees: [], blockers: [], blocking_count: 0 }) as never;

  /**
   * 変更を送り、自分の合図を `order` の順で届ける。合図の 300ms の窓も進める。
   * `before` は応答より先に合図が届く場合
   */
  async function withSelfEvent(order: 'after' | 'before' | 'none', send: () => Promise<unknown>) {
    control.hold = order === 'before';
    const done = send();
    await settle();
    if (order === 'before') {
      emitTasks(lastMutationId());
      await settle();
      control.hold = false;
      for (const release of control.held.splice(0)) release();
    }
    await done;
    await settle();
    if (order === 'after') emitTasks(lastMutationId());
    await settle(300);
  }

  beforeEach(() => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    queryClient = new QueryClient({
      defaultOptions: {
        queries: { retry: false, staleTime: Infinity },
        mutations: { retry: false },
      },
    });
    server.tasks.clear();
    server.relations = [];
    Object.assign(control, { hold: false, held: [], fail: false, networkError: false });
    requestLog.length = 0;
    resetMutationIds();
    MockEventSource.instances = [];
    vi.stubGlobal('EventSource', MockEventSource);
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  describe('ステータスの変更（応答に依存の辺が見えない）', () => {
    for (const order of ['after', 'before', 'none'] as const) {
      it(`完了から戻すと、依存の相手の群・別の親の枝・待ちの絞り込みが揃い、各一覧は 1 回だけ取り直す（合図: ${order}）`, async () => {
        server.relations.push({ id: 'rel-1', blocker: 'task-a', blocked: 'task-b' });
        await mountPage([taskA('done'), taskB]);
        expect(ids('blocked')).toEqual([]);

        await withSelfEvent(order, () => rows.setStatus(rowOf(taskA('done')), 'todo'));

        expect(ids('blocked')).toEqual(['task-b']);
        expect(totalOf('hiddenBlocked')).toBe(1);
        expect(ids('todo')).toEqual(['task-a']);
        const parentB = queryClient.getQueryData(LISTS.parentB) as {
          tasks: { blocked: boolean }[];
        };
        expect(parentB.tasks[0].blocked).toBe(true);
        for (const name of IN_PROJECT) expect([name, calls[name]]).toEqual([name, 1]);
        expect(calls.otherProject).toBe(0);
        expect(relationGets()).toBe(1);
      });
    }

    it('完了へ移すと、依存の相手の待ちが外れる（逆向き）', async () => {
      server.relations.push({ id: 'rel-1', blocker: 'task-a', blocked: 'task-b' });
      await mountPage([taskA('todo'), taskB]);
      expect(ids('blocked')).toEqual(['task-b']);

      await withSelfEvent('after', () => rows.setStatus(rowOf(taskA('todo')), 'done'));

      expect(ids('blocked')).toEqual([]);
      expect(totalOf('hiddenBlocked')).toBe(0);
      for (const name of IN_PROJECT) expect([name, calls[name]]).toEqual([name, 1]);
      expect(calls.otherProject).toBe(0);
    });
  });

  describe('行の項目の変更（優先度）', () => {
    for (const order of ['after', 'before', 'none'] as const) {
      it(`絞り込みからの出入りを反映し、別の群・別の親・別のプロジェクトは取り直さない（合図: ${order}）`, async () => {
        await mountPage([taskA('todo', 'Low'), taskB]);
        expect(ids('todoLow')).toEqual(['task-a']);

        await withSelfEvent(order, () => rows.setPriority(rowOf(taskA('todo', 'Low')), 'High'));

        expect(ids('todoLow')).toEqual([]);
        expect(ids('todoHigh')).toEqual(['task-a']);
        const refetched = (Object.keys(calls) as ListName[]).filter((name) => calls[name] > 0);
        expect(refetched).toEqual([
          'todo',
          'todoHigh',
          'todoLow',
          'blocked',
          'hiddenBlocked',
          'parentA',
        ]);
        for (const name of refetched) expect([name, calls[name]]).toEqual([name, 1]);
      });
    }
  });

  describe('ブロック関係の追加・解除', () => {
    it('追加すると相手の待ちが一覧に出て、各一覧は 1 回だけ取り直す', async () => {
      await mountPage([taskA('todo'), taskB]);

      await withSelfEvent('after', () => blocking.addRelation('blocks', 'task-b'));

      expect(ids('blocked')).toEqual(['task-b']);
      expect(totalOf('hiddenBlocked')).toBe(1);
      for (const name of IN_PROJECT) expect([name, calls[name]]).toEqual([name, 1]);
      expect(calls.otherProject).toBe(0);
      expect(relationGets()).toBe(1);
    });

    it('解除すると相手の待ちが外れ、応答より先の合図でも各一覧は 1 回だけ取り直す', async () => {
      server.relations.push({ id: 'rel-1', blocker: 'task-a', blocked: 'task-b' });
      await mountPage([taskA('todo'), taskB]);

      await withSelfEvent('before', () => blocking.removeRelation('rel-1'));

      expect(ids('blocked')).toEqual([]);
      for (const name of IN_PROJECT) expect([name, calls[name]]).toEqual([name, 1]);
      expect(calls.otherProject).toBe(0);
    });

    it('既に外されていた（404）解除は ID を覆わず、一覧を取り直して揃える', async () => {
      await mountPage([taskA('todo'), taskB]);

      expect(await blocking.removeRelation('rel-gone')).toBe(false);
      await settle();

      expect(coveredBy(lastMutationId(), 'project-1')).toBeNull();
      for (const name of IN_PROJECT) expect([name, calls[name]]).toEqual([name, 1]);
    });
  });

  describe('取りこぼしを防ぐ', () => {
    it('同じ 300ms に他の人の合図が来たら、全部取り直す', async () => {
      await mountPage([taskA('todo', 'Low'), taskB]);

      await rows.setPriority(rowOf(taskA('todo', 'Low')), 'High');
      await settle();
      emitTasks(lastMutationId());
      emitTasks(undefined);
      await settle(300);

      for (const name of IN_PROJECT) expect(calls[name]).toBeGreaterThanOrEqual(1);
      expect(calls.done).toBe(1);
      expect(calls.parentB).toBe(1);
      expect(calls.otherProject).toBe(0);
    });

    it('拒まれた変更の合図は、全部取り直す', async () => {
      await mountPage([taskA('todo', 'Low'), taskB]);
      control.fail = true;

      await rows.setPriority(rowOf(taskA('todo', 'Low')), 'High');
      emitTasks(lastMutationId());
      await settle(300);

      for (const name of IN_PROJECT) expect([name, calls[name]]).toEqual([name, 1]);
    });

    it('通信が切れた変更は、合図が来なくても同じ範囲を取り直す', async () => {
      server.relations.push({ id: 'rel-1', blocker: 'task-a', blocked: 'task-b' });
      await mountPage([taskA('done'), taskB]);
      control.networkError = true;

      await rows.setStatus(rowOf(taskA('done')), 'todo');
      await settle(300);

      expect(coveredBy(lastMutationId(), 'project-1')).toBeNull();
      for (const name of IN_PROJECT) expect([name, calls[name]]).toEqual([name, 1]);
      expect(calls.otherProject).toBe(0);
    });

    it('表示していない一覧にも取り直しの印を付け、表示したときに取り直す', async () => {
      server.relations.push({ id: 'rel-1', blocker: 'task-a', blocked: 'task-b' });
      const hidden = listKey({ status_id: 'doing', q: 'is:blocked' });
      queryClient.setQueryData(hidden, { tasks: [], total: 0 });
      await mountPage([taskA('done'), taskB]);

      await withSelfEvent('after', () => rows.setStatus(rowOf(taskA('done')), 'todo'));

      expect(queryClient.getQueryState(hidden)?.isInvalidated).toBe(true);
    });
  });
});
