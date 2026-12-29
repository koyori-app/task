import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { computed, defineComponent, ref, toValue, type MaybeRefOrGetter } from 'vue';
import { mount, flushPromises } from '@vue/test-utils';
import { VueQueryPlugin, QueryClient } from '@tanstack/vue-query';
import type { paths } from '@/generated/api';
import { coveredBy, resetMutationIds, type MutationCovers } from '@/lib/task-mutation-ids';
import { useOperationStates } from '../useOperationStates';
import { useTaskDetail } from '../useTaskDetail';

const GET_TASK_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}' as const;
const LIST_TASKS_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/tasks' as const;
const TASK_SEARCH_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/search' as const;
const TASK_RELATIONS_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/relations' as const;

// vi.mock の factory から参照するため hoisted に置く
const {
  TENANT_ID,
  PROJECT_ID,
  TASK_SEQ_KEY,
  OTHER_TASK_SEQ_KEY,
  baseTask,
  otherTask,
  putControl,
  labelsControl,
  typesControl,
  taskGetControl,
  writeControl,
  fetchMock,
} = vi.hoisted(() => {
  const TENANT_ID = 'tenant-1';
  const PROJECT_ID = 'project-1';
  const TASK_SEQ_KEY = 'ENG-1';
  const OTHER_TASK_SEQ_KEY = 'ENG-2';

  const baseTask = {
    id: '00000000-0000-0000-0000-000000000010',
    seq_key: TASK_SEQ_KEY,
    title: '元のタイトル',
    description: null as string | null,
    status_id: 'status-1',
    priority: 'Medium',
    progress_pct: 0,
    soft_deadline: null,
    hard_deadline: null,
    // テストごとに差し替えるため、空配列（never[]）に推論させない
    labels: [] as Record<string, unknown>[],
    parent_task_id: null as string | null,
    updated_at: '2026-07-01T00:00:00Z',
  };

  // 移動先のタスク。status_id と priority は baseTask と同じ
  const otherTask = {
    ...baseTask,
    id: '00000000-0000-0000-0000-000000000011',
    seq_key: OTHER_TASK_SEQ_KEY,
    title: '別のタスク',
  };

  function jsonResponse(body: unknown, status = 200) {
    return new Response(JSON.stringify(body), {
      status,
      headers: { 'Content-Type': 'application/json' },
    });
  }

  // PUT を保留して任意のタイミングで完了（成功/失敗）させるための deferred
  const putControl: {
    resolve?: (task: Record<string, unknown>) => void;
    fail?: (status?: number, message?: string) => void;
    // 応答が届かずに切れる（確定したか分からない）
    drop?: () => void;
    body?: Promise<unknown>;
  } = {};

  // ラベル一覧 GET の応答をテストごとに切り替える
  const labelsControl: { mode: 'success' | 'error' | 'pending'; data: unknown[] } = {
    mode: 'success',
    data: [],
  };

  // 種別一覧 GET の応答。タスクの種別を選ぶ候補になる
  const typesControl: { data: unknown[] } = { data: [] };
  // タスクの GET を返さずに止め、渡された signal を控える（移ったら中断されるかを見る）
  // releases は、止めた GET へ後から応答を返す
  const taskGetControl: {
    hold: boolean;
    signals: AbortSignal[];
    releases: ((task: Record<string, unknown>) => void)[];
  } = { hold: false, signals: [], releases: [] };
  // 書き込みに付いた変更の ID（X-Task-Mutation-Id）。DELETE は hold で応答を止められる
  const writeControl: {
    ids: { method: string; id: string | null }[];
    holdDelete: boolean;
    rejectDelete: boolean;
    /** true の間は DELETE を通信エラーで落とす */
    networkDown: boolean;
    releaseDelete?: () => void;
    /** 表示制限の変更（PUT .../visibility）を返す状態。hold で応答を止める */
    visibilityStatus?: number;
    holdVisibility?: boolean;
    releaseVisibility?: () => void;
  } = { ids: [], holdDelete: false, rejectDelete: false, networkDown: false };

  const fetchMock = async (input: Request) => {
    const url = input.url;
    const method = input.method.toUpperCase();
    if (method !== 'GET') {
      writeControl.ids.push({ method, id: input.headers.get('X-Task-Mutation-Id') });
    }
    if (method === 'DELETE' && writeControl.networkDown) throw new TypeError('Failed to fetch');
    if (method === 'DELETE' && writeControl.holdDelete) {
      await new Promise<void>((resolve) => (writeControl.releaseDelete = resolve));
    }

    if (method === 'PUT' && url.endsWith(`/tasks/${TASK_SEQ_KEY}/visibility`)) {
      if (writeControl.holdVisibility) {
        await new Promise<void>((resolve) => (writeControl.releaseVisibility = resolve));
      }
      const status = writeControl.visibilityStatus ?? 200;
      if (status !== 200) return jsonResponse({ message: 'denied' }, status);
      return jsonResponse({ members_only: true });
    }
    if (method === 'GET' && url.endsWith(`/tasks/${TASK_SEQ_KEY}`)) {
      if (taskGetControl.hold) {
        taskGetControl.signals.push(input.signal);
        return new Promise<Response>((resolve) => {
          taskGetControl.releases.push((task) => resolve(jsonResponse(task)));
        });
      }
      return jsonResponse(baseTask);
    }
    if (method === 'GET' && url.endsWith(`/tasks/${OTHER_TASK_SEQ_KEY}`)) {
      return jsonResponse(otherTask);
    }
    if (method === 'GET' && url.endsWith('/statuses')) {
      return jsonResponse([]);
    }
    if (method === 'GET' && url.endsWith('/labels')) {
      if (labelsControl.mode === 'pending') return new Promise<Response>(() => {});
      if (labelsControl.mode === 'error') return jsonResponse({ message: 'boom' }, 500);
      return jsonResponse(labelsControl.data);
    }
    if (method === 'GET' && url.endsWith('/task-types')) {
      return jsonResponse(typesControl.data);
    }
    if (
      method === 'PUT' &&
      (url.endsWith(`/tasks/${TASK_SEQ_KEY}`) || url.endsWith(`/tasks/${OTHER_TASK_SEQ_KEY}`))
    ) {
      // await すると putControl.resolve の代入が遅れるので、Promise のまま持つ
      putControl.body = input.clone().json();
      return new Promise<Response>((resolve, reject) => {
        putControl.resolve = (task) => resolve(jsonResponse(task));
        putControl.drop = () => reject(new TypeError('Failed to fetch'));
        putControl.fail = (status = 400, message = 'invalid') =>
          resolve(jsonResponse({ message }, status));
      });
    }
    if (method === 'DELETE' && url.endsWith(`/tasks/${TASK_SEQ_KEY}`)) {
      if (writeControl.rejectDelete) return jsonResponse({ message: 'boom' }, 500);
      return new Response(null, { status: 204 });
    }
    return jsonResponse({ message: 'not found' }, 404);
  };

  return {
    TENANT_ID,
    PROJECT_ID,
    TASK_SEQ_KEY,
    OTHER_TASK_SEQ_KEY,
    baseTask,
    otherTask,
    putControl,
    labelsControl,
    typesControl,
    taskGetControl,
    writeControl,
    fetchMock,
  };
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

vi.mock('@/composables/useResolvedTenantId', () => ({
  useResolvedTenantId: (displayId: MaybeRefOrGetter<string>) => ({
    tenantId: computed(() => (toValue(displayId) === 'acme' ? TENANT_ID : 'tenant-2')),
    isTenantNotFound: ref(false),
    isResolving: ref(false),
    isError: ref(false),
  }),
}));

vi.mock('@/composables/useResolvedProjectId', () => ({
  useResolvedProjectId: (tenantId: MaybeRefOrGetter<string>) => ({
    projectId: computed(() => (toValue(tenantId) === TENANT_ID ? PROJECT_ID : 'project-2')),
    isProjectNotFound: ref(false),
    isResolving: ref(false),
    isError: ref(false),
  }),
}));

const taskQueryKey = [
  'get',
  GET_TASK_PATH,
  { params: { path: { tenant_id: TENANT_ID, project_id: PROJECT_ID, id: TASK_SEQ_KEY } } },
] as const;
const otherTaskQueryKey = [
  'get',
  GET_TASK_PATH,
  { params: { path: { tenant_id: TENANT_ID, project_id: PROJECT_ID, id: OTHER_TASK_SEQ_KEY } } },
] as const;
const listQueryKey = [
  'get',
  LIST_TASKS_PATH,
  { params: { path: { tenant_id: TENANT_ID, project_id: PROJECT_ID } } },
] as const;
// カレンダーの帯。オーバーレイで詳細を開いたまま裏に残るので、更新・削除で取り直す
const scheduleQueryKey = [
  'get',
  '/v1/tenants/{tenant_id}/schedule',
  { params: { path: { tenant_id: TENANT_ID }, query: { from: '2026-10-12', to: '2026-10-25' } } },
] as const;
// ガントの期間なしの数。予定の key とは別なので、予定を落としても前方一致しない
const unscheduledQueryKey = [
  'get',
  '/v1/tenants/{tenant_id}/schedule/unscheduled',
  { params: { path: { tenant_id: TENANT_ID }, query: { limit: 200 } } },
] as const;
// My Tasks。詳細をオーバーレイで開くので、裏の一覧も取り直す
const myTasksQueryKey = [
  'get',
  '/v1/tenants/{tenant_id}/users/me/tasks',
  {
    params: {
      path: { tenant_id: TENANT_ID },
      query: { filter: 'today', limit: 50, offset: 0 },
    },
  },
] as const;
const searchQueryKey = [
  'get',
  TASK_SEARCH_PATH,
  {
    params: {
      path: { tenant_id: TENANT_ID, project_id: PROJECT_ID },
      query: { q: '元の' },
    },
  },
] as const;

describe('useTaskDetail のキャッシュ同期', () => {
  let queryClient: QueryClient;
  let detail: ReturnType<typeof useTaskDetail>;
  let onAfterDelete: ReturnType<typeof vi.fn<(listHref: string) => void>>;

  function mountHost(
    taskId: MaybeRefOrGetter<string> = TASK_SEQ_KEY,
    tenantDisplayId: MaybeRefOrGetter<string> = 'acme',
  ) {
    const Host = defineComponent({
      setup() {
        detail = useTaskDetail({
          tenantDisplayId,
          projectKey: 'ENG',
          taskId,
          onAfterDelete,
        });
        return () => null;
      },
    });
    return mount(Host, {
      global: { plugins: [[VueQueryPlugin, { queryClient }]] },
    });
  }

  function seedListAndSearchCaches() {
    queryClient.setQueryData(listQueryKey, { tasks: [baseTask] });
    queryClient.setQueryData(searchQueryKey, { tasks: [baseTask] });
    queryClient.setQueryData(scheduleQueryKey, { tasks: [] });
    queryClient.setQueryData(myTasksQueryKey, { tasks: [], total: 0 });
  }

  beforeEach(() => {
    queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
    });
    onAfterDelete = vi.fn<(listHref: string) => void>();
    putControl.resolve = undefined;
    putControl.body = undefined;
    labelsControl.mode = 'success';
    labelsControl.data = [];
    typesControl.data = [];
    baseTask.labels = [];
    delete (baseTask as Record<string, unknown>).task_type;
    baseTask.parent_task_id = null;
    baseTask.description = null;
    baseTask.status_id = 'status-1';
    baseTask.progress_pct = 0;
    taskGetControl.hold = false;
    taskGetControl.signals = [];
    taskGetControl.releases = [];
    writeControl.ids = [];
    writeControl.holdDelete = false;
    writeControl.rejectDelete = false;
    writeControl.visibilityStatus = undefined;
    writeControl.holdVisibility = false;
    writeControl.networkDown = false;
    resetMutationIds();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('ラベル一覧の取得失敗は projectLabelsError として公開し、詳細全体の isError にはしない', async () => {
    labelsControl.mode = 'error';
    mountHost();
    await flushPromises();

    expect(detail.projectLabelsError.value).toBe(true);
    expect(detail.projectLabelsLoading.value).toBe(false);
    expect(detail.projectLabels.value).toEqual([]);
    expect(detail.isError.value).toBe(false);
    expect(detail.isLoading.value).toBe(false);
  });

  it('ラベル一覧の取得中は projectLabelsLoading が true になる', async () => {
    labelsControl.mode = 'pending';
    mountHost();
    await flushPromises();

    expect(detail.projectLabelsLoading.value).toBe(true);
    expect(detail.projectLabelsError.value).toBe(false);
    expect(detail.isLoading.value).toBe(false);
  });

  it('ペイン切替（unmount）後に完了した更新でも、詳細キャッシュ更新と一覧・検索の invalidate が走る', async () => {
    const wrapper = mountHost();
    await flushPromises();
    expect(queryClient.getQueryData(taskQueryKey)).toMatchObject({ title: '元のタイトル' });

    seedListAndSearchCaches();

    detail.onSaveTitle('新しいタイトル');
    await flushPromises();
    expect(putControl.resolve).toBeDefined();

    // PUT が完了する前にペインを切り替える（コンポーネント再生成で unmount）
    wrapper.unmount();

    putControl.resolve!({ ...baseTask, title: '新しいタイトル' });
    await flushPromises();

    expect(queryClient.getQueryData(taskQueryKey)).toMatchObject({ title: '新しいタイトル' });
    expect(queryClient.getQueryState(listQueryKey)?.isInvalidated).toBe(true);
    expect(queryClient.getQueryState(searchQueryKey)?.isInvalidated).toBe(true);
  });

  it('title の保存応答の updated_at が、詳細のキャッシュと displayTask に入る', async () => {
    mountHost();
    await flushPromises();

    detail.onSaveTitle('新しいタイトル');
    await flushPromises();
    putControl.resolve!({
      ...baseTask,
      title: '新しいタイトル',
      updated_at: '2026-07-20T00:00:00Z',
    });
    await flushPromises();

    expect(queryClient.getQueryData(taskQueryKey)).toMatchObject({
      updated_at: '2026-07-20T00:00:00Z',
    });
    expect(detail.displayTask.value?.updated_at).toBe('2026-07-20T00:00:00Z');
  });

  it.each([
    ['status_id', () => detail.onStatusChange('status-done'), { status_id: 'status-done' }],
    ['priority', () => detail.onPriorityChange('High'), { priority: 'High' }],
    ['labels', () => detail.onSaveLabels([]), { labels: [] }],
  ])('%s の保存でも、応答の updated_at がキャッシュへ入る', async (field, act, patch) => {
    if (field === 'labels') {
      baseTask.labels = [
        {
          id: '00000000-0000-0000-0000-000000000001',
          name: 'a',
          description: '',
          color: '#111111',
          icon_url: null,
          project_id: PROJECT_ID,
        },
      ];
    }
    mountHost();
    await flushPromises();

    act();
    await flushPromises();
    putControl.resolve!({ ...baseTask, ...patch, updated_at: '2026-07-21T00:00:00Z' });
    await flushPromises();

    expect(queryClient.getQueryData(taskQueryKey)).toMatchObject({
      updated_at: '2026-07-21T00:00:00Z',
    });
  });

  it('別フィールドの古い応答が後から届いても、updated_at を巻き戻さない', async () => {
    mountHost();
    await flushPromises();

    detail.onSaveTitle('1 回目');
    await flushPromises();
    const resolveFirst = putControl.resolve!;
    detail.onPriorityChange('High');
    await flushPromises();
    putControl.resolve!({ ...baseTask, priority: 'High', updated_at: '2026-07-22T00:00:00Z' });
    await flushPromises();
    resolveFirst({ ...baseTask, title: '1 回目', updated_at: '2026-07-21T00:00:00Z' });
    await flushPromises();

    expect(queryClient.getQueryData(taskQueryKey)).toMatchObject({
      title: '1 回目',
      updated_at: '2026-07-22T00:00:00Z',
    });
  });

  it('状態を変えたら、応答の completed_at も詳細のキャッシュへ入る', async () => {
    mountHost();
    await flushPromises();

    detail.onStatusChange('status-done');
    await flushPromises();
    putControl.resolve!({
      ...baseTask,
      status_id: 'status-done',
      completed_at: '2026-07-14T09:00:00Z',
    });
    await flushPromises();

    expect(queryClient.getQueryData(taskQueryKey)).toMatchObject({
      status_id: 'status-done',
      completed_at: '2026-07-14T09:00:00Z',
    });
  });

  describe('完了に合わせて変わる進捗（TASK-686）', () => {
    const cached = () =>
      queryClient.getQueryData<{ status_id: string; progress_pct: number }>(taskQueryKey);
    const startStatus = async (statusId: string) => {
      detail.onStatusChange(statusId);
      await flushPromises();
      return { resolve: putControl.resolve!, drop: putControl.drop! };
    };
    const startProgress = async (value: number) => {
      detail.onSaveProgressPct(value);
      await flushPromises();
      return { resolve: putControl.resolve!, drop: putControl.drop! };
    };

    beforeEach(() => {
      baseTask.progress_pct = 37;
    });

    it('完了と再開の応答の進捗を、取り直さずに反映する', async () => {
      mountHost();
      await flushPromises();
      taskGetControl.hold = true;

      const done = await startStatus('status-done');
      done.resolve({ ...baseTask, status_id: 'status-done', progress_pct: 100 });
      await flushPromises();
      expect(detail.displayTask.value?.progress_pct).toBe(100);

      const reopened = await startStatus('status-1');
      reopened.resolve({ ...baseTask, status_id: 'status-1', progress_pct: 37 });
      await flushPromises();
      expect(detail.displayTask.value?.progress_pct).toBe(37);
      expect(taskGetControl.signals).toHaveLength(0);
    });

    it('完了の失敗では、進捗を変えない', async () => {
      mountHost();
      await flushPromises();
      await startStatus('status-done');
      putControl.fail!(409, 'assignees-not-done');
      await flushPromises();
      expect(cached()).toMatchObject({ status_id: 'status-1', progress_pct: 37 });
    });

    // 送った順は 進捗 → 完了。応答は逆に届く
    it('完了より前に送った進捗の遅い応答で上書きせず、両方が終わってから確定値を取り直す', async () => {
      mountHost();
      await flushPromises();
      const progress = await startProgress(60);
      const done = await startStatus('status-done');
      taskGetControl.hold = true;

      done.resolve({ ...baseTask, status_id: 'status-done', progress_pct: 100 });
      await flushPromises();
      expect(cached()).toMatchObject({ status_id: 'status-done', progress_pct: 100 });
      // 入力した値は、その保存が終わるまで表示に残す
      expect(detail.displayTask.value?.progress_pct).toBe(60);
      expect(taskGetControl.signals).toHaveLength(0);

      progress.resolve({ ...baseTask, progress_pct: 60 });
      await flushPromises();
      expect(cached()?.progress_pct).toBe(100);
      expect(taskGetControl.signals).toHaveLength(1);
    });

    // 送った順は 完了 → 進捗。DB では 進捗 → 完了 の順に確定した
    it('後から送った進捗を完了の遅い応答で上書きせず、確定した順の値へ揃える', async () => {
      mountHost();
      await flushPromises();
      const done = await startStatus('status-done');
      const progress = await startProgress(60);

      progress.resolve({ ...baseTask, progress_pct: 60 });
      await flushPromises();
      expect(cached()?.progress_pct).toBe(60);

      baseTask.status_id = 'status-done';
      baseTask.progress_pct = 100;
      const seen: (number | undefined)[] = [];
      const unsubscribe = queryClient
        .getQueryCache()
        .subscribe(() => seen.push(cached()?.progress_pct));
      done.resolve({ ...baseTask, status_id: 'status-done', progress_pct: 100 });
      await flushPromises();
      unsubscribe();
      expect(seen[0]).toBe(60);
      expect(cached()).toMatchObject({ status_id: 'status-done', progress_pct: 100 });
    });

    it('保存より前に始まっていた取得の古い値は残さない', async () => {
      mountHost();
      await flushPromises();
      taskGetControl.hold = true;
      void queryClient.invalidateQueries({ queryKey: taskQueryKey });
      await flushPromises();
      expect(taskGetControl.signals).toHaveLength(1);

      const done = await startStatus('status-done');
      done.resolve({ ...baseTask, status_id: 'status-done', progress_pct: 100 });
      await flushPromises();
      expect(cached()?.progress_pct).toBe(100);
      expect(taskGetControl.signals[0]!.aborted).toBe(true);
      expect(taskGetControl.signals).toHaveLength(2);
    });

    const startStaleFetch = async () => {
      const stale = { ...baseTask };
      taskGetControl.hold = true;
      void queryClient.invalidateQueries({ queryKey: taskQueryKey });
      await flushPromises();
      expect(taskGetControl.releases).toHaveLength(1);
      taskGetControl.hold = false;
      return () => taskGetControl.releases[0]!(stale);
    };

    it.each([
      ['状態', () => startStatus('status-done'), { status_id: 'status-done', progress_pct: 100 }],
      ['進捗', () => startProgress(60), { status_id: 'status-1', progress_pct: 60 }],
    ])('%sの保存中に始まった取得の古い値で、確定値を戻さない', async (_name, start, saved) => {
      mountHost();
      await flushPromises();
      const saving = await start();
      const releaseStale = await startStaleFetch();

      Object.assign(baseTask, saved);
      saving.resolve({ ...baseTask });
      await flushPromises();
      releaseStale();
      await flushPromises();
      expect(cached()).toMatchObject(saved);
    });

    it('重なった状態の保存の間に古い取得が届いても、全部終わったら確定値に揃える', async () => {
      mountHost();
      await flushPromises();
      const first = await startStatus('status-review');
      const last = await startStatus('status-done');
      const releaseStale = await startStaleFetch();

      const saved = { status_id: 'status-done', progress_pct: 100 };
      Object.assign(baseTask, saved);
      last.resolve({ ...baseTask });
      await flushPromises();
      releaseStale();
      await flushPromises();
      first.resolve({ ...baseTask, status_id: 'status-review', progress_pct: 37 });
      await flushPromises();
      expect(cached()).toMatchObject(saved);
    });

    it.each([
      ['状態', () => startStatus('status-done')],
      ['進捗', () => startProgress(60)],
    ])('%sの保存が通信断で終わったら、詳細を取り直す', async (_name, start) => {
      mountHost();
      await flushPromises();
      const saving = await start();
      // サーバーでは確定していた
      baseTask.status_id = 'status-done';
      baseTask.progress_pct = 100;
      saving.drop();
      await flushPromises();
      expect(detail.displayTask.value).toMatchObject({
        status_id: 'status-done',
        progress_pct: 100,
      });
    });

    it('別のタスクへ移った後の完了は、前のタスクのキャッシュだけに進捗を書く', async () => {
      const taskId = ref(TASK_SEQ_KEY);
      mountHost(taskId);
      await flushPromises();
      const progress = await startProgress(60);
      const done = await startStatus('status-done');
      taskId.value = OTHER_TASK_SEQ_KEY;
      await flushPromises();

      done.resolve({ ...baseTask, status_id: 'status-done', progress_pct: 100 });
      progress.resolve({ ...baseTask, progress_pct: 60 });
      await flushPromises();

      expect(cached()).toMatchObject({ status_id: 'status-done', progress_pct: 100 });
      // 表示していないので、次に開いたときに取り直す
      expect(queryClient.getQueryState(taskQueryKey)?.isInvalidated).toBe(true);
      expect(queryClient.getQueryState(otherTaskQueryKey)?.isInvalidated).toBe(false);
      expect(detail.displayTask.value).toMatchObject({
        status_id: otherTask.status_id,
        progress_pct: otherTask.progress_pct,
      });
    });

    it('移った先で届いた古い進捗の保存の失敗は、移った先に出さず、前のタスクに戻ると帯に出す', async () => {
      const taskId = ref(TASK_SEQ_KEY);
      mountHost(taskId);
      await flushPromises();
      await startProgress(60);
      const failProgress = putControl.fail!;
      const done = await startStatus('status-done');
      taskId.value = OTHER_TASK_SEQ_KEY;
      await flushPromises();

      failProgress(500);
      done.resolve({ ...baseTask, status_id: 'status-done', progress_pct: 100 });
      await flushPromises();

      expect(cached()).toMatchObject({ status_id: 'status-done', progress_pct: 100 });
      expect(queryClient.getQueryState(taskQueryKey)?.isInvalidated).toBe(true);
      expect(queryClient.getQueryState(otherTaskQueryKey)?.isInvalidated).toBe(false);
      expect(detail.displayTask.value?.progress_pct).toBe(otherTask.progress_pct);
      expect(detail.fieldErrors.value.progress_pct).toBeUndefined();
      expect(detail.saveFailures.value).toEqual([]);

      taskId.value = TASK_SEQ_KEY;
      await flushPromises();
      expect(detail.saveFailures.value).toEqual([
        { field: 'progress_pct', message: '進捗の更新に失敗しました' },
      ]);
    });
  });

  it('状態以外の更新では、completed_at を応答で書き換えない', async () => {
    mountHost();
    await flushPromises();
    queryClient.setQueryData(taskQueryKey, {
      ...baseTask,
      completed_at: '2026-07-14T09:00:00Z',
    });

    detail.onSaveTitle('新しいタイトル');
    await flushPromises();
    putControl.resolve!({ ...baseTask, title: '新しいタイトル', completed_at: null });
    await flushPromises();

    expect(queryClient.getQueryData(taskQueryKey)).toMatchObject({
      title: '新しいタイトル',
      completed_at: '2026-07-14T09:00:00Z',
    });
  });

  it('検索結果表示中の更新で検索キャッシュとカレンダーの予定も invalidate される（mount したまま）', async () => {
    mountHost();
    await flushPromises();
    seedListAndSearchCaches();

    detail.onSaveTitle('新しいタイトル');
    await flushPromises();
    putControl.resolve!({ ...baseTask, title: '新しいタイトル' });
    await flushPromises();

    expect(queryClient.getQueryState(searchQueryKey)?.isInvalidated).toBe(true);
    expect(queryClient.getQueryState(listQueryKey)?.isInvalidated).toBe(true);
    expect(queryClient.getQueryState(scheduleQueryKey)?.isInvalidated).toBe(true);
    expect(queryClient.getQueryState(myTasksQueryKey)?.isInvalidated).toBe(true);
  });

  it('保存が確定したら savedField にそのフィールドが入り、2 秒で消える', async () => {
    // vue-query の notifyManager は setTimeout で通知するので、fake timer 中は
    // flushPromises だけでなく advanceTimersByTimeAsync でも進める
    vi.useFakeTimers();
    mountHost();
    await flushPromises();
    await vi.advanceTimersByTimeAsync(0);

    detail.onSaveTitle('新しいタイトル');
    await flushPromises();
    await vi.advanceTimersByTimeAsync(0);
    // 飛行中はまだ保存していない
    expect(detail.savedField.value).toBeNull();

    putControl.resolve!({ ...baseTask, title: '新しいタイトル' });
    await flushPromises();
    await vi.advanceTimersByTimeAsync(0);
    expect(detail.savedField.value).toBe('title');

    await vi.advanceTimersByTimeAsync(1_999);
    expect(detail.savedField.value).toBe('title');
    await vi.advanceTimersByTimeAsync(1);
    expect(detail.savedField.value).toBeNull();
  });

  it.each([
    ['status_id', () => detail.onStatusChange('status-done'), { status_id: 'status-done' }],
    ['priority', () => detail.onPriorityChange('High'), { priority: 'High' }],
    ['labels', () => detail.onSaveLabels([]), { labels: [] }],
  ])('%s の保存が確定したら savedField がそのフィールドになる', async (field, act, patch) => {
    if (field === 'labels') {
      baseTask.labels = [{ id: '00000000-0000-0000-0000-000000000001', name: 'a' }];
    }
    mountHost();
    await flushPromises();

    detail.onSaveTitle('新しいタイトル');
    await flushPromises();
    putControl.resolve!({ ...baseTask, title: '新しいタイトル' });
    await flushPromises();
    expect(detail.savedField.value).toBe('title');

    act();
    await flushPromises();
    expect(detail.savedField.value).toBe('title');
    putControl.resolve!({ ...baseTask, title: '新しいタイトル', ...patch });
    await flushPromises();

    expect(detail.savedField.value).toBe(field);
  });

  it('移る前に始めた状態の保存が移った後に完了しても、savedField を立てない', async () => {
    const taskId = ref(TASK_SEQ_KEY);
    mountHost(taskId);
    await flushPromises();

    detail.onStatusChange('status-done');
    await flushPromises();
    const resolveFirst = putControl.resolve!;
    taskId.value = OTHER_TASK_SEQ_KEY;
    await flushPromises();
    resolveFirst({ ...baseTask, status_id: 'status-done' });
    await flushPromises();

    expect(detail.savedField.value).toBeNull();
  });

  it('別のタスクへ移ったら、前のタスクの savedField を消す', async () => {
    const taskId = ref(TASK_SEQ_KEY);
    mountHost(taskId);
    await flushPromises();

    detail.onSaveTitle('新しいタイトル');
    await flushPromises();
    putControl.resolve!({ ...baseTask, title: '新しいタイトル' });
    await flushPromises();
    expect(detail.savedField.value).toBe('title');

    taskId.value = 'ENG-2';
    await flushPromises();
    expect(detail.savedField.value).toBeNull();
  });

  it('移る前に始めた保存が移った後に完了しても、移った先のタスクに savedField を立てない', async () => {
    const taskId = ref(TASK_SEQ_KEY);
    mountHost(taskId);
    await flushPromises();

    detail.onSaveTitle('新しいタイトル');
    await flushPromises();
    taskId.value = 'ENG-2';
    await flushPromises();
    putControl.resolve!({ ...baseTask, title: '新しいタイトル' });
    await flushPromises();

    expect(detail.savedField.value).toBeNull();
    // 保存そのものは移る前のタスクのキャッシュへ反映される
    expect(queryClient.getQueryData(taskQueryKey)).toMatchObject({ title: '新しいタイトル' });
  });

  it('取得の途中で別のタスクへ移ったら、前のタスクの取得を中断する', async () => {
    taskGetControl.hold = true;
    const taskId = ref(TASK_SEQ_KEY);
    mountHost(taskId);
    await flushPromises();
    expect(taskGetControl.signals).toHaveLength(1);
    expect(taskGetControl.signals[0].aborted).toBe(false);

    taskId.value = OTHER_TASK_SEQ_KEY;
    await flushPromises();

    expect(taskGetControl.signals[0].aborted).toBe(true);
  });

  it('楽観更新のあと別のタスクへ移ると、displayTask と進行中フラグに前のタスクの値が残らない', async () => {
    const taskId = ref(TASK_SEQ_KEY);
    mountHost(taskId);
    await flushPromises();

    detail.onSaveTitle('新しいタイトル');
    detail.onPriorityChange('High');
    await flushPromises();
    expect(detail.displayTask.value).toMatchObject({ title: '新しいタイトル', priority: 'High' });
    expect(detail.fieldUpdating.value.title).toBe(true);
    expect(detail.priorityUpdating.value).toBe(true);

    taskId.value = OTHER_TASK_SEQ_KEY;
    await flushPromises();

    expect(detail.displayTask.value).toMatchObject({
      seq_key: OTHER_TASK_SEQ_KEY,
      title: otherTask.title,
      priority: otherTask.priority,
    });
    expect(detail.fieldUpdating.value.title).toBe(false);
    expect(detail.priorityUpdating.value).toBe(false);
  });

  it('同じステータスのタスクへ移っても、前のタスクで選んだステータスを残さない', async () => {
    const taskId = ref(TASK_SEQ_KEY);
    mountHost(taskId);
    await flushPromises();
    // 移動先がキャッシュ済みだと status_id は変化せず、status_id の監視だけでは戻らない
    queryClient.setQueryData(otherTaskQueryKey, otherTask);

    detail.onStatusChange('status-2');
    await flushPromises();
    expect(detail.selectedStatusId.value).toBe('status-2');

    taskId.value = OTHER_TASK_SEQ_KEY;
    await flushPromises();

    expect(detail.selectedStatusId.value).toBe(otherTask.status_id);
  });

  it('移る前に始めた保存が移った後に完了しても、移った先のステータスを書き換えない', async () => {
    const taskId = ref(TASK_SEQ_KEY);
    mountHost(taskId);
    await flushPromises();

    detail.onStatusChange('status-2');
    await flushPromises();
    taskId.value = OTHER_TASK_SEQ_KEY;
    await flushPromises();
    putControl.resolve!({ ...baseTask, status_id: 'status-2' });
    await flushPromises();

    expect(detail.selectedStatusId.value).toBe(otherTask.status_id);
    expect(detail.displayTask.value?.status_id).toBe(otherTask.status_id);
    // 保存そのものは移る前のタスクのキャッシュへ反映される
    expect(queryClient.getQueryData(taskQueryKey)).toMatchObject({ status_id: 'status-2' });
  });

  it('移る前に始めた保存が移った後に失敗しても、移った先にエラーを出さない', async () => {
    const taskId = ref(TASK_SEQ_KEY);
    mountHost(taskId);
    await flushPromises();

    detail.onSaveTitle('新しいタイトル');
    await flushPromises();
    taskId.value = OTHER_TASK_SEQ_KEY;
    await flushPromises();
    putControl.fail!(500);
    await flushPromises();

    expect(detail.fieldErrors.value.title).toBeUndefined();
  });

  it('移った先の保存が先に完了しても、移る前のタスクの保存をキャッシュへ反映する', async () => {
    const taskId = ref(TASK_SEQ_KEY);
    mountHost(taskId);
    await flushPromises();

    detail.onSaveTitle('前のタスクの新タイトル');
    await flushPromises();
    const resolveFirst = putControl.resolve!;
    taskId.value = OTHER_TASK_SEQ_KEY;
    await flushPromises();

    detail.onSaveTitle('移った先の新タイトル');
    await flushPromises();
    putControl.resolve!({ ...otherTask, title: '移った先の新タイトル' });
    await flushPromises();
    resolveFirst({ ...baseTask, title: '前のタスクの新タイトル' });
    await flushPromises();

    expect(queryClient.getQueryData(taskQueryKey)).toMatchObject({
      title: '前のタスクの新タイトル',
    });
    expect(queryClient.getQueryData(otherTaskQueryKey)).toMatchObject({
      title: '移った先の新タイトル',
    });
  });

  it('同じタスクの新しい保存が先に完了していれば、移った後に届いた古い保存でキャッシュを巻き戻さない', async () => {
    const taskId = ref(TASK_SEQ_KEY);
    mountHost(taskId);
    await flushPromises();

    detail.onSaveTitle('1 回目');
    await flushPromises();
    const resolveFirst = putControl.resolve!;
    detail.onSaveTitle('2 回目');
    await flushPromises();
    putControl.resolve!({ ...baseTask, title: '2 回目' });
    await flushPromises();

    taskId.value = OTHER_TASK_SEQ_KEY;
    await flushPromises();
    resolveFirst({ ...baseTask, title: '1 回目' });
    await flushPromises();

    expect(queryClient.getQueryData(taskQueryKey)).toMatchObject({ title: '2 回目' });
  });

  it('保存に失敗したら savedField は立てず、エラーを出す', async () => {
    mountHost();
    await flushPromises();

    detail.onSaveTitle('新しいタイトル');
    await flushPromises();
    putControl.fail!(500);
    await flushPromises();

    expect(detail.savedField.value).toBeNull();
    expect(detail.fieldErrors.value.title).toBe('更新に失敗しました');
  });

  it('ラベル更新の楽観値を名前順、同名時は ID 順に並べる', async () => {
    const alpha1 = {
      id: '00000000-0000-0000-0000-000000000001',
      name: 'alpha',
      description: '',
      color: '#111111',
      icon_url: null,
      project_id: PROJECT_ID,
    };
    const alpha2 = { ...alpha1, id: '00000000-0000-0000-0000-000000000002' };
    const beta = {
      ...alpha1,
      id: '00000000-0000-0000-0000-000000000003',
      name: 'beta',
    };
    labelsControl.data = [beta, alpha2, alpha1];
    mountHost();
    await vi.waitFor(() => {
      expect(detail.projectLabels.value).toEqual([beta, alpha2, alpha1]);
    });

    detail.onSaveLabels([beta.id, alpha2.id, alpha1.id]);
    await vi.waitFor(() => {
      expect(detail.displayTask.value?.labels).toEqual([alpha1, alpha2, beta]);
    });

    putControl.resolve!({ ...baseTask, labels: [alpha1, alpha2, beta] });
    await flushPromises();
  });

  it('ラベル一覧が古くて欠けていても、既にタスクに付いているラベルは楽観値に残す', async () => {
    const kept = {
      id: '00000000-0000-0000-0000-000000000001',
      name: 'kept',
      description: '',
      color: '#111111',
      icon_url: null,
      project_id: PROJECT_ID,
    };
    const added = { ...kept, id: '00000000-0000-0000-0000-000000000002', name: 'added' };

    // タスクには kept が付いているが、独立キャッシュのラベル一覧は古くて kept を含まない。
    // 楽観値を一覧だけから作ると、kept が無関係に一瞬消えて見える
    baseTask.labels = [kept];
    labelsControl.data = [added];
    mountHost();
    await vi.waitFor(() => {
      expect(detail.projectLabels.value).toEqual([added]);
    });

    detail.onSaveLabels([kept.id, added.id]);
    await vi.waitFor(() => {
      expect(detail.displayTask.value?.labels).toEqual([added, kept]);
    });

    putControl.resolve!({ ...baseTask, labels: [added, kept] });
    await flushPromises();
  });

  it('ラベル名の並びはコードポイント順（サーバの Rust 側と一致し、UTF-16 順にしない）', async () => {
    const base = {
      description: '',
      color: '#111111',
      icon_url: null,
      project_id: PROJECT_ID,
    };
    // U+1F41B（補助面、UTF-16 ではサロゲートペア 0xD83D…）と U+FF8A（BMP 後方）。
    // UTF-16 コードユニット順だと 🐛bug が先、コードポイント順だと ﾊﾞｸﾞ が先になる
    const emoji = { ...base, id: '00000000-0000-0000-0000-000000000001', name: '🐛bug' };
    const halfKana = { ...base, id: '00000000-0000-0000-0000-000000000002', name: 'ﾊﾞｸﾞ' };
    labelsControl.data = [emoji, halfKana];
    mountHost();
    await vi.waitFor(() => {
      expect(detail.projectLabels.value).toEqual([emoji, halfKana]);
    });

    detail.onSaveLabels([emoji.id, halfKana.id]);
    await vi.waitFor(() => {
      expect(detail.displayTask.value?.labels).toEqual([halfKana, emoji]);
    });

    putControl.resolve!({ ...baseTask, labels: [halfKana, emoji] });
    await flushPromises();
  });

  it('ラベル保存が 400 で失敗したら楽観値を巻き戻し、タスクとラベル一覧を再取得する', async () => {
    const bug = {
      id: '00000000-0000-0000-0000-000000000001',
      name: 'bug',
      description: '',
      color: '#111111',
      icon_url: null,
      project_id: PROJECT_ID,
    };
    labelsControl.data = [bug];
    mountHost();
    await flushPromises();
    const labelsQueryKey = [
      'get',
      '/v1/tenants/{tenant_id}/projects/{project_id}/labels',
      { params: { path: { tenant_id: TENANT_ID, project_id: PROJECT_ID } } },
    ] as const;
    expect(queryClient.getQueryState(labelsQueryKey)).toBeDefined();

    detail.onSaveLabels([bug.id]);
    await flushPromises();
    expect(detail.displayTask.value?.labels).toEqual([bug]);
    const taskUpdates = queryClient.getQueryState(taskQueryKey)!.dataUpdateCount;
    const labelsUpdates = queryClient.getQueryState(labelsQueryKey)!.dataUpdateCount;

    putControl.fail!(400);
    await flushPromises();

    expect(detail.displayTask.value?.labels).toEqual([]);
    expect(detail.labelsError.value).toBe('ラベルの更新に失敗しました');
    // invalidate による再取得が完走していること（observer があるので即 refetch される）
    expect(queryClient.getQueryState(taskQueryKey)!.dataUpdateCount).toBeGreaterThan(taskUpdates);
    expect(queryClient.getQueryState(labelsQueryKey)!.dataUpdateCount).toBeGreaterThan(
      labelsUpdates,
    );
  });

  it('優先度の更新が 400 で失敗したら楽観値を巻き戻し、エラーを立てる', async () => {
    mountHost();
    await flushPromises();

    detail.onPriorityChange('High');
    await flushPromises();
    // 飛行中は楽観値が出ていて、二度目の選択を止めるフラグが立っている
    expect(detail.displayTask.value?.priority).toBe('High');
    expect(detail.priorityUpdating.value).toBe(true);

    putControl.fail!(400);
    await flushPromises();

    // 巻き戻さないと、失敗したのに変わったように見えたまま残る
    expect(detail.displayTask.value?.priority).toBe('Medium');
    expect(detail.priorityError.value).toBe('優先度の更新に失敗しました');
    expect(detail.priorityUpdating.value).toBe(false);
  });

  describe('親タスクの変更', () => {
    function relationsKey(id: string) {
      return [
        'get',
        TASK_RELATIONS_PATH,
        { params: { path: { tenant_id: TENANT_ID, project_id: PROJECT_ID, id } } },
      ] as const;
    }

    it('親の設定が確定したら savedField が parent_task_id になる', async () => {
      mountHost();
      await flushPromises();

      detail.onChangeParent('parent-new');
      await flushPromises();
      baseTask.parent_task_id = 'parent-new';
      putControl.resolve!({ ...baseTask });
      await flushPromises();

      expect(detail.savedField.value).toBe('parent_task_id');
    });

    it('親が無いタスクへの設定は parent_task_id を送り、確定まで楽観値と進行中フラグを出す', async () => {
      mountHost();
      await flushPromises();

      detail.onChangeParent('parent-new');
      await flushPromises();

      expect(await putControl.body).toEqual({ parent_task_id: 'parent-new' });
      expect(detail.displayTask.value?.parent_task_id).toBe('parent-new');
      expect(detail.parentUpdating.value).toBe(true);

      baseTask.parent_task_id = 'parent-new';
      putControl.resolve!({ ...baseTask });
      await flushPromises();

      expect(detail.parentUpdating.value).toBe(false);
      expect(detail.displayTask.value?.parent_task_id).toBe('parent-new');
      expect(detail.parentError.value).toBeNull();
    });

    it('親の変更は新しい parent_task_id を送り、元と新しい親の関連・一覧・本体を取り直す', async () => {
      baseTask.parent_task_id = 'parent-old';
      mountHost();
      await flushPromises();
      seedListAndSearchCaches();
      const oldParentDetailKey = [
        'get',
        GET_TASK_PATH,
        { params: { path: { tenant_id: TENANT_ID, project_id: PROJECT_ID, id: 'ENG-9' } } },
      ] as const;
      const parentSubtasksKey = [...listQueryKey, 'subtasks'] as const;
      queryClient.setQueryData(relationsKey('parent-old'), { parent: null, subtasks: [] });
      queryClient.setQueryData(relationsKey('parent-new'), { parent: null, subtasks: [] });
      queryClient.setQueryData(oldParentDetailKey, { ...otherTask });
      queryClient.setQueryData(parentSubtasksKey, []);
      const taskUpdates = queryClient.getQueryState(taskQueryKey)!.dataUpdateCount;

      detail.onChangeParent('parent-new');
      await flushPromises();
      expect(await putControl.body).toEqual({ parent_task_id: 'parent-new' });

      baseTask.parent_task_id = 'parent-new';
      putControl.resolve!({ ...baseTask });
      await flushPromises();

      expect(queryClient.getQueryState(relationsKey('parent-old'))?.isInvalidated).toBe(true);
      expect(queryClient.getQueryState(relationsKey('parent-new'))?.isInvalidated).toBe(true);
      expect(queryClient.getQueryState(parentSubtasksKey)?.isInvalidated).toBe(true);
      expect(queryClient.getQueryState(oldParentDetailKey)?.isInvalidated).toBe(true);
      expect(queryClient.getQueryState(listQueryKey)?.isInvalidated).toBe(true);
      expect(queryClient.getQueryState(searchQueryKey)?.isInvalidated).toBe(true);
      // 開いているタスク本体は observer があるので invalidate がそのまま再取得になる
      // （応答の書き込みと再取得で 2 回以上進む）
      expect(queryClient.getQueryState(taskQueryKey)!.dataUpdateCount).toBeGreaterThan(
        taskUpdates + 1,
      );
    });

    it('説明の保存は 1 字も削らない（字下げでリストの入れ子が変わるため）', async () => {
      mountHost();
      await flushPromises();
      const indented = '   - [x] a\n   - [ ] b\n';

      detail.onSaveDescription(indented);
      await flushPromises();
      expect(await putControl.body).toEqual({ description: indented });
    });

    it('前後に空白のある説明を、同じ文字列で保存しても送らない', async () => {
      baseTask.description = '  字下げ\n';
      mountHost();
      await flushPromises();
      putControl.body = undefined;

      detail.onSaveDescription('  字下げ\n');
      await flushPromises();
      expect(putControl.body).toBeUndefined();
    });

    it('同じ説明の保存は、Issue へ反映できなかったタスクでも送らない', async () => {
      queryClient.setQueryData(
        [
          'get',
          '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/forge',
          { tenantId: TENANT_ID, projectId: PROJECT_ID, taskId: TASK_SEQ_KEY },
        ],
        { issue: { push_failed_at: '2026-10-02T00:00:00Z' } },
      );
      mountHost();
      await flushPromises();
      putControl.body = undefined;

      detail.onSaveDescription(null);
      await flushPromises();
      expect(putControl.body).toBeUndefined();
    });

    it('親以外の保存ではタスク本体を取り直さない', async () => {
      mountHost();
      await flushPromises();
      const taskUpdates = queryClient.getQueryState(taskQueryKey)!.dataUpdateCount;

      detail.onSaveTitle('新しいタイトル');
      await flushPromises();
      putControl.resolve!({ ...baseTask, title: '新しいタイトル' });
      await flushPromises();

      expect(queryClient.getQueryState(taskQueryKey)!.dataUpdateCount).toBe(taskUpdates + 1);
    });

    it('親の解除は clear_parent_task_id: true を送る', async () => {
      baseTask.parent_task_id = 'parent-old';
      mountHost();
      await flushPromises();

      detail.onChangeParent(null);
      await flushPromises();

      expect(await putControl.body).toEqual({ clear_parent_task_id: true });
      expect(detail.displayTask.value?.parent_task_id).toBeNull();

      baseTask.parent_task_id = null;
      putControl.resolve!({ ...baseTask });
      await flushPromises();
      expect(detail.displayTask.value?.parent_task_id).toBeNull();
    });

    it('今と同じ親を選んでも、親が無いタスクを解除しても送らない', async () => {
      mountHost();
      await flushPromises();
      detail.onChangeParent(null);
      await flushPromises();
      expect(putControl.body).toBeUndefined();
      expect(detail.parentUpdating.value).toBe(false);
    });

    it.each([
      [409, 'conflict', '自分自身や子孫のタスクは親にできません'],
      // 並行する更新と重なってやり直しを使い切った 409 は、循環と言わない
      [
        409,
        'ほかの更新と重なりました。もう一度お試しください',
        'ほかの更新と重なりました。もう一度お試しください',
      ],
      [404, 'not-found', 'タスクが見つかりません。削除された可能性があります'],
      [500, 'internal-error', '親タスクの更新に失敗しました'],
    ])('%i（%s）で拒まれたら親を巻き戻し、理由を出す', async (status, body, message) => {
      baseTask.parent_task_id = 'parent-old';
      mountHost();
      await flushPromises();

      detail.onChangeParent('descendant');
      await flushPromises();
      expect(detail.displayTask.value?.parent_task_id).toBe('descendant');

      putControl.fail!(status, body);
      await flushPromises();

      expect(detail.displayTask.value?.parent_task_id).toBe('parent-old');
      expect(detail.parentError.value).toBe(message);
      expect(detail.parentUpdating.value).toBe(false);
    });

    it('次の変更を始めたら前のエラーを消す', async () => {
      mountHost();
      await flushPromises();
      detail.onChangeParent('descendant');
      await flushPromises();
      putControl.fail!(409);
      await flushPromises();
      expect(detail.parentError.value).not.toBeNull();

      detail.onChangeParent('parent-new');
      await flushPromises();
      expect(detail.parentError.value).toBeNull();
    });

    it('別のタスクへ移ったら、前のタスクの親のエラーを残さない', async () => {
      const taskId = ref(TASK_SEQ_KEY);
      mountHost(taskId);
      await flushPromises();
      detail.onChangeParent('descendant');
      await flushPromises();
      putControl.fail!(409);
      await flushPromises();
      expect(detail.parentError.value).not.toBeNull();

      taskId.value = OTHER_TASK_SEQ_KEY;
      await flushPromises();
      expect(detail.parentError.value).toBeNull();
    });
  });

  it.each<[string, () => void, () => unknown]>([
    ['ステータス', () => detail.onStatusChange('status-2'), () => detail.statusError.value],
    ['優先度', () => detail.onPriorityChange('High'), () => detail.priorityError.value],
    ['ラベル', () => detail.onSaveLabels(['label-1']), () => detail.labelsError.value],
    [
      'タイトル',
      () => detail.onSaveTitle('新しいタイトル'),
      () => detail.fieldErrors.value.title ?? null,
    ],
  ])('%sの保存に失敗してから別のタスクへ移ったら、エラーを残さない', async (_, save, error) => {
    const taskId = ref(TASK_SEQ_KEY);
    mountHost(taskId);
    await flushPromises();
    save();
    await flushPromises();
    putControl.fail!(500);
    await flushPromises();
    expect(error()).not.toBeNull();

    taskId.value = OTHER_TASK_SEQ_KEY;
    await flushPromises();
    expect(error()).toBeNull();
  });

  describe('別のテナントの同じ表示 ID のタスクへ移ったとき', () => {
    it('前のタスクの保存と削除のエラー・楽観更新を残さない', async () => {
      const tenant = ref('acme');
      mountHost(TASK_SEQ_KEY, tenant);
      await flushPromises();
      detail.onPriorityChange('High');
      await flushPromises();
      putControl.fail!(500);
      writeControl.rejectDelete = true;
      detail.confirmDelete();
      await flushPromises();
      detail.onSaveTitle('保存中のタイトル');
      await flushPromises();
      expect(detail.priorityError.value).not.toBeNull();
      expect(detail.deleteError.value).not.toBeNull();
      expect(detail.fieldUpdating.value.title).toBe(true);

      tenant.value = 'other';
      await flushPromises();
      expect(detail.priorityError.value).toBeNull();
      expect(detail.deleteError.value).toBeNull();
      expect(detail.fieldUpdating.value.title).toBe(false);
      expect(detail.displayTask.value?.title).toBe(baseTask.title);
    });

    it('移った先の保存が先に完了しても、移る前のタスクの保存をキャッシュへ反映する', async () => {
      const tenant = ref('acme');
      mountHost(TASK_SEQ_KEY, tenant);
      await flushPromises();
      detail.onSaveTitle('前のタスクの新タイトル');
      await flushPromises();
      const resolveFirst = putControl.resolve!;

      tenant.value = 'other';
      await flushPromises();
      detail.onSaveTitle('移った先の新タイトル');
      await flushPromises();
      putControl.resolve!({ ...baseTask, title: '移った先の新タイトル' });
      await flushPromises();
      resolveFirst({ ...baseTask, title: '前のタスクの新タイトル' });
      await flushPromises();

      expect(queryClient.getQueryData(taskQueryKey)).toMatchObject({
        title: '前のタスクの新タイトル',
      });
    });
  });

  // 担当者全員の完了が必要なタスクを、未完了の担当者が残るまま完了へ移すと backend が 409 で止める
  it.each([
    [409, 'assignees-not-done', '担当者全員が完了にするまで完了へ移せません'],
    // 409 でも理由が違えば担当者の文言にしない
    [409, 'other-conflict', 'ステータスの更新に失敗しました'],
    [500, 'invalid', 'ステータスの更新に失敗しました'],
  ])(
    'ステータス変更が %i（%s）で拒まれたら巻き戻し、理由に合う文言を出す',
    async (status, reason, message) => {
      mountHost();
      await flushPromises();

      detail.onStatusChange('status-done');
      await flushPromises();
      putControl.fail!(status, reason);
      await flushPromises();

      expect(detail.statusError.value).toBe(message);
      expect(detail.selectedStatusId.value).toBe(baseTask.status_id);
    },
  );

  // 完了から戻すと backend が担当者ごとの完了を全員分消す。詳細のキャッシュに写さないと
  // 「全員完了」が残り、完了へ戻す操作が 409 になる
  it('完了から戻したら、応答の担当者の完了状態をキャッシュへ写す', async () => {
    const done = (userId: string) => ({
      user_id: userId,
      role: 'assignee',
      completed_at: '2026-07-01T00:00:00Z',
    });
    const pending = (userId: string) => ({ user_id: userId, role: 'assignee', completed_at: null });
    mountHost();
    await flushPromises();
    queryClient.setQueryData(taskQueryKey, {
      ...baseTask,
      status_id: 'status-done',
      completed_at: '2026-07-01T00:00:00Z',
      require_all_assignees_done: true,
      assignees: [done('user-a'), done('user-b')],
    });

    detail.onStatusChange('status-1');
    await flushPromises();
    putControl.resolve!({
      ...baseTask,
      status_id: 'status-1',
      completed_at: null,
      require_all_assignees_done: true,
      assignees: [pending('user-a'), pending('user-b')],
    });
    await flushPromises();

    expect(queryClient.getQueryData(taskQueryKey)).toMatchObject({
      status_id: 'status-1',
      completed_at: null,
      assignees: [pending('user-a'), pending('user-b')],
    });
  });

  it('削除成功時に検索キャッシュとカレンダーの予定が invalidate され、詳細キャッシュは除去される', async () => {
    mountHost();
    await flushPromises();
    seedListAndSearchCaches();

    detail.confirmDelete();
    await flushPromises();

    expect(queryClient.getQueryState(taskQueryKey)).toBeUndefined();
    expect(queryClient.getQueryState(listQueryKey)?.isInvalidated).toBe(true);
    expect(queryClient.getQueryState(searchQueryKey)?.isInvalidated).toBe(true);
    expect(queryClient.getQueryState(scheduleQueryKey)?.isInvalidated).toBe(true);
    expect(queryClient.getQueryState(myTasksQueryKey)?.isInvalidated).toBe(true);
    expect(onAfterDelete).toHaveBeenCalledWith('/acme/projects/ENG/tasks');
  });

  describe('変更の ID（SSE の合図との照合）', () => {
    const otherProjectList = [
      'get',
      LIST_TASKS_PATH,
      { params: { path: { tenant_id: TENANT_ID, project_id: 'project-2' } } },
    ] as const;

    it('ステータスの変更に ID を付け、古い revision の成功でも一覧を取り直して覆う', async () => {
      mountHost();
      await flushPromises();
      detail.onStatusChange('status-2');
      await flushPromises();
      const resolveFirst = putControl.resolve!;
      detail.onStatusChange('status-3');
      await flushPromises();
      putControl.resolve!({ ...baseTask, status_id: 'status-3' });
      await flushPromises();
      queryClient.setQueryData(listQueryKey, { tasks: [] });
      queryClient.setQueryData(otherProjectList, { tasks: [] });

      resolveFirst({ ...baseTask, status_id: 'status-2' });
      await flushPromises();

      expect(queryClient.getQueryState(listQueryKey)?.isInvalidated).toBe(true);
      // 送った先のプロジェクトの一覧だけを取り直す
      expect(queryClient.getQueryState(otherProjectList)?.isInvalidated).toBe(false);
      const [first] = writeControl.ids;
      const covers = coveredBy(first.id!, PROJECT_ID) as MutationCovers;
      expect(covers(listQueryKey)).toBe(true);
      expect(covers(searchQueryKey)).toBe(true);
      // 他のタスクの詳細（依存の相手など）は合図で取り直す
      expect(covers(otherTaskQueryKey)).toBe(false);
    });

    it('ステータス以外の更新と、失敗したステータスの変更は ID で覆わない', async () => {
      mountHost();
      await flushPromises();
      detail.onSaveTitle('新しいタイトル');
      await flushPromises();
      putControl.resolve!({ ...baseTask, title: '新しいタイトル' });
      await flushPromises();
      detail.onStatusChange('status-2');
      await flushPromises();
      putControl.fail!(409, 'conflict');
      await flushPromises();

      expect(writeControl.ids[0].id).toBeNull();
      expect(coveredBy(writeControl.ids[1].id!, PROJECT_ID)).toBeNull();
    });

    it('削除は ID を付け、消したタスクの詳細と一覧を覆い、他のタスクの詳細は覆わない', async () => {
      mountHost();
      await flushPromises();
      detail.confirmDelete();
      await flushPromises();

      const covers = coveredBy(writeControl.ids[0].id!, PROJECT_ID) as MutationCovers;
      expect(covers(listQueryKey)).toBe(true);
      expect(covers(taskQueryKey)).toBe(true);
      expect(covers(otherTaskQueryKey)).toBe(false);
    });

    it('削除の応答までに別のタスクへ移っても、要求したタスクの詳細だけを捨てる', async () => {
      const taskId = ref(TASK_SEQ_KEY);
      mountHost(taskId);
      await flushPromises();
      writeControl.holdDelete = true;
      detail.confirmDelete();
      await flushPromises();
      taskId.value = OTHER_TASK_SEQ_KEY;
      await flushPromises();
      expect(queryClient.getQueryData(otherTaskQueryKey)).toBeDefined();

      writeControl.releaseDelete!();
      await flushPromises();

      expect(queryClient.getQueryState(taskQueryKey)).toBeUndefined();
      expect(queryClient.getQueryData(otherTaskQueryKey)).toBeDefined();
      // 移った先の画面を閉じたり、一覧へ飛ばしたりしない
      expect(onAfterDelete).not.toHaveBeenCalled();

      taskId.value = TASK_SEQ_KEY;
      await flushPromises();
      expect(detail.deleteError.value).toBeNull();
    });

    it('削除の後の処理が例外を投げても、削除の失敗として出さない', async () => {
      mountHost();
      await flushPromises();
      // 後の処理の例外は握り潰さず、未処理の拒否として出る
      const unhandled = vi.fn();
      const listeners = process.listeners('unhandledRejection');
      process.removeAllListeners('unhandledRejection');
      process.on('unhandledRejection', unhandled);
      try {
        onAfterDelete.mockImplementation(() => {
          throw new Error('移動に失敗');
        });
        detail.confirmDelete();
        await flushPromises();
        expect(onAfterDelete).toHaveBeenCalledTimes(1);
        expect(detail.deleteError.value).toBeNull();
        await vi.waitFor(() => expect(unhandled).toHaveBeenCalledTimes(1));
      } finally {
        process.removeAllListeners('unhandledRejection');
        for (const listener of listeners) process.on('unhandledRejection', listener);
      }
    });

    it('通信の失敗では、一覧の取り直しを待たずに失敗を出す', async () => {
      mountHost();
      await flushPromises();
      vi.spyOn(queryClient, 'invalidateQueries').mockReturnValue(new Promise(() => {}));
      writeControl.networkDown = true;
      detail.confirmDelete();
      await flushPromises();
      expect(queryClient.invalidateQueries).toHaveBeenCalled();
      expect(detail.deleteError.value).toBe('タスクの削除に失敗しました');
    });

    it('画面を閉じた後に削除が失敗しても、同じタスクを開き直すと出す', async () => {
      const host = mountHost();
      await flushPromises();
      writeControl.holdDelete = true;
      writeControl.rejectDelete = true;
      detail.confirmDelete();
      await flushPromises();
      host.unmount();
      writeControl.releaseDelete!();
      await flushPromises();

      mountHost(OTHER_TASK_SEQ_KEY);
      await flushPromises();
      expect(detail.deleteError.value).toBeNull();
      mountHost();
      await flushPromises();
      expect(detail.deleteError.value).toBe('タスクの削除に失敗しました');
    });

    it('閉じた削除の失敗は、移って戻っても出さない', async () => {
      const taskId = ref(TASK_SEQ_KEY);
      mountHost(taskId);
      await flushPromises();
      writeControl.rejectDelete = true;
      detail.confirmDelete();
      await flushPromises();
      detail.dismissDeleteError();
      expect(detail.deleteError.value).toBeNull();

      for (const id of [OTHER_TASK_SEQ_KEY, TASK_SEQ_KEY]) {
        taskId.value = id;
        await flushPromises();
      }
      expect(detail.deleteError.value).toBeNull();
    });

    it('失敗の後でもう一度削除すると、応答を待つ間は失敗を出さず、成功すれば今までどおり終わる', async () => {
      mountHost();
      await flushPromises();
      writeControl.rejectDelete = true;
      detail.confirmDelete();
      await flushPromises();
      expect(detail.deleteError.value).toBe('タスクの削除に失敗しました');

      writeControl.rejectDelete = false;
      writeControl.holdDelete = true;
      detail.confirmDelete();
      await flushPromises();
      expect(detail.deleteError.value).toBeNull();
      expect(onAfterDelete).not.toHaveBeenCalled();
      writeControl.releaseDelete!();
      await flushPromises();
      expect(detail.deleteError.value).toBeNull();
      expect(onAfterDelete).toHaveBeenCalledTimes(1);
    });

    it('削除に失敗してから別のタスクへ移ったら移った先には出さず、戻るとまた出す', async () => {
      const taskId = ref(TASK_SEQ_KEY);
      mountHost(taskId);
      await flushPromises();
      writeControl.rejectDelete = true;
      detail.confirmDelete();
      await flushPromises();
      expect(detail.deleteError.value).toBe('タスクの削除に失敗しました');

      taskId.value = OTHER_TASK_SEQ_KEY;
      await flushPromises();
      expect(detail.deleteError.value).toBeNull();

      taskId.value = TASK_SEQ_KEY;
      await flushPromises();
      expect(detail.deleteError.value).toBe('タスクの削除に失敗しました');
    });

    it('移った先で削除の失敗が届いても、元のタスクへ戻ると出す', async () => {
      const taskId = ref(TASK_SEQ_KEY);
      mountHost(taskId);
      await flushPromises();
      writeControl.holdDelete = true;
      writeControl.rejectDelete = true;
      detail.confirmDelete();
      await flushPromises();
      taskId.value = OTHER_TASK_SEQ_KEY;
      await flushPromises();
      writeControl.releaseDelete!();
      await flushPromises();
      expect(detail.deleteError.value).toBeNull();

      taskId.value = TASK_SEQ_KEY;
      await flushPromises();
      expect(detail.deleteError.value).toBe('タスクの削除に失敗しました');
    });

    it('表示制限の変更の応答待ちに移ると、移った先には処理中も失敗も出さず、戻ると失敗を出す', async () => {
      const taskId = ref(TASK_SEQ_KEY);
      mountHost(taskId);
      await flushPromises();
      writeControl.holdVisibility = true;
      writeControl.visibilityStatus = 500;
      const sending = detail.setTaskVisibility(true);
      await flushPromises();
      expect(detail.visibilityPending.value).toBe(true);

      taskId.value = OTHER_TASK_SEQ_KEY;
      await flushPromises();
      expect(detail.visibilityPending.value).toBe(false);
      writeControl.releaseVisibility!();
      await expect(sending).resolves.toBe(false);
      await flushPromises();
      expect(detail.visibilityError.value).toBeNull();

      taskId.value = TASK_SEQ_KEY;
      await flushPromises();
      expect(detail.visibilityError.value).toBe('表示制限を変更できませんでした。');
      detail.dismissVisibilityError();
      expect(detail.visibilityError.value).toBeNull();
    });

    it('表示制限の変更の 403 は、変えられる人を明記する', async () => {
      mountHost();
      await flushPromises();
      writeControl.visibilityStatus = 403;
      await expect(detail.setTaskVisibility(true)).resolves.toBe(false);
      expect(detail.visibilityError.value).toBe(
        '表示制限を変えられるのは作成者とプロジェクトの Admin 以上だけです。',
      );
      writeControl.visibilityStatus = undefined;
      await expect(detail.setTaskVisibility(true)).resolves.toBe(true);
      expect(detail.visibilityError.value).toBeNull();
    });

    it.each([
      ['移った先のタスク', [OTHER_TASK_SEQ_KEY], null],
      ['戻ってきた元のタスク', [OTHER_TASK_SEQ_KEY, TASK_SEQ_KEY], 'タスクの削除に失敗しました'],
    ])('移った後に削除が失敗したとき、%sでの deleteError', async (_, moves, expected) => {
      const taskId = ref(TASK_SEQ_KEY);
      mountHost(taskId);
      await flushPromises();
      writeControl.holdDelete = true;
      writeControl.rejectDelete = true;
      detail.confirmDelete();
      await flushPromises();
      for (const id of moves) {
        taskId.value = id;
        await flushPromises();
      }

      writeControl.releaseDelete!();
      await flushPromises();
      expect(detail.deleteError.value).toBe(expected);
    });

    it('削除の応答を待つ間に移ると、移った先では deletePending にせず、戻れば削除中のまま', async () => {
      const tenant = ref('acme');
      const taskId = ref(TASK_SEQ_KEY);
      mountHost(taskId, tenant);
      await flushPromises();
      writeControl.holdDelete = true;
      detail.confirmDelete();
      await flushPromises();
      expect(detail.deletePending.value).toBe(true);

      taskId.value = OTHER_TASK_SEQ_KEY;
      await flushPromises();
      expect(detail.deletePending.value).toBe(false);
      taskId.value = TASK_SEQ_KEY;
      tenant.value = 'other';
      await flushPromises();
      expect(detail.deletePending.value).toBe(false);

      tenant.value = 'acme';
      await flushPromises();
      expect(detail.deletePending.value).toBe(true);
      writeControl.releaseDelete!();
      await flushPromises();
      expect(detail.deletePending.value).toBe(false);
    });

    it('移る前の削除が後から成功しても、移った先の削除のエラーを消さない', async () => {
      const taskId = ref(TASK_SEQ_KEY);
      mountHost(taskId);
      await flushPromises();
      writeControl.holdDelete = true;
      detail.confirmDelete();
      await flushPromises();
      const releaseFirst = writeControl.releaseDelete!;
      taskId.value = OTHER_TASK_SEQ_KEY;
      await flushPromises();
      writeControl.holdDelete = false;
      // 移った先の DELETE はモックが 404 で拒む
      detail.confirmDelete();
      await flushPromises();
      expect(detail.deleteError.value).toBe('タスクの削除に失敗しました');

      releaseFirst();
      await flushPromises();
      expect(detail.deleteError.value).toBe('タスクの削除に失敗しました');
    });
  });

  describe('ガントの期間なしの数', () => {
    function seedUnscheduled() {
      queryClient.setQueryData(unscheduledQueryKey, { total: 0, tasks: [], members: [] });
    }

    it('日付を入れると期間なしの数を取り直す（期間なしから出る）', async () => {
      mountHost();
      await flushPromises();
      seedUnscheduled();

      detail.onSavePlannedStartOn('2026-11-20');
      await flushPromises();
      putControl.resolve!({ ...baseTask, planned_start_on: '2026-11-20' });
      await flushPromises();

      expect(queryClient.getQueryState(unscheduledQueryKey)?.isInvalidated).toBe(true);
    });

    it('最後の日付を消すと期間なしの数を取り直す（期間なしに入る）', async () => {
      const dated = baseTask as { soft_deadline: string | null };
      dated.soft_deadline = '2026-11-20T00:00:00Z';
      try {
        mountHost();
        await flushPromises();
        seedUnscheduled();

        detail.onSaveSoftDeadline(null);
        await flushPromises();
        putControl.resolve!({ ...baseTask, soft_deadline: null });
        await flushPromises();

        expect(await putControl.body).toEqual({ clear_soft_deadline: true });
        expect(queryClient.getQueryState(unscheduledQueryKey)?.isInvalidated).toBe(true);
      } finally {
        dated.soft_deadline = null;
      }
    });

    it('更新と削除で、ガントの依存の矢印（予定の関係）も取り直す', async () => {
      const relationsKey = [
        'get',
        '/v1/tenants/{tenant_id}/schedule/relations',
        { params: { path: { tenant_id: TENANT_ID }, query: { from: '2026-11-02' } } },
      ] as const;
      mountHost();
      await flushPromises();
      queryClient.setQueryData(relationsKey, { relations: [], truncated: false });

      detail.onSaveTitle('新しいタイトル');
      await flushPromises();
      putControl.resolve!({ ...baseTask, title: '新しいタイトル' });
      await flushPromises();
      expect(queryClient.getQueryState(relationsKey)?.isInvalidated).toBe(true);

      queryClient.setQueryData(relationsKey, { relations: [], truncated: false });
      detail.confirmDelete();
      await flushPromises();
      expect(queryClient.getQueryState(relationsKey)?.isInvalidated).toBe(true);
    });

    it('削除すると期間なしの数を取り直す', async () => {
      mountHost();
      await flushPromises();
      seedUnscheduled();

      detail.confirmDelete();
      await flushPromises();

      expect(queryClient.getQueryState(unscheduledQueryKey)?.isInvalidated).toBe(true);
    });
  });
  describe('見ていない間に届いた保存の失敗', () => {
    function mountOperations() {
      let operations!: ReturnType<typeof useOperationStates>;
      mount(
        defineComponent({
          setup() {
            operations = useOperationStates();
            return () => null;
          },
        }),
        { global: { plugins: [[VueQueryPlugin, { queryClient }]] } },
      );
      return operations;
    }
    const titleFailure = { field: 'title', message: 'タイトルの更新に失敗しました' };

    it('移った先で届いた失敗は移った先に出さず、元のタスクへ戻ると帯に出す', async () => {
      const taskId = ref(TASK_SEQ_KEY);
      mountHost(taskId);
      await flushPromises();

      detail.onSaveTitle('新しいタイトル');
      await flushPromises();
      taskId.value = OTHER_TASK_SEQ_KEY;
      await flushPromises();
      putControl.fail!(500);
      await flushPromises();
      expect(detail.saveFailures.value).toEqual([]);

      taskId.value = TASK_SEQ_KEY;
      await flushPromises();
      expect(detail.saveFailures.value).toEqual([titleFailure]);
      // 欄の横には出さない（楽観更新は移ったときに捨てている）
      expect(detail.fieldErrors.value.title).toBeUndefined();
    });

    it('画面を閉じた後に届いた失敗は、同じタスクを開き直すと帯に出す', async () => {
      const host = mountHost();
      await flushPromises();
      detail.onSaveTitle('新しいタイトル');
      await flushPromises();
      host.unmount();
      putControl.fail!(500);
      await flushPromises();

      mountHost();
      await flushPromises();
      expect(detail.saveFailures.value).toEqual([titleFailure]);
    });

    it('作り直した画面の保存は、前の画面の応答待ちと同じ欄でも置き場で重ならず、失敗が残る', async () => {
      const first = mountHost();
      await flushPromises();
      detail.onSaveTitle('前の画面の保存');
      await flushPromises();
      first.unmount();

      // 前の画面の保存が応答待ちのまま、作り直した画面で同じ欄を保存する
      const second = mountHost();
      await flushPromises();
      detail.onSaveTitle('作り直した画面の保存');
      await flushPromises();
      second.unmount();
      putControl.fail!(500);
      await flushPromises();

      mountHost();
      await flushPromises();
      expect(detail.saveFailures.value).toEqual([titleFailure]);
    });

    it('ステータスの保存が担当者の未完了で拒まれたら、帯にもその理由を出す', async () => {
      const taskId = ref(TASK_SEQ_KEY);
      mountHost(taskId);
      await flushPromises();

      detail.onStatusChange('status-done');
      await flushPromises();
      taskId.value = OTHER_TASK_SEQ_KEY;
      await flushPromises();
      putControl.fail!(409, 'assignees-not-done');
      await flushPromises();

      taskId.value = TASK_SEQ_KEY;
      await flushPromises();
      expect(detail.saveFailures.value).toEqual([
        { field: 'status_id', message: '担当者全員が完了にするまで完了へ移せません' },
      ]);
    });

    it('見ている間の失敗は欄の横に出し、帯には出さず、置き場にも残さない', async () => {
      const operations = mountOperations();
      mountHost();
      await flushPromises();

      detail.onSaveTitle('新しいタイトル');
      await flushPromises();
      putControl.fail!(500);
      await flushPromises();

      expect(detail.fieldErrors.value.title).toBe('更新に失敗しました');
      expect(detail.saveFailures.value).toEqual([]);
      expect(operations.failures(`${TENANT_ID}/`)).toEqual([]);
    });

    it('見ていない間に成功した保存は帯に出さない', async () => {
      const taskId = ref(TASK_SEQ_KEY);
      mountHost(taskId);
      await flushPromises();

      detail.onSaveTitle('新しいタイトル');
      await flushPromises();
      taskId.value = OTHER_TASK_SEQ_KEY;
      await flushPromises();
      putControl.resolve!({ ...baseTask, title: '新しいタイトル' });
      await flushPromises();

      taskId.value = TASK_SEQ_KEY;
      await flushPromises();
      expect(detail.saveFailures.value).toEqual([]);
    });

    /** タイトルと優先度の保存を、見ていない間に失敗させて戻る */
    async function failTitleAndPriorityUnseen() {
      const taskId = ref(TASK_SEQ_KEY);
      mountHost(taskId);
      await flushPromises();
      detail.onSaveTitle('新しいタイトル');
      await flushPromises();
      const failTitle = putControl.fail!;
      detail.onPriorityChange('High');
      await flushPromises();
      const failPriority = putControl.fail!;
      taskId.value = OTHER_TASK_SEQ_KEY;
      await flushPromises();
      failTitle(500);
      failPriority(500);
      await flushPromises();
      taskId.value = TASK_SEQ_KEY;
      await flushPromises();
    }
    const priorityFailure = { field: 'priority', message: '優先度の更新に失敗しました' };

    it('帯は欄ごとに閉じられ、ほかの欄の失敗は残る', async () => {
      await failTitleAndPriorityUnseen();
      expect(detail.saveFailures.value).toEqual([titleFailure, priorityFailure]);

      detail.dismissSaveFailure('title');
      expect(detail.saveFailures.value).toEqual([priorityFailure]);
    });

    it('同じ欄を保存し直すと、その欄の失敗だけが消える', async () => {
      await failTitleAndPriorityUnseen();

      detail.onSaveTitle('もう一度');
      await flushPromises();
      expect(detail.saveFailures.value).toEqual([priorityFailure]);
    });

    it.each([
      ['応答待ち', false],
      ['成功した後', true],
    ])(
      '同じ欄のより新しい保存が%sなら、古い保存の遅れた失敗は帯に出さない',
      async (_label, newerDone) => {
        const taskId = ref(TASK_SEQ_KEY);
        mountHost(taskId);
        await flushPromises();
        detail.onSaveTitle('1 回目');
        await flushPromises();
        const failFirst = putControl.fail!;
        detail.onSaveTitle('2 回目');
        await flushPromises();
        const resolveSecond = putControl.resolve!;
        if (newerDone) {
          resolveSecond({ ...baseTask, title: '2 回目' });
          await flushPromises();
        }

        taskId.value = OTHER_TASK_SEQ_KEY;
        await flushPromises();
        // 応答の順が逆になる。古い保存の失敗が、新しい保存より後に届く
        failFirst(500);
        await flushPromises();
        if (!newerDone) {
          resolveSecond({ ...baseTask, title: '2 回目' });
          await flushPromises();
        }

        taskId.value = TASK_SEQ_KEY;
        await flushPromises();
        expect(detail.saveFailures.value).toEqual([]);
      },
    );

    it('テナントの切り替えで捨てた後に届いた失敗は、帯に出さない', async () => {
      const operations = mountOperations();
      const taskId = ref(TASK_SEQ_KEY);
      mountHost(taskId);
      await flushPromises();

      detail.onSaveTitle('新しいタイトル');
      await flushPromises();
      taskId.value = OTHER_TASK_SEQ_KEY;
      await flushPromises();
      operations.discard(`${TENANT_ID}/`);
      putControl.fail!(500);
      await flushPromises();

      taskId.value = TASK_SEQ_KEY;
      await flushPromises();
      expect(detail.saveFailures.value).toEqual([]);
    });
  });
});

describe('useTaskDetail の種別', () => {
  const bug = {
    id: '00000000-0000-0000-0000-0000000000b1',
    project_id: PROJECT_ID,
    name: 'バグ',
    color: '#ef4444',
    position: 1,
  };
  const feature = { ...bug, id: '00000000-0000-0000-0000-0000000000b2', name: '機能', position: 2 };

  let queryClient: QueryClient;
  let detail: ReturnType<typeof useTaskDetail>;

  function mountHost() {
    const Host = defineComponent({
      setup() {
        detail = useTaskDetail({
          tenantDisplayId: 'acme',
          projectKey: 'ENG',
          taskId: TASK_SEQ_KEY,
        });
        return () => null;
      },
    });
    return mount(Host, { global: { plugins: [[VueQueryPlugin, { queryClient }]] } });
  }

  beforeEach(() => {
    queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
    });
    putControl.resolve = undefined;
    putControl.body = undefined;
    labelsControl.mode = 'success';
    labelsControl.data = [];
    typesControl.data = [bug, feature];
    baseTask.labels = [];
    baseTask.parent_task_id = null;
    baseTask.description = null;
    delete (baseTask as Record<string, unknown>).task_type;
  });

  it('種別の候補を projectTaskTypes に出す。取得前は undefined', async () => {
    mountHost();
    expect(detail.projectTaskTypes.value).toBeUndefined();
    await flushPromises();

    expect(detail.projectTaskTypes.value).toEqual([bug, feature]);
  });

  it('種別を選ぶと PUT に task_type_id を送り、楽観表示してから応答で確定する', async () => {
    mountHost();
    await flushPromises();

    detail.onTaskTypeChange(bug.id);
    await flushPromises();

    await expect(putControl.body).resolves.toEqual({ task_type_id: bug.id });
    expect(detail.displayTask.value?.task_type).toEqual(bug);
    expect(detail.taskTypeUpdating.value).toBe(true);

    putControl.resolve!({ ...baseTask, task_type: bug, updated_at: '2026-07-21T00:00:00Z' });
    await flushPromises();

    expect(detail.taskTypeUpdating.value).toBe(false);
    expect(detail.taskTypeError.value).toBeNull();
    expect(detail.savedField.value).toBe('task_type');
    expect(queryClient.getQueryData(taskQueryKey)).toMatchObject({ task_type: bug });
  });

  it('null を選ぶと clear_task_type_id を送り、種別を外す', async () => {
    (baseTask as Record<string, unknown>).task_type = bug;
    mountHost();
    await flushPromises();

    detail.onTaskTypeChange(null);
    await flushPromises();

    await expect(putControl.body).resolves.toEqual({ clear_task_type_id: true });
    expect(detail.displayTask.value?.task_type).toBeNull();

    putControl.resolve!({ ...baseTask, task_type: null });
    await flushPromises();
    expect(queryClient.getQueryData(taskQueryKey)).toMatchObject({ task_type: null });
  });

  it('種別が無いタスクに「種別なし」を選んでも送らない', async () => {
    mountHost();
    await flushPromises();

    detail.onTaskTypeChange(null);
    await flushPromises();

    expect(putControl.body).toBeUndefined();
    expect(detail.taskTypeUpdating.value).toBe(false);
  });

  it('今と同じ種別を選んでも送らない', async () => {
    (baseTask as Record<string, unknown>).task_type = bug;
    mountHost();
    await flushPromises();

    detail.onTaskTypeChange(bug.id);
    await flushPromises();

    expect(putControl.body).toBeUndefined();
    expect(detail.taskTypeUpdating.value).toBe(false);
  });

  it('保存に失敗したら元に戻し、理由を出して、タスクと候補を取り直す', async () => {
    (baseTask as Record<string, unknown>).task_type = bug;
    mountHost();
    await flushPromises();
    const invalidate = vi.spyOn(queryClient, 'invalidateQueries');

    detail.onTaskTypeChange(feature.id);
    await flushPromises();
    expect(detail.displayTask.value?.task_type).toEqual(feature);

    putControl.fail!(404, 'not-found');
    await flushPromises();

    expect(detail.displayTask.value?.task_type).toEqual(bug);
    expect(detail.taskTypeError.value).toBe('種別の更新に失敗しました');
    expect(detail.taskTypeUpdating.value).toBe(false);
    expect(detail.savedField.value).toBeNull();
    const keys = invalidate.mock.calls.map(([filter]) =>
      JSON.stringify((filter as { queryKey?: unknown } | undefined)?.queryKey),
    );
    expect(keys.some((key) => key?.includes('/task-types'))).toBe(true);
    expect(keys.some((key) => key?.includes(`/tasks/{id}`))).toBe(true);
  });

  it('次の保存を始めると前の失敗の表示を消す', async () => {
    mountHost();
    await flushPromises();

    detail.onTaskTypeChange(bug.id);
    await flushPromises();
    putControl.fail!(500, 'boom');
    await flushPromises();
    expect(detail.taskTypeError.value).toBe('種別の更新に失敗しました');

    detail.onTaskTypeChange(feature.id);
    await flushPromises();
    expect(detail.taskTypeError.value).toBeNull();
  });
});
