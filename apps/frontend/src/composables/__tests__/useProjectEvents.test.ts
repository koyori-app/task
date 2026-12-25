import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { defineComponent, nextTick, ref, type Ref } from 'vue';
import { flushPromises, mount } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';

import { ACTIVITIES_PATH } from '@/composables/useTaskActivities';
import type { ProjectUuid, TenantUuid } from '@/lib/api-ids';
import { TASK_SEARCH_PATH } from '@/lib/api-vue-query';
import { SCHEDULE_PATH, SCHEDULE_RELATIONS_PATH } from '@/lib/calendar/schedule';
import { UNSCHEDULED_PATH } from '@/lib/gantt/unscheduled';
import { resetMutationIds, trackMutation } from '@/lib/task-mutation-ids';
import { useProjectEvents } from '../useProjectEvents';
import { FORGE_PATH } from '../useTaskForge';

class MockEventSource {
  static readonly CLOSED = 2;
  static instances: MockEventSource[] = [];

  readyState = 1;
  close = vi.fn();
  private listeners = new Map<string, Array<(event?: { data: string }) => void>>();

  constructor(
    readonly url: string,
    readonly init: EventSourceInit,
  ) {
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

const TENANT = 'tenant-1' as TenantUuid;
const PROJECT = 'project-1' as ProjectUuid;

function latestSource() {
  return MockEventSource.instances.at(-1)!;
}

const LIST = '/v1/tenants/{tenant_id}/projects/{project_id}/tasks';
const GET_TASK = `${LIST}/{id}`;
const path = { tenant_id: TENANT, project_id: PROJECT };
const KEYS = {
  list: ['get', LIST, { params: { path } }],
  task: ['get', GET_TASK, { params: { path: { ...path, id: 'task-1' } } }],
  otherProject: ['get', LIST, { params: { path: { ...path, project_id: 'project-2' } } }],
  otherTenant: ['get', LIST, { params: { path: { ...path, tenant_id: 'tenant-2' } } }],
  // テナント横断の予定。プロジェクトで絞っていないものと、絞った中にこのプロジェクトがあるもの
  schedule: ['get', SCHEDULE_PATH, { params: { path: { tenant_id: TENANT } } }],
  scheduleOfProject: [
    'get',
    SCHEDULE_PATH,
    { params: { path: { tenant_id: TENANT }, query: { project_id: [PROJECT, 'project-2'] } } },
  ],
  scheduleOfOther: [
    'get',
    SCHEDULE_PATH,
    { params: { path: { tenant_id: TENANT }, query: { project_id: 'project-2' } } },
  ],
} as const;
type KeyName = keyof typeof KEYS;
const IN_SCOPE: KeyName[] = ['list', 'task', 'schedule', 'scheduleOfProject'];

function mountComposable(projectId: Ref<ProjectUuid | null> = ref(PROJECT)) {
  const queryClient = new QueryClient();
  const invalidate = vi.spyOn(queryClient, 'invalidateQueries');
  const wrapper = mount(
    defineComponent({
      setup() {
        useProjectEvents(TENANT, projectId);
        return () => null;
      },
    }),
    { global: { plugins: [[VueQueryPlugin, { queryClient }]] } },
  );
  const invalidatedPaths = () =>
    invalidate.mock.calls.map(([filters]) => (filters as { queryKey: unknown[] }).queryKey[1]);
  /** キャッシュに入れる（いまの時刻で取ったことにする） */
  const seed = (...names: KeyName[]) => {
    for (const name of names) queryClient.setQueryData([...KEYS[name]], { tasks: [] });
  };
  const seedAll = () => seed(...(Object.keys(KEYS) as KeyName[]));
  /** 取り直しの印が付いたキー */
  const invalidated = () =>
    (Object.keys(KEYS) as KeyName[]).filter(
      (name) => queryClient.getQueryState([...KEYS[name]])?.isInvalidated,
    );
  /** 印を消す（同じデータを取り直したことにする） */
  const refetched = () => {
    vi.advanceTimersByTime(1);
    seedAll();
  };
  return { wrapper, invalidate, invalidatedPaths, seed, seedAll, invalidated, refetched };
}

describe('useProjectEvents', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    resetMutationIds();
    MockEventSource.instances = [];
    vi.stubGlobal('EventSource', MockEventSource);
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it('プロジェクトの events へ Cookie 付きで接続する', () => {
    mountComposable();

    expect(MockEventSource.instances).toHaveLength(1);
    expect(latestSource().url).toBe(`/api/v1/tenants/${TENANT}/projects/${PROJECT}/events`);
    expect(latestSource().init).toEqual({ withCredentials: true });
  });

  it('プロジェクトが未解決の間は接続せず、解決したら接続し、変われば張り直す', async () => {
    const projectId = ref<ProjectUuid | null>(null);
    mountComposable(projectId);
    expect(MockEventSource.instances).toHaveLength(0);

    projectId.value = PROJECT;
    await nextTick();
    expect(MockEventSource.instances).toHaveLength(1);
    const first = latestSource();

    projectId.value = 'project-2' as ProjectUuid;
    await nextTick();
    expect(first.close).toHaveBeenCalledOnce();
    expect(MockEventSource.instances).toHaveLength(2);
    expect(latestSource().url).toContain('/projects/project-2/events');
  });

  it('tasks イベントで対象のキーを無効化する', () => {
    const { invalidatedPaths } = mountComposable();

    latestSource().emit('tasks');
    vi.advanceTimersByTime(300);

    expect(invalidatedPaths()).toEqual(
      expect.arrayContaining([
        '/v1/tenants/{tenant_id}/projects/{project_id}/tasks',
        '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}',
        '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/relations',
        '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/comments',
        '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/attachments',
        TASK_SEARCH_PATH,
        SCHEDULE_PATH,
        // ガントの期間なしの数。予定の key では前方一致しないので別に落とす
        UNSCHEDULED_PATH,
        // ガントの依存の矢印。他人が関係を足し外しした時も取り直す
        SCHEDULE_RELATIONS_PATH,
        ACTIVITIES_PATH,
        // 取り込み元の反映待ち・反映できなかった表示
        FORGE_PATH,
      ]),
    );
  });

  it('300ms 以内の連続イベントは 1 回にまとめ、間を空けた次のイベントは別に扱う', () => {
    const { invalidate } = mountComposable();

    latestSource().emit('tasks');
    vi.advanceTimersByTime(299);
    latestSource().emit('tasks');
    expect(invalidate).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    const callsPerInvalidation = invalidate.mock.calls.length;
    expect(callsPerInvalidation).toBeGreaterThan(0);

    vi.advanceTimersByTime(1000);
    expect(invalidate).toHaveBeenCalledTimes(callsPerInvalidation);

    latestSource().emit('tasks');
    vi.advanceTimersByTime(300);
    expect(invalidate).toHaveBeenCalledTimes(callsPerInvalidation * 2);
  });

  it('他の人の合図では、このテナント・プロジェクトのキーだけを取り直す', () => {
    const { seedAll, invalidated } = mountComposable();
    seedAll();

    latestSource().emit('tasks', { kind: 'tasks_changed' });
    vi.advanceTimersByTime(300);

    expect(invalidated()).toEqual(IN_SCOPE);
  });

  it.each([
    ['旧い payload', undefined],
    ['壊れた payload', 'not-json'],
    ['別のタブの ID', { kind: 'tasks_changed', mutation_id: 'other-tab' }],
  ])('%s は他の人の合図として扱う', (_label, data) => {
    const { seedAll, invalidated } = mountComposable();
    seedAll();

    latestSource().emit('tasks', data);
    vi.advanceTimersByTime(300);

    expect(invalidated()).toEqual(IN_SCOPE);
  });

  describe('open', () => {
    it('最初の open では、接続中に取ったキャッシュも含めて全部取り直す', () => {
      const queryClient = new QueryClient();
      queryClient.setQueryData([...KEYS.list], { tasks: [] });
      vi.advanceTimersByTime(10);
      mount(
        defineComponent({
          setup() {
            useProjectEvents(TENANT, PROJECT);
            return () => null;
          },
        }),
        { global: { plugins: [[VueQueryPlugin, { queryClient }]] } },
      );
      // 接続を始めた後、購読の成立より前に取り終えた（その後の他の人の変更を持たない）キャッシュ
      vi.advanceTimersByTime(10);
      queryClient.setQueryData([...KEYS.task], { tasks: [] });

      latestSource().emit('open');
      vi.advanceTimersByTime(300);

      expect(queryClient.getQueryState([...KEYS.list])?.isInvalidated).toBe(true);
      expect(queryClient.getQueryState([...KEYS.task])?.isInvalidated).toBe(true);
    });

    it('ブラウザの再接続の open では、新しいキャッシュも全部取り直す', () => {
      const { invalidated, refetched } = mountComposable();
      latestSource().emit('open');
      vi.advanceTimersByTime(300);
      refetched();

      latestSource().emit('error');
      latestSource().emit('open');
      vi.advanceTimersByTime(300);

      expect(invalidated()).toEqual(IN_SCOPE);
    });

    it('閉じたあとの開き直し（30 秒後）の open も再接続として全部取り直す', () => {
      const { invalidated, refetched } = mountComposable();
      const first = latestSource();
      first.emit('open');
      vi.advanceTimersByTime(300);
      refetched();

      first.readyState = MockEventSource.CLOSED;
      first.emit('error');
      vi.advanceTimersByTime(30_000);
      expect(MockEventSource.instances).toHaveLength(2);
      latestSource().emit('open');
      vi.advanceTimersByTime(300);

      expect(invalidated()).toEqual(IN_SCOPE);
    });

    it('プロジェクトを変えたら、新しいプロジェクトのキーを取り直す', async () => {
      const projectId = ref<ProjectUuid | null>(PROJECT);
      const { seed, invalidated } = mountComposable(projectId);
      latestSource().emit('open');
      vi.advanceTimersByTime(300);

      projectId.value = 'project-2' as ProjectUuid;
      await nextTick();
      vi.advanceTimersByTime(1);
      seed('list', 'otherProject');
      latestSource().emit('open');
      vi.advanceTimersByTime(300);

      expect(invalidated()).toEqual(['otherProject']);
    });
  });

  describe('自分の変更の合図', () => {
    // 自分の取り直しが一覧だけを覆う変更
    const coversList = (key: readonly unknown[]) => key[1] === LIST;

    function sendMutation(projectId: string = PROJECT) {
      const mutation = trackMutation(projectId, coversList);
      const id = mutation.next()['X-Task-Mutation-Id'];
      return { mutation, id };
    }

    it('応答の後に届いた合図は、自分が取り直したキーを飛ばす', () => {
      const { seedAll, invalidated } = mountComposable();
      seedAll();
      const { mutation, id } = sendMutation();
      mutation.done();

      latestSource().emit('tasks', { kind: 'tasks_changed', mutation_id: id });
      vi.advanceTimersByTime(300);

      expect(invalidated()).toEqual(['task', 'schedule', 'scheduleOfProject']);
    });

    it('応答より先に届いた合図は、応答の処理まで待ってから飛ばす', async () => {
      const { seedAll, invalidated } = mountComposable();
      seedAll();
      const { mutation, id } = sendMutation();

      latestSource().emit('tasks', { kind: 'tasks_changed', mutation_id: id });
      vi.advanceTimersByTime(1000);
      expect(invalidated()).toEqual([]);

      mutation.done();
      await flushPromises();
      vi.advanceTimersByTime(300);
      expect(invalidated()).toEqual(['task', 'schedule', 'scheduleOfProject']);
    });

    it('待っている間に要求が失敗したら、全部取り直す', async () => {
      const { seedAll, invalidated } = mountComposable();
      seedAll();
      const { mutation, id } = sendMutation();

      latestSource().emit('tasks', { kind: 'tasks_changed', mutation_id: id });
      mutation.fail();
      await flushPromises();
      vi.advanceTimersByTime(300);

      expect(invalidated()).toEqual(IN_SCOPE);
    });

    it('応答が期限（30 秒）までに来なければ、全部取り直す', async () => {
      const { seedAll, invalidated } = mountComposable();
      seedAll();
      sendMutation();
      const { id } = sendMutation();

      latestSource().emit('tasks', { kind: 'tasks_changed', mutation_id: id });
      vi.advanceTimersByTime(29_999);
      await flushPromises();
      expect(invalidated()).toEqual([]);
      vi.advanceTimersByTime(1);
      await flushPromises();
      vi.advanceTimersByTime(300);

      expect(invalidated()).toEqual(IN_SCOPE);
    });

    it('同じまとめの中に他の人の合図があれば、それを消さずに全部取り直す', () => {
      const { seedAll, invalidated } = mountComposable();
      seedAll();
      const { mutation, id } = sendMutation();
      mutation.done();

      latestSource().emit('tasks', { kind: 'tasks_changed', mutation_id: id });
      latestSource().emit('tasks', { kind: 'tasks_changed' });
      latestSource().emit('tasks', { kind: 'tasks_changed', mutation_id: id });
      vi.advanceTimersByTime(300);

      expect(invalidated()).toEqual(IN_SCOPE);
    });

    it('別のプロジェクトで記録した ID は自分の変更として扱わない', () => {
      const { seedAll, invalidated } = mountComposable();
      seedAll();
      const { mutation, id } = sendMutation('project-2');
      mutation.done();

      latestSource().emit('tasks', { kind: 'tasks_changed', mutation_id: id });
      vi.advanceTimersByTime(300);

      expect(invalidated()).toEqual(IN_SCOPE);
    });

    it('待っている間にプロジェクトを変えたら、前のプロジェクトの合図は捨てる', async () => {
      const projectId = ref<ProjectUuid | null>(PROJECT);
      const { seedAll, invalidate } = mountComposable(projectId);
      seedAll();
      const { mutation, id } = sendMutation();
      latestSource().emit('tasks', { kind: 'tasks_changed', mutation_id: id });

      projectId.value = 'project-2' as ProjectUuid;
      await nextTick();
      mutation.fail();
      await flushPromises();
      vi.advanceTimersByTime(300);

      expect(invalidate).not.toHaveBeenCalled();
    });
  });

  it('ブラウザが再接続を諦めたら 30 秒後に開き直し、open で無効化する', () => {
    const { invalidate } = mountComposable();
    const first = latestSource();

    first.readyState = MockEventSource.CLOSED;
    first.emit('error');
    vi.advanceTimersByTime(29_999);
    expect(MockEventSource.instances).toHaveLength(1);
    vi.advanceTimersByTime(1);
    expect(MockEventSource.instances).toHaveLength(2);

    latestSource().emit('open');
    vi.advanceTimersByTime(300);
    expect(invalidate).toHaveBeenCalled();
  });

  it('スコープ破棄で close し、保留中の無効化と開き直しも止める', () => {
    const { wrapper, invalidate } = mountComposable();
    const source = latestSource();

    source.emit('tasks');
    source.readyState = MockEventSource.CLOSED;
    source.emit('error');
    wrapper.unmount();
    vi.advanceTimersByTime(60_000);

    expect(source.close).toHaveBeenCalledOnce();
    expect(invalidate).not.toHaveBeenCalled();
    expect(MockEventSource.instances).toHaveLength(1);
  });
});
