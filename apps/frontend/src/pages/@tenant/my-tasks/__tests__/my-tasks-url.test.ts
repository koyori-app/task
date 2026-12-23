import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { reactive } from 'vue';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';

const { navigate, GET, pageContext } = vi.hoisted(() => ({
  navigate: vi.fn(),
  GET: vi.fn(),
  pageContext: {
    value: null as null | {
      routeParams: Record<string, string>;
      urlParsed: { search: Record<string, string> };
    },
  },
}));
vi.mock('vike/client/router', () => ({ navigate }));
vi.mock('vike-vue/usePageContext', () => ({ usePageContext: () => pageContext.value }));
// useResolvedTenantId は本物を使う。テナント一覧が届くまで tenantId は null で、届いて ID になる
// （再読み込み・共有リンクで開いたときと同じ順）
vi.mock('@/lib/api-vue-query', async () => ({
  fetchClient: { GET },
  ...(await import('@/composables/__tests__/tenants-query-mock')).tenantsQueryMock(GET),
}));

import Page from '../+Page.vue';

enableAutoUnmount(afterEach);
beforeEach(() => {
  pageContext.value = reactive({ routeParams: { tenant: 'acme' }, urlParsed: { search: {} } });
});
afterEach(() => {
  GET.mockReset();
  navigate.mockClear();
  vi.restoreAllMocks();
  window.history.replaceState(null, '', '/');
});

function task(n: number) {
  return {
    id: `t-${n}`,
    seq_id: n,
    title: `タスク${n}`,
    project: { id: 'p-1', key: 'ENG', name: 'Engineering', is_personal: false },
    status: { id: 's-1', name: 'Todo', color: '#888', is_done_state: false },
    priority: 'Medium',
    soft_deadline: null,
    hard_deadline: null,
  };
}

/** `total` 件あるものとして、要求の limit / offset どおりに返す */
function respondWith(total: number) {
  GET.mockImplementation(
    async (path: string, { params }: { params: { query: Record<string, unknown> } }) => {
      if (path === '/v1/tenants') return { data: [{ id: 'tenant-id', display_id: 'acme' }] };
      // backend と同じく 1 回の limit は 200 までに切る
      const limit = Math.min(Number(params.query.limit), 200);
      const offset = Number(params.query.offset);
      const tasks = Array.from({ length: Math.max(0, Math.min(limit, total - offset)) }, (_, i) =>
        task(offset + i + 1),
      );
      return { data: { tasks, total } };
    },
  );
}

function mountPage(search: Record<string, string> = {}) {
  pageContext.value!.urlParsed.search = search;
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return mount(Page, { global: { plugins: [[VueQueryPlugin, { queryClient }]] } });
}

const queries = () =>
  GET.mock.calls
    .filter(([path]) => path === '/v1/tenants/{tenant_id}/users/me/tasks')
    .map(([, { params }]) => params.query as Record<string, unknown>);
const tab = (wrapper: ReturnType<typeof mountPage>, label: string) =>
  wrapper.findAll('button').find((b) => b.text() === label)!;
const urlParams = () => new URL(window.location.href).searchParams;

