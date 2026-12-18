import { afterEach, describe, expect, it, vi, beforeEach } from 'vitest';
import { type Ref, ref } from 'vue';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { createPinia } from 'pinia';
import { GANTT_PALETTE } from '@/lib/gantt/chart';

const { GET, project } = vi.hoisted(() => ({
  GET: vi.fn(),
  // プロジェクトの id の解き方を試験ごとに決め、解けた後の値を試験から動かす
  project: {
    initialId: 'p-eng' as string | null,
    initialNotFound: false,
    projectId: null as Ref<string | null> | null,
    isProjectNotFound: null as Ref<boolean> | null,
  },
}));
vi.mock('vike/client/router', () => ({ navigate: vi.fn() }));
vi.mock('vike-vue/usePageContext', () => ({
  usePageContext: () => ({
    routeParams: { tenant: 'acme', projectKey: 'ENG' },
    urlParsed: { searchAll: {} },
  }),
}));
vi.mock('@/composables/useResolvedTenantId', () => ({
  useResolvedTenantId: () => ({
    tenantId: ref('tenant-id'),
    isTenantNotFound: ref(false),
    isResolving: ref(false),
    isError: ref(false),
  }),
}));
vi.mock('@/composables/useResolvedProjectId', () => ({
  useResolvedProjectId: () => {
    project.projectId = ref(project.initialId);
    project.isProjectNotFound = ref(project.initialNotFound);
    return {
      projectId: project.projectId,
      isProjectNotFound: project.isProjectNotFound,
      isResolving: ref(false),
      isError: ref(false),
    };
  },
}));
vi.mock('@/lib/api-vue-query', () => ({ fetchClient: { GET } }));
// 棒は wasm と canvas で描くので、渡された課題だけを見る代役にする
vi.mock('@koyori-app/arc-vue', async () => {
  const { defineComponent, h } = await import('vue');
  return {
    GanttChart: defineComponent({
      name: 'GanttChart',
      props: ['tasks', 'today'],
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
    default: defineComponent({ name: 'TaskDetailOverlay', setup: () => () => h('div') }),
  };
});

import Page from '../+Page.vue';

enableAutoUnmount(afterEach);
// 期間なしの一覧の先読み（idle）は、このファイルでは起こさない（要求の数を揺らさない）。先読みは gantt-unscheduled.test.ts で見る
beforeEach(() => {
  vi.stubGlobal('requestIdleCallback', () => 0);
  vi.stubGlobal('cancelIdleCallback', () => {});
});
afterEach(() => {
  vi.unstubAllGlobals();
});

afterEach(() => {
  GET.mockReset();
  project.initialId = 'p-eng';
  project.initialNotFound = false;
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

/** 期間の無い課題（開始予定日も締切も無い）。プロジェクトの絞りが数にも効くかを見る */
const UNSCHEDULED = [
  { ...scheduleTask('u-eng', { id: 'p-eng', key: 'ENG' }), soft_deadline: null },
  { ...scheduleTask('u-ops-1', { id: 'p-ops', key: 'OPS' }), soft_deadline: null },
  { ...scheduleTask('u-ops-2', { id: 'p-ops', key: 'OPS' }), soft_deadline: null },
];

function mountPage() {
  // 本物の API と同じく、project_id があればそのプロジェクトの課題だけを返す
  GET.mockImplementation(
    async (path: string, { params }: { params: { query: { project_id?: string[] } } }) => {
      const wanted = params.query.project_id;
      const scope = <T extends { project: { id: string } }>(list: T[]) =>
        wanted ? list.filter((task) => wanted.includes(task.project.id)) : list;
      if (path.endsWith('/schedule/relations')) {
        return { data: { relations: [], truncated: false } };
      }
      if (path.endsWith('/schedule/unscheduled/count')) {
        return { data: { total: scope(UNSCHEDULED).length } };
      }
      if (path.endsWith('/schedule/unscheduled')) {
        const tasks = scope(UNSCHEDULED);
        return { data: { total: tasks.length, tasks, members: [], next_cursor: null } };
      }
      return {
        data: {
          tasks: scope(TASKS),
          members: [],
          sprints: [],
          milestones: [],
          range: { from: '', to: '' },
          next_cursor: null,
        },
      };
    },
  );
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return mount(Page, {
    global: { plugins: [[VueQueryPlugin, { queryClient }], createPinia()] },
  });
}

describe('プロジェクトのガント', () => {
  it('そのプロジェクトのタスクだけを出し、他のプロジェクトのタスクを混ぜない', async () => {
    const wrapper = mountPage();
    await flushPromises();

    expect(wrapper.get('h1').text()).toBe('ガント');
    expect(wrapper.text()).not.toContain(
      'このプロジェクトのタスクを、予定開始から目安の期限までの棒と、厳守の期限の菱形で見る',
    );
    expect(GET).toHaveBeenCalled();
    for (const [, { params }] of GET.mock.calls) {
      expect(params.query.project_id).toEqual(['p-eng']);
    }
    const bars = wrapper.getComponent({ name: 'GanttChart' }).props('tasks') as { id: string }[];
    expect(bars.map((bar) => bar.id)).toEqual(['t-eng']);
    // 期間なしの数も、そのプロジェクトの分だけ
    expect(wrapper.get('[data-testid="gantt-unscheduled"]').text()).toBe('期間なし 1 件');
  });

  it('プロジェクトの id が解けるまでは予定を引かず、解けたら project_id 付きで一度だけ引く', async () => {
    project.initialId = null;
    const wrapper = mountPage();
    await flushPromises();

    // 解ける前に引けば project_id の無い要求になり、テナント全体の予定が返る
    expect(GET).not.toHaveBeenCalled();
    expect(wrapper.findComponent({ name: 'GanttChart' }).exists()).toBe(false);

    project.projectId!.value = 'p-eng';
    await flushPromises();

    // 予定・期間なしの件数・関係の三つの口を、どれも project_id 付きで一度ずつ引く（期間なしの一覧は開くまで引かない）
    expect(GET).toHaveBeenCalledTimes(3);
    expect(
      GET.mock.calls.map(([path]) => path as string).sort((a, b) => a.localeCompare(b)),
    ).toEqual([
      '/v1/tenants/{tenant_id}/schedule',
      '/v1/tenants/{tenant_id}/schedule/relations',
      '/v1/tenants/{tenant_id}/schedule/unscheduled/count',
    ]);
    for (const [, { params }] of GET.mock.calls) {
      expect(params.query.project_id).toEqual(['p-eng']);
    }
    const bars = wrapper.getComponent({ name: 'GanttChart' }).props('tasks') as { id: string }[];
    expect(bars.map((bar) => bar.id)).toEqual(['t-eng']);
  });

  it('左の一覧の群れの見出しと凡例の見本を、図と同じ palette の色の名で塗る', async () => {
    const wrapper = mountPage();
    await flushPromises();

    // token を書き写すと、palette を直した時に図の外だけが古い色で残る（群れの見出しが土日の帯の色になった）
    const style = (selector: string) => (wrapper.get(selector).element as HTMLElement).style;
    const groups = wrapper.findAll('[data-testid^="gantt-group-"]');
    expect(groups.length).toBeGreaterThan(0);
    for (const group of groups) {
      expect((group.element as HTMLElement).style.background).toBe(GANTT_PALETTE.GroupRow);
    }
    expect(style('[data-testid="gantt-legend-bar"]').background).toBe(
      `linear-gradient(to right, ${GANTT_PALETTE.TierLow} 40%, ${GANTT_PALETTE.BarBg} 40%)`,
    );
    expect(style('[data-testid="gantt-legend-hard"]').background).toBe(GANTT_PALETTE.HardDeadline);
    expect(style('[data-testid="gantt-legend-overdue"]').background).toBe(GANTT_PALETTE.WarnBg);
    expect(style('[data-testid="gantt-legend-overdue"]').borderColor).toBe(
      GANTT_PALETTE.WarnStroke,
    );
    expect(style('[data-testid="gantt-legend-today"]').background).toBe(GANTT_PALETTE.Today);
    expect(style('[data-testid="gantt-legend-dep"]').background).toBe(GANTT_PALETTE.Dep);
    expect(style('[data-testid="gantt-legend-dep-delayed"]').borderColor).toBe(
      GANTT_PALETTE.DepDelayed,
    );
    expect(style('[data-testid="gantt-legend-dep-done"]').background).toBe(GANTT_PALETTE.DepDone);
  });

  it('プロジェクトが見つからない時は予定を引かず、見つからない旨を出す', async () => {
    project.initialId = null;
    project.initialNotFound = true;
    const wrapper = mountPage();
    await flushPromises();

    expect(GET).not.toHaveBeenCalled();
    expect(wrapper.text()).toContain('プロジェクトが見つかりません');
    expect(wrapper.findComponent({ name: 'GanttChart' }).exists()).toBe(false);
  });
});
