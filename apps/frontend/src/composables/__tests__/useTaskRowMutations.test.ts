import { describe, it, expect, vi, beforeEach } from 'vitest';
import { defineComponent } from 'vue';
import { mount, flushPromises } from '@vue/test-utils';
import { VueQueryPlugin, QueryClient, useQuery } from '@tanstack/vue-query';
import type { paths } from '@/generated/api';
import { coveredBy, resetMutationIds, type MutationCovers } from '@/lib/task-mutation-ids';
import { isListAffected } from '@/lib/task-list-invalidation';
import { useTaskRowMutations } from '../useTaskRowMutations';
import { useTaskActivities } from '../useTaskActivities';
import { useTaskComments } from '../useTaskComments';

// vi.mock の factory から参照するため hoisted に置く
const { control, requestLog, fetchMock } = vi.hoisted(() => {
  function jsonResponse(body: unknown, status = 200) {
    return new Response(JSON.stringify(body), {
      status,
      headers: { 'Content-Type': 'application/json' },
    });
  }

  const control: {
    /** POST を解決させずに保留する。飛行中の挙動を観測するために使う */
    holdPost: boolean;
    /** 保留中の POST を全部通す。1 件だけ持つと、2 本目で 1 本目を取り落とす */
    held: (() => void)[];
    rejectPost: boolean;
    /** この利用者を担当者に足す POST だけ失敗させる */
    rejectAssigneeId: string | null;
    /** 書き込みを 409 でこの message で拒む */
    conflictMessage: string | null;
    /** PUT（行の 1 項目の更新）が返すタスク */
    putResponse: unknown;
  } = {
    holdPost: false,
    held: [],
    rejectPost: false,
    rejectAssigneeId: null,
    conflictMessage: null,
    putResponse: null,
  };

  type Entry = { method: string; url: string; body?: unknown; mutationId?: string };
  const requestLog: Entry[] = [];

  const fetchMock = async (input: Request) => {
    const url = input.url;
    const method = input.method.toUpperCase();
    const entry: Entry = { method, url };
    const mutationId = input.headers.get('X-Task-Mutation-Id');
    if (mutationId) entry.mutationId = mutationId;
    if (method === 'POST' || method === 'PUT') entry.body = await input.clone().json();
    requestLog.push(entry);

    if (method === 'GET') {
      if (url.includes('/activities')) return jsonResponse({ activities: [], total: 0 });
      if (url.includes('/comments')) return jsonResponse({ comments: [] });
      return jsonResponse({ tasks: [], total: 0 });
    }

    if (control.holdPost) {
      await new Promise<void>((resolve) => {
        control.held.push(resolve);
      });
    }
    if (control.rejectPost) return jsonResponse({ message: 'boom' }, 500);
    if (control.conflictMessage) return jsonResponse({ message: control.conflictMessage }, 409);
    if ((entry.body as { user_id?: string } | undefined)?.user_id === control.rejectAssigneeId) {
      return jsonResponse({ message: 'boom' }, 409);
    }

    if (method === 'PUT' && control.putResponse) return jsonResponse(control.putResponse);
    if (url.endsWith('/comments')) {
      return jsonResponse({ id: 'c-new' }, 201);
    }
    return jsonResponse({ id: 'task-new', seq_id: 9 }, 201);
  };

  return { control, requestLog, fetchMock };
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

describe('useTaskRowMutations', () => {
  let queryClient: QueryClient;
  let mutations: ReturnType<typeof useTaskRowMutations>;

  /**
   * 履歴とコメント一覧も一緒にマウントする。invalidate は表示中のクエリしか
   * 取り直さないので、「行から更新したら詳細側も取り直す」の配線はこの形でしか
   * 確かめられない。
   */
  function mountHost() {
    const Host = defineComponent({
      setup() {
        mutations = useTaskRowMutations({ tenantId: 'tenant-1', projectId: 'project-1' });
        useTaskActivities({ tenantId: 'tenant-1', projectId: 'project-1', taskId: 'task-1' });
        useTaskComments({ tenantId: 'tenant-1', projectId: 'project-1', taskId: 'task-1' });
        return () => null;
      },
    });
    return mount(Host, { global: { plugins: [[VueQueryPlugin, { queryClient }]] } });
  }

  function activityRequests() {
    return requestLog.filter(
      (entry) => entry.method === 'GET' && entry.url.includes('/activities'),
    );
  }

  function commentRequests() {
    return requestLog.filter((entry) => entry.method === 'GET' && entry.url.includes('/comments'));
  }

  beforeEach(() => {
    queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
    });
    control.holdPost = false;
    control.held = [];
    control.rejectPost = false;
    control.rejectAssigneeId = null;
    control.conflictMessage = null;
    control.putResponse = null;
    requestLog.length = 0;
    resetMutationIds();
  });

  it('コメント追加の失敗を行のエラーとして残し、false を返す', async () => {
    mountHost();
    control.rejectPost = true;

    await expect(mutations.addComment('task-1', 'だめなコメント')).resolves.toBe(false);
    expect(mutations.errors.value['task-1']).toBe('コメントを追加できませんでした');
  });

  // 担当者全員の完了が必要なタスクを、未完了の担当者が残るまま完了へ移すと backend が 409 で止める
  it('完了へのドラッグ・変更が assignees-not-done で拒まれたら専用の文言を出す', async () => {
    mountHost();
    control.conflictMessage = 'assignees-not-done';

    await mutations.setStatus({ id: 'task-1', status_id: 'todo' } as never, 'done');

    expect(mutations.errors.value['task-1']).toBe('担当者全員が完了にするまで完了へ移せません');
  });

  it('他の 409 は従来の文言のまま', async () => {
    mountHost();
    control.conflictMessage = 'conflict';

    await mutations.setStatus({ id: 'task-1', status_id: 'todo' } as never, 'done');

    expect(mutations.errors.value['task-1']).toBe('更新に失敗しました');
  });

  // 飛行中の抑止を 1 件しか持たないと、行 A の送信中に行 B から送ったぶんが
  // 「押せるのに何も起きない」形で落ちる（無効化は対象単位なので B は押せる）
  it('別のタスクへのコメントは、送信中のタスクがあっても落とさない', async () => {
    mountHost();
    control.holdPost = true;

    const first = mutations.addComment('task-1', 'A のコメント');
    await flushPromises();
    expect(mutations.commentPendingTaskIds.value['task-1']).toBe(true);

    const second = mutations.addComment('task-2', 'B のコメント');
    await flushPromises();
    expect(mutations.commentPendingTaskIds.value['task-2']).toBe(true);

    control.holdPost = false;
    for (const release of control.held) release();
    await expect(first).resolves.toBe(true);
    await expect(second).resolves.toBe(true);

    const posted = requestLog.filter((entry) => entry.method === 'POST');
    expect(posted).toHaveLength(2);
    expect(posted.map((entry) => (entry.body as { body: string }).body)).toEqual([
      'A のコメント',
      'B のコメント',
    ]);
  });

  // 部署・チームを選ぶと UserSelector は 1 度に複数の toggle を出す。担当者の口は 1 人ずつなので、
  // 送信中の変更を落とすと先頭の 1 人しか入らない
  describe('担当者をまとめて変える', () => {
    const task = { id: 'task-1', assignees: [] } as never;
    const assigneePosts = () =>
      requestLog.filter((entry) => entry.method === 'POST' && entry.url.endsWith('/assignees'));
    const postedIds = () =>
      assigneePosts().map((entry) => (entry.body as { user_id: string }).user_id);

    it('担当者の変更で My Tasks の一覧も取り直す', async () => {
      mountHost();
      const spy = vi.spyOn(queryClient, 'invalidateQueries');

      await mutations.toggleAssignee(task, 'user-1', true);

      expect(spy).toHaveBeenCalledWith({
        queryKey: ['get', '/v1/tenants/{tenant_id}/users/me/tasks'],
      });
    });

    it('同時に来た変更を落とさず、1 人ずつ順に送る', async () => {
      mountHost();
      control.holdPost = true;

      const first = mutations.toggleAssignee(task, 'user-1', true);
      void mutations.toggleAssignee(task, 'user-2', true);
      void mutations.toggleAssignee(task, 'user-3', true);
      expect(mutations.pending.value['task-1']).toBe('assignees');

      // 1 人目が終わるまで 2 人目を送らない
      await vi.waitFor(() => expect(control.held).toHaveLength(1));
      expect(postedIds()).toEqual(['user-1']);

      control.holdPost = false;
      for (const release of control.held) release();
      await first;

      expect(postedIds()).toEqual(['user-1', 'user-2', 'user-3']);
      expect(mutations.pending.value['task-1']).toBeUndefined();
      expect(mutations.errors.value['task-1']).toBeUndefined();
    });

    it('途中の 1 人が失敗しても残りを送り、失敗を出して取り直す', async () => {
      mountHost();
      await flushPromises();
      control.rejectAssigneeId = 'user-2';
      const activitiesBefore = activityRequests().length;

      const first = mutations.toggleAssignee(task, 'user-1', true);
      void mutations.toggleAssignee(task, 'user-2', true);
      void mutations.toggleAssignee(task, 'user-3', true);
      await first;
      await flushPromises();

      expect(postedIds()).toEqual(['user-1', 'user-2', 'user-3']);
      expect(mutations.errors.value['task-1']).toBe('更新に失敗しました');
      // 通った人は保存済みなので、取り直さないと画面が保存の前に戻ったままになる
      expect(activityRequests().length).toBeGreaterThan(activitiesBefore);
      expect(mutations.pending.value['task-1']).toBeUndefined();
    });

    it('送り終えた後の変更は次の送信になる（前の送信に紛れない）', async () => {
      mountHost();

      await mutations.toggleAssignee(task, 'user-1', true);
      await mutations.toggleAssignee(task, 'user-2', true);

      expect(postedIds()).toEqual(['user-1', 'user-2']);
    });
  });

  it('同じタスクへの二重送信は落とす', async () => {
    mountHost();
    control.holdPost = true;

    const first = mutations.addComment('task-1', '1 回目');
    await flushPromises();
    await expect(mutations.addComment('task-1', '2 回目')).resolves.toBe(false);

    control.holdPost = false;
    for (const release of control.held) release();
    await expect(first).resolves.toBe(true);
    expect(requestLog.filter((entry) => entry.method === 'POST')).toHaveLength(1);
  });

  it('別のグループへの作成は、作成中のグループがあっても落とさない', async () => {
    mountHost();
    control.holdPost = true;

    const first = mutations.createTask({ title: 'A', statusId: 'status-a' });
    await flushPromises();
    const second = mutations.createTask({ title: 'B', statusId: 'status-b' });
    await flushPromises();

    control.holdPost = false;
    for (const release of control.held) release();
    await expect(first).resolves.toBe(true);
    await expect(second).resolves.toBe(true);
    expect(requestLog.filter((entry) => entry.method === 'POST')).toHaveLength(2);
  });

  // backend は更新のたびに task_activities を積むので、取り直さないと
  // 詳細のアクティビティ欄だけが古いまま残る（画面上は更新できているので気づけない）
  it('コメント追加のあとに履歴を取り直す', async () => {
    mountHost();
    await flushPromises();
    const before = activityRequests().length;
    expect(before).toBeGreaterThan(0);

    await expect(mutations.addComment('task-1', 'コメント')).resolves.toBe(true);
    await flushPromises();

    expect(activityRequests().length).toBeGreaterThan(before);
  });

  // カレンダーはオーバーレイで詳細を開いたまま裏に残るので、帯（schedule）も取り直す
  it('更新のあとにカレンダーの予定を取り直す', async () => {
    const scheduleFetch = vi.fn(async () => ({ tasks: [] }));
    const Calendar = defineComponent({
      setup() {
        useQuery({
          queryKey: ['get', '/v1/tenants/{tenant_id}/schedule', { params: {} }],
          queryFn: scheduleFetch,
        });
        return () => null;
      },
    });
    mount(Calendar, { global: { plugins: [[VueQueryPlugin, { queryClient }]] } });
    mountHost();
    await flushPromises();
    expect(scheduleFetch).toHaveBeenCalledTimes(1);

    await mutations.setSoftDeadline({ id: 'task-1' } as never, '2026-10-20T00:00:00Z');
    await flushPromises();

    expect(scheduleFetch).toHaveBeenCalledTimes(2);
  });

  // ガントの期間なしの数は予定と別の key なので、予定を落としても取り直されない
  it('更新のあとにガントの依存の矢印（予定の関係）を取り直す', async () => {
    const relationsFetch = vi.fn(async () => ({ relations: [], truncated: false }));
    const Gantt = defineComponent({
      setup() {
        useQuery({
          queryKey: ['get', '/v1/tenants/{tenant_id}/schedule/relations', { params: {} }],
          queryFn: relationsFetch,
        });
        return () => null;
      },
    });
    mount(Gantt, { global: { plugins: [[VueQueryPlugin, { queryClient }]] } });
    mountHost();
    await flushPromises();
    expect(relationsFetch).toHaveBeenCalledTimes(1);

    await mutations.setSoftDeadline({ id: 'task-1' } as never, '2026-10-20T00:00:00Z');
    await flushPromises();

    expect(relationsFetch).toHaveBeenCalledTimes(2);
  });

  it('更新のあとにガントの期間なしの数を取り直す', async () => {
    const unscheduledFetch = vi.fn(async () => ({ total: 0, tasks: [], members: [] }));
    const Gantt = defineComponent({
      setup() {
        useQuery({
          queryKey: ['get', '/v1/tenants/{tenant_id}/schedule/unscheduled', { params: {} }],
          queryFn: unscheduledFetch,
        });
        return () => null;
      },
    });
    mount(Gantt, { global: { plugins: [[VueQueryPlugin, { queryClient }]] } });
    mountHost();
    await flushPromises();
    expect(unscheduledFetch).toHaveBeenCalledTimes(1);

    await mutations.setSoftDeadline({ id: 'task-1' } as never, '2026-10-20T00:00:00Z');
    await flushPromises();

    expect(unscheduledFetch).toHaveBeenCalledTimes(2);
  });

  // 行と詳細（useTaskComments）が同じコメント一覧へ書くので、行から投稿したときも
  // コメント一覧を落とさないと、詳細を開いたまま足したコメントが出てこない
  it('コメント追加のあとにコメント一覧を取り直す', async () => {
    mountHost();
    await flushPromises();
    const before = commentRequests().length;
    expect(before).toBeGreaterThan(0);

    await expect(mutations.addComment('task-1', 'コメント')).resolves.toBe(true);
    await flushPromises();

    expect(commentRequests().length).toBeGreaterThan(before);
  });

  it('作成の失敗はグループごとのエラーに入る', async () => {
    mountHost();
    control.rejectPost = true;

    await expect(mutations.createTask({ title: 'X', statusId: 'status-a' })).resolves.toBe(false);
    expect(mutations.createErrors.value['status-a']).toBe('タスクを作成できませんでした');
    expect(mutations.createErrors.value['status-b']).toBeUndefined();
  });
  describe('行の更新で取り直す一覧を絞る', () => {
    const LIST = '/v1/tenants/{tenant_id}/projects/{project_id}/tasks';
    const key = (query: Record<string, unknown>, projectId = 'project-1') => [
      'get',
      LIST,
      { params: { path: { tenant_id: 'tenant-1', project_id: projectId }, query } },
    ];
    /** 一覧の各キーを表示中にし、取得の回数を数える。`hold` のキーは応答を保留する */
    function mountLists(keys: Record<string, unknown[]>, hold: string[] = []) {
      const calls: Record<string, number> = {};
      const held: (() => void)[] = [];
      const Lists = defineComponent({
        setup() {
          for (const [name, queryKey] of Object.entries(keys)) {
            calls[name] = 0;
            useQuery({
              queryKey,
              queryFn: () => {
                calls[name] += 1;
                const data = queryClient.getQueryData(queryKey) ?? { tasks: [], total: 0 };
                if (calls[name] > 1 && hold.includes(name)) {
                  return new Promise((resolve) => held.push(() => resolve(data)));
                }
                return data;
              },
            });
          }
          return () => null;
        },
      });
      mount(Lists, { global: { plugins: [[VueQueryPlugin, { queryClient }]] } });
      return { calls, held };
    }
    const lists = {
      groupA: key({ status_id: 'status-a', q: 'priority:high' }),
      groupB: key({ status_id: 'status-b' }),
      groupC: key({ status_id: 'status-c' }),
      otherProject: key({ status_id: 'status-a' }, 'project-2'),
      hiddenBlocked: key({ limit: 1, q: 'is:blocked' }),
      parentP: [...key({ parent_task_id: 'parent-p', status_id: 'status-c' }), 'subtasks'],
      parentQ: [...key({ parent_task_id: 'parent-q' }), 'subtasks'],
    };
    const task = {
      id: 'task-1',
      status_id: 'status-a',
      parent_task_id: 'parent-p',
      priority: 'Low',
      labels: [],
      assignees: [],
      blockers: [],
      blocking_count: 0,
    } as never;
    const refetched = (calls: Record<string, number>) =>
      Object.keys(calls).filter((name) => calls[name] > 1);

    it('ステータスの変わらない更新は、その行の親とステータスの指定を満たす一覧だけを取り直す', async () => {
      const { calls } = mountLists(lists);
      mountHost();
      await flushPromises();

      // groupA は priority:high の条件付き。キャッシュに行が無くても、条件へ入りうるので取り直す
      await mutations.setPriority(task, 'High');
      await flushPromises();

      // parentP は同じ親でもステータスの指定（status-c）が合わないので外す
      expect(refetched(calls)).toEqual(['groupA', 'hiddenBlocked']);
    });

    it('ステータスの変更は、ブロック関係が見えなくても相手の行が変わりうるので一覧を全部取り直す', async () => {
      const { calls } = mountLists(lists);
      mountHost();
      await flushPromises();

      // 完了した行は blockers・blocking_count が空でも、再開すると依存の相手が待ちに戻る
      await mutations.setStatus(task, 'status-b');
      await flushPromises();

      expect(refetched(calls)).toEqual(
        Object.keys(lists).filter((name) => name !== 'otherProject'),
      );
    });

    it('ステータスの変更で My Tasks の一覧も取り直す', async () => {
      mountHost();
      const spy = vi.spyOn(queryClient, 'invalidateQueries');

      await mutations.setStatus(task, 'status-b');

      expect(spy).toHaveBeenCalledWith({
        queryKey: ['get', '/v1/tenants/{tenant_id}/users/me/tasks'],
      });
    });

    it('取り直しを待たずに行を戻し、応答で置き換えた行から次の編集を組み立てる', async () => {
      const row = { ...(task as object), labels: [] as { id: string }[] };
      queryClient.setQueryData(lists.groupA, { tasks: [row], total: 1 });
      const { held } = mountLists({ groupA: lists.groupA }, ['groupA']);
      mountHost();
      await flushPromises();
      control.putResponse = { ...row, labels: [{ id: 'label-1' }] };

      await mutations.toggleLabel(row as never, 'label-1', true);
      await flushPromises();

      // 一覧の取り直しは保留中のまま、行は応答の中身になり操作できる
      expect(held).toHaveLength(1);
      expect(mutations.pending.value['task-1']).toBeUndefined();
      const cached = queryClient.getQueryData<{ tasks: { labels: { id: string }[] }[] }>(
        lists.groupA,
      )!.tasks[0];
      expect(cached.labels.map((label) => label.id)).toEqual(['label-1']);

      control.putResponse = { ...row, labels: [{ id: 'label-1' }, { id: 'label-2' }] };
      await mutations.toggleLabel(cached as never, 'label-2', true);
      const puts = requestLog.filter((entry) => entry.method === 'PUT');
      expect(puts.map((entry) => entry.body)).toEqual([
        { label_ids: ['label-1'] },
        { label_ids: ['label-1', 'label-2'] },
      ]);
      for (const release of held) release();
    });

    it('送信を始めた時点のプロジェクトへ送り、その一覧を取り直す', () => {
      const scope = { tenantId: 'tenant-1', projectId: 'project-1' };
      const row = (statusId: string, parentId: string | null) =>
        ({ kind: 'row', statusId, parentId }) as const;
      expect(isListAffected(lists.groupA, scope, row('status-a', null))).toBe(true);
      expect(isListAffected(lists.otherProject, scope, row('status-a', null))).toBe(false);
      expect(isListAffected(lists.otherProject, scope, { kind: 'project' })).toBe(false);
      expect(isListAffected(lists.parentQ, scope, row('status-c', 'parent-p'))).toBe(false);
      expect(isListAffected(lists.parentP, scope, row('status-c', 'parent-p'))).toBe(true);
      // 形の分からないキーは取り直す側に倒す
      expect(isListAffected(['get', LIST], scope, row('status-a', null))).toBe(true);
    });
  });

  describe('変更の ID（SSE の合図との照合）', () => {
    const LIST = '/v1/tenants/{tenant_id}/projects/{project_id}/tasks';
    const path = { tenant_id: 'tenant-1', project_id: 'project-1' };
    const groupKey = (status: string) => [
      'get',
      LIST,
      { params: { path, query: { status_id: status } } },
    ];
    const task = {
      id: 'task-1',
      status_id: 'status-a',
      parent_task_id: null,
      assignees: [],
      labels: [],
    } as never;
    const writes = () => requestLog.filter((entry) => entry.method !== 'GET');

    it('要求ごとに別の ID を付け、成功したら一覧と行の更新で取り直すキーを覆い、コメントは覆わない', async () => {
      mountHost();
      await mutations.setPriority(task, 'High');
      const first = mutations.toggleAssignee(task, 'user-1', true);
      void mutations.toggleAssignee(
        { ...(task as object), assignees: [] } as never,
        'user-2',
        true,
      );
      await first;

      const ids = writes().map((entry) => entry.mutationId);
      expect(ids).toHaveLength(3);
      expect(new Set(ids).size).toBe(3);
      for (const id of ids) {
        const covers = coveredBy(id, 'project-1') as MutationCovers;
        expect(covers).toBeTypeOf('function');
        expect(covers(groupKey('status-a'))).toBe(true);
        expect(
          covers(['get', `${LIST}/{id}`, { params: { path: { ...path, id: 'task-1' } } }]),
        ).toBe(true);
        // 行が出入りしない一覧は自分の変更では変わらないので飛ばし、コメントは合図を受けて取り直す
        expect(covers(groupKey('status-z'))).toBe(true);
        expect(covers(['get', `${LIST}/{id}/comments`, {}])).toBe(false);
      }
      expect(coveredBy(ids[0], 'project-2')).toBeNull();
    });

    it('失敗した要求の ID は覆わない（合図で全部取り直す）', async () => {
      mountHost();
      control.rejectPost = true;

      await mutations.setPriority(task, 'High');

      const [put] = writes();
      expect(put.mutationId).toBeDefined();
      expect(coveredBy(put.mutationId, 'project-1')).toBeNull();
    });
  });
});