describe('My Tasks のタブと件数を URL に持つ（TASK-474）', () => {
  it('?tab=week で開くと今週のタブで取得する', async () => {
    respondWith(1);
    const wrapper = mountPage({ tab: 'week' });
    await flushPromises();
    expect(queries()[0]).toMatchObject({ filter: 'week', limit: 50, offset: 0 });
    expect(tab(wrapper, '今週').attributes('aria-pressed')).toBe('true');
    expect(tab(wrapper, '今日').attributes('aria-pressed')).toBe('false');
  });

  it('タブを押すと URL に tab が載り、今日へ戻すと消える。履歴は積まない', async () => {
    respondWith(1);
    const pushState = vi.spyOn(window.history, 'pushState');
    const wrapper = mountPage();
    await flushPromises();
    await tab(wrapper, '期限超過').trigger('click');
    await flushPromises();
    expect(urlParams().get('tab')).toBe('overdue');
    expect(queries().at(-1)).toMatchObject({ filter: 'overdue', offset: 0 });

    await tab(wrapper, '今日').trigger('click');
    await flushPromises();
    expect(urlParams().has('tab')).toBe(false);
    expect(pushState).not.toHaveBeenCalled();
  });

  it('?shown=100 で開くと 100 件を 1 回で取り、「もっと見る」は続きから取って shown を増やす', async () => {
    respondWith(300);
    const wrapper = mountPage({ shown: '100' });
    await flushPromises();
    expect(queries()[0]).toMatchObject({ limit: 100, offset: 0 });
    expect(wrapper.findAll('a').length).toBe(100);

    await tab(wrapper, 'もっと見る').trigger('click');
    await flushPromises();
    expect(queries().at(-1)).toMatchObject({ limit: 150, offset: 0 });
    expect(wrapper.findAll('a').length).toBe(150);
    expect(urlParams().get('shown')).toBe('150');
  });

  it('一覧のキャッシュを invalidate すると表示中の件数分を先頭から取り直す', async () => {
    respondWith(300);
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    pageContext.value!.urlParsed.search = { shown: '100' };
    const wrapper = mount(Page, { global: { plugins: [[VueQueryPlugin, { queryClient }]] } });
    await flushPromises();
    await tab(wrapper, 'もっと見る').trigger('click');
    await flushPromises();
    const before = queries().length;

    await queryClient.invalidateQueries({
      queryKey: ['get', '/v1/tenants/{tenant_id}/users/me/tasks'],
    });
    await flushPromises();

    expect(queries().slice(before)).toEqual([expect.objectContaining({ limit: 150, offset: 0 })]);
    expect(wrapper.findAll('a').length).toBe(150);
  });

  it('200 件を超えても「もっと見る」で続きを読み、invalidate で表示中の件数を全部取り直す', async () => {
    respondWith(300);
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    pageContext.value!.urlParsed.search = { shown: '200' };
    const wrapper = mount(Page, { global: { plugins: [[VueQueryPlugin, { queryClient }]] } });
    await flushPromises();
    expect(wrapper.findAll('a').length).toBe(200);

    await tab(wrapper, 'もっと見る').trigger('click');
    await flushPromises();
    expect(wrapper.findAll('a').length).toBe(250);
    expect(wrapper.text()).toContain('タスク250');
    expect(queries().slice(-2)).toEqual([
      expect.objectContaining({ limit: 200, offset: 0 }),
      expect.objectContaining({ limit: 50, offset: 200 }),
    ]);
    expect(urlParams().get('shown')).toBe('250');

    const before = queries().length;
    await queryClient.invalidateQueries({
      queryKey: ['get', '/v1/tenants/{tenant_id}/users/me/tasks'],
    });
    await flushPromises();
    expect(queries().slice(before)).toEqual([
      expect.objectContaining({ limit: 200, offset: 0 }),
      expect.objectContaining({ limit: 50, offset: 200 }),
    ]);
    expect(wrapper.findAll('a').length).toBe(250);
  });

  it('200 件を超える件数は URL から復元する', async () => {
    respondWith(300);
    const wrapper = mountPage({ shown: '250' });
    await flushPromises();

    expect(queries()).toEqual([
      expect.objectContaining({ limit: 200, offset: 0 }),
      expect.objectContaining({ limit: 50, offset: 200 }),
    ]);
    expect(wrapper.findAll('a').length).toBe(250);
    expect(wrapper.text()).toContain('タスク250');
  });

  it('テナント一覧が後から届いても（再読み込み・共有リンク）?shown= を 50 件に戻さない', async () => {
    respondWith(300);
    window.history.replaceState(null, '', '/acme/my-tasks?tab=week&shown=150');
    const wrapper = mountPage({ tab: 'week', shown: '150' });
    // マウントの時点ではテナントは未解決で、タスクはまだ取らない
    expect(queries()).toEqual([]);
    await flushPromises();

    expect(queries()).toEqual([expect.objectContaining({ filter: 'week', limit: 150, offset: 0 })]);
    expect(wrapper.findAll('a').length).toBe(150);
    expect(urlParams().get('tab')).toBe('week');
    expect(urlParams().get('shown')).toBe('150');
  });

  it('今日が 0 件なら今日用の文言を出し、「すべて」が 0 件なら割り当て 0 件と出す', async () => {
    respondWith(0);
    const wrapper = mountPage();
    await flushPromises();
    expect(wrapper.text()).toContain('今日が期限の未完了タスクはありません');
    expect(wrapper.text()).not.toContain('割り当てられたタスクは0件です');

    await tab(wrapper, 'すべて').trigger('click');
    await flushPromises();
    expect(wrapper.text()).toContain('割り当てられたタスクは0件です');
  });

  it('同じページへの遷移で URL の tab が消えると今日へ戻る', async () => {
    respondWith(1);
    const wrapper = mountPage({ tab: 'week' });
    await flushPromises();
    pageContext.value!.urlParsed = { search: {} };
    await flushPromises();
    expect(tab(wrapper, '今日').attributes('aria-pressed')).toBe('true');
    expect(queries().at(-1)).toMatchObject({ filter: 'today', limit: 50, offset: 0 });
  });
});

