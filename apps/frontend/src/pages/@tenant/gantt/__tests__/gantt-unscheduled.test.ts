// ガントの期間なし（TASK-633）。閉じている間は件数の口だけを引き、一覧は押した時にページ単位で読む。
// 代役の口は gantt-scope.test.ts と同じ作り。時間には依らず、要求の数と件数で縛る
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { reactive, ref } from 'vue';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { createPinia } from 'pinia';

type PageContextStub = {
  routeParams: Record<string, string>;
  urlParsed: { searchAll: Record<string, string[]> };
};
const { GET, page, media } = vi.hoisted(() => ({
  GET: vi.fn(),
  // 同じページへの遷移を試すため、vike と同じく反応的な pageContext を渡す
  page: { ctx: null as unknown as PageContextStub },
  // 既定は jsdom と同じ狭い画面。オーバーレイの試験だけ広い画面にする
  media: { wide: false },
}));
vi.mock('vike/client/router', () => ({ navigate: vi.fn() }));
vi.mock('vike-vue/usePageContext', () => ({
  usePageContext: () => page.ctx,
}));
vi.mock('@vueuse/core', async (importOriginal) => {
  const { ref } = await import('vue');
  return {
    ...(await importOriginal<typeof import('@vueuse/core')>()),
    useMediaQuery: () => ref(media.wide),
  };
});
vi.mock('@/composables/useResolvedTenantId', () => ({
  useResolvedTenantId: () => ({
    tenantId: ref('tenant-id'),
    isTenantNotFound: ref(false),
    isResolving: ref(false),
    isError: ref(false),
  }),
}));
vi.mock('@/composables/useResolvedProjectId', () => ({
  useResolvedProjectId: () => ({
    projectId: ref('p-eng'),
    isProjectNotFound: ref(false),
    isResolving: ref(false),
    isError: ref(false),
  }),
}));
vi.mock('@/lib/api-vue-query', () => ({ fetchClient: { GET } }));
// 棒は wasm と canvas で描くので、渡された課題だけを見る代役にする
vi.mock('@koyori-app/arc-vue', async () => {
  const { defineComponent, h } = await import('vue');
  return {
    GanttChart: defineComponent({
      name: 'GanttChart',
      props: ['tasks', 'today', 'deps', 'scrollContainer'],
      emits: ['task-click'],
      setup: () => () => h('div'),
    }),
  };
});
vi.mock('@koyori-app/arc-vue/style.css', () => ({}));
vi.mock('@/components/tasks/TaskDetailOverlay.vue', async () => {
  const { defineComponent, h } = await import('vue');
  return {
    // 遅延読み込み（defineAsyncComponent）が default を取り出せるよう、モジュールと示す
    __esModule: true,
    default: defineComponent({
      name: 'TaskDetailOverlay',
      props: ['open', 'tenantDisplayId', 'projectKey', 'taskId'],
      emits: ['open-task', 'open-task-ref', 'update:open'],
      setup: () => () => h('div'),
    }),
  };
});

import { matchesMembers } from '@/lib/calendar/filters';
import Page from '../+Page.vue';

enableAutoUnmount(afterEach);
beforeEach(() => {
  page.ctx = reactive({ routeParams: { tenant: 'acme' }, urlParsed: { searchAll: {} } });
});
afterEach(() => {
  GET.mockReset();
  media.wide = false;
  window.history.replaceState(null, '', '/');
});

function scheduleTask(id: string, project: { id: string; key: string }) {
  // 今日の締切 = 表示中の 2 週間に必ず入る
  return {
    id,
    seq_id: 1,
    seq_key: `${project.key}-1`,
    title: id,
    project: { ...project, name: project.key, is_personal: false },
    status: { id: 's-1', name: 'Todo', color: '#888', is_done_state: false },
    priority: 'Medium',
    progress_pct: 0,
    assignees: [],
    soft_deadline: new Date().toISOString(),
  };
}

const TASKS = [
  scheduleTask('t-eng', { id: 'p-eng', key: 'ENG' }),
  scheduleTask('t-ops', { id: 'p-ops', key: 'OPS' }),
];

// ---- 期間なし（TASK-633）: 閉じている間は件数だけを引き、一覧は押した時にページ単位で読む ----
type Assignee = { user_id: string; role: string };
const PER_PAGE = 200;
/** 1001 件。担当なし・一人・二人の混在 */
const UNSCHEDULED_1001 = Array.from({ length: 1001 }, (_, i) => ({
  id: `u-${String(i).padStart(4, '0')}`,
  seq_id: i + 1,
  seq_key: `ENG-${i + 1}`,
  title: `期間なし ${i + 1}`,
  project: { id: 'p-eng', key: 'ENG', name: 'ENG', is_personal: false },
  status: { id: 's-1', name: 'Todo', color: '#888', is_done_state: false },
  priority: 'Medium',
  progress_pct: 0,
  assignees: (i % 3 === 0
    ? []
    : i % 3 === 1
      ? [{ user_id: 'u-a', role: 'primary' }]
      : [
          { user_id: 'u-b', role: 'primary' },
          { user_id: 'u-c', role: 'assignee' },
        ]) as Assignee[],
}));