describe('My Tasks の行の期限と優先度は共通の表示を使う（TASK-823）', () => {
  function taskWith(overrides: Record<string, unknown>) {
    return { ...task(1), ...overrides };
  }

  function respondWithTasks(tasks: unknown[]) {
    GET.mockImplementation(async (path: string) => {
      if (path === '/v1/tenants') return { data: [{ id: 'tenant-id', display_id: 'acme' }] };
      return { data: { tasks, total: tasks.length } };
    });
  }

  // 日付の境界や夏時間で期待値が変わらないよう、時刻を固定する
  const NOW = new Date(2026, 5, 15, 12, 0, 0).getTime();
  const daysAgo = (days: number) => new Date(NOW - days * 86400000).toISOString();

  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(NOW);
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it('個人 Inbox・プロジェクト両方の行で優先度のラベルとアイコンを出す', async () => {
    respondWithTasks([
      taskWith({
        id: 'personal',
        project: { id: 'p-personal', key: 'MY', name: 'My', is_personal: true },
        priority: 'High',
      }),
      taskWith({ id: 'project', priority: 'Medium' }),
    ]);
    const wrapper = mountPage();
    await flushPromises();

    const priorities = wrapper.findAll('[data-testid="task-priority"]');
    expect(priorities.map((node) => node.text())).toEqual(['優先度高', '優先度中']);
    for (const node of priorities) {
      expect(node.find('svg').exists()).toBe(true);
      expect(node.classes()).toEqual(expect.arrayContaining(['w-16', 'shrink-0']));
      expect(node.find('span.truncate').exists()).toBe(true);
    }
  });

  it('期限と優先度の欄は行をまたいで位置が揃う固定幅を持つ', async () => {
    respondWithTasks([
      taskWith({
        id: 'personal',
        project: { id: 'p-personal', key: 'MY', name: 'My', is_personal: true },
        soft_deadline: daysAgo(1),
        priority: 'High',
      }),
      taskWith({ id: 'project', soft_deadline: null, priority: 'Low' }),
    ]);
    const wrapper = mountPage();
    await flushPromises();

    const deadlines = wrapper.findAll('[data-testid="task-deadline"]');
    expect(deadlines).toHaveLength(2);
    for (const node of deadlines) {
      expect(node.classes()).toEqual(expect.arrayContaining(['w-24', 'shrink-0']));
    }
    expect(deadlines[0]!.find('span.truncate').exists()).toBe(true);
    for (const node of wrapper.findAll('[data-testid="task-priority"]')) {
      expect(node.classes()).toEqual(expect.arrayContaining(['w-16', 'shrink-0']));
      expect(node.find('span.truncate').exists()).toBe(true);
    }
  });

  it('未完了で期限を過ぎたタスクは超過の字と超過の色を出す', async () => {
    respondWithTasks([taskWith({ soft_deadline: daysAgo(3) })]);
    const wrapper = mountPage();
    await flushPromises();

    const deadline = wrapper.find('[data-testid="task-deadline"]');
    expect(deadline.text()).toContain('3日超過');
    expect(deadline.classes()).toContain('text-destructive');
    expect(deadline.classes()).toContain('w-24');
  });

  it('完了したタスクは期限を過ぎていても超過の色にしない', async () => {
    respondWithTasks([
      taskWith({
        hard_deadline: daysAgo(3),
        status: { id: 's-2', name: 'Done', color: '#0a0', is_done_state: true },
      }),
    ]);
    const wrapper = mountPage();
    await flushPromises();

    const deadline = wrapper.find('[data-testid="task-deadline"]');
    expect(deadline.classes()).toContain('text-muted-foreground');
    expect(deadline.classes()).not.toContain('text-destructive');
  });

  it('期限の無いタスクは — を薄い色で出す', async () => {
    respondWithTasks([taskWith({})]);
    const wrapper = mountPage();
    await flushPromises();

    const deadline = wrapper.find('[data-testid="task-deadline"]');
    expect(deadline.text()).toBe('—');
    expect(deadline.classes()).toContain('text-muted-foreground');
  });

  it('未知の優先度でも落ちずにそのまま表示する', async () => {
    respondWithTasks([taskWith({ priority: 'Unknown' })]);
    const wrapper = mountPage();
    await flushPromises();

    const priority = wrapper.find('[data-testid="task-priority"]');
    expect(priority.text()).toBe('優先度Unknown');
    expect(priority.find('svg').exists()).toBe(false);
  });
});