type Query = { user_id?: string[]; include_unassigned?: boolean; cursor?: string };
/** API の担当者の絞りの写し（lib/gantt/__tests__/unscheduled.test.ts と同じ規則） */
function serverMatches(task: { assignees: Assignee[] }, q: Query) {
  const userIds = q.user_id ?? [];
  if (!userIds.length && !q.include_unassigned) return true;
  if (!task.assignees.length) return !!q.include_unassigned;
  return task.assignees.some((a) => userIds.includes(a.user_id));
}

function mountUnscheduled() {
  const gates = { firstPage: null as null | Promise<void>, count: null as null | Promise<void> };
  GET.mockImplementation(async (path: string, { params }: { params: { query: Query } }) => {
    const q = params.query;
    if (path.endsWith('/schedule/relations')) return { data: { relations: [], truncated: false } };
    if (path.endsWith('/schedule/unscheduled/count')) {
      if (gates.count) await gates.count;
      return { data: { total: UNSCHEDULED_1001.filter((t) => serverMatches(t, q)).length } };
    }
    if (path.endsWith('/schedule/unscheduled')) {
      const start = Number(q.cursor ?? 0);
      if (start === 0 && gates.firstPage) await gates.firstPage;
      const matched = UNSCHEDULED_1001.filter((t) => serverMatches(t, q));
      const tasks = matched.slice(start, start + PER_PAGE);
      const next = start + PER_PAGE < matched.length ? String(start + PER_PAGE) : null;
      return { data: { total: matched.length, tasks, members: [], next_cursor: next } };
    }
    return {
      data: {
        tasks: TASKS,
        members: [],
        sprints: [],
        milestones: [],
        range: { from: '', to: '' },
        next_cursor: null,
      },
    };
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const wrapper = mount(Page, {
    global: { plugins: [[VueQueryPlugin, { queryClient }], createPinia()] },
  });
  return { wrapper, gates };
}

const calls = (suffix: string) => GET.mock.calls.filter(([path]) => String(path).endsWith(suffix));
const drawerOpen = (wrapper: ReturnType<typeof mount>) =>
  wrapper.getComponent({ name: 'Drawer' }).props('open') as boolean;
async function settle() {
  for (let i = 0; i < 20; i++) await flushPromises();
}

describe('ガントの期間なし（件数と一覧）', () => {
  it('はじめは件数の口だけを一度引き、一覧は押した時にページ単位で最後の 1 件まで読む', async () => {
    const { wrapper, gates } = mountUnscheduled();
    await settle();
    expect(calls('/schedule/unscheduled/count')).toHaveLength(1);
    expect(calls('/schedule/unscheduled')).toHaveLength(0);
    expect(wrapper.get('[data-testid="gantt-unscheduled"]').text()).toBe('期間なし 1001 件');

    // 一枚目が届くまでは開かず、今の画面のまま（空の一覧を見せない）
    let release!: () => void;
    gates.firstPage = new Promise((resolve) => (release = resolve));
    await wrapper.get('[data-testid="gantt-unscheduled"]').trigger('click');
    await settle();
    expect(calls('/schedule/unscheduled')).toHaveLength(1);
    expect(drawerOpen(wrapper)).toBe(false);

    release();
    await settle();
    expect(drawerOpen(wrapper)).toBe(true);
    // 開いている間に残りのページも読み、最後の 1 件まで一覧に出る
    expect(calls('/schedule/unscheduled').map(([, { params }]) => params.query.cursor)).toEqual([
      undefined,
      '200',
      '400',
      '600',
      '800',
      '1000',
    ]);
    const list = wrapper.findAll('[data-testid="gantt-unscheduled-list"] button');
    expect(list).toHaveLength(1001);
    expect(list.at(-1)!.text()).toContain('ENG-1001');
    expect(wrapper.text()).toContain('期間の無いタスク 1001 件');
    // 件数の口は増えていない
    expect(calls('/schedule/unscheduled/count')).toHaveLength(1);
  });

  it('担当者の絞りを API の問いに写し、旧い数え方（クライアントで絞る）と同じ数を出す', async () => {
    page.ctx.urlParsed.searchAll = { member: ['u-a', 'unassigned'] };
    const { wrapper } = mountUnscheduled();
    await settle();
    const [, { params }] = calls('/schedule/unscheduled/count').at(-1)!;
    expect(params.query).toMatchObject({ user_id: ['u-a'], include_unassigned: true });
    const old = UNSCHEDULED_1001.filter((task) =>
      matchesMembers(task, ['u-a', 'unassigned'], { unassigned: 'unassigned' }),
    ).length;
    expect(old).toBe(668);
    expect(wrapper.get('[data-testid="gantt-unscheduled"]').text()).toBe(`期間なし ${old} 件`);
  });

  it('担当者の絞りを替えても、新しい数が届くまで前の数を出す（数が消える間を作らない）', async () => {
    const { wrapper, gates } = mountUnscheduled();
    await settle();
    const label = () => wrapper.get('[data-testid="gantt-unscheduled"]');
    expect(label().text()).toBe('期間なし 1001 件');

    let release!: () => void;
    gates.count = new Promise((resolve) => (release = resolve));
    page.ctx.urlParsed.searchAll = { member: ['u-c'] };
    await settle();
    expect(label().text()).toBe('期間なし 1001 件');
    expect(label().attributes('disabled')).toBeUndefined();

    release();
    await settle();
    expect(label().text()).toBe('期間なし 333 件');
  });
});
