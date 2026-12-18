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

/** idle を手で進める代役。runIdle で、それまでに予約された分を走らせる */
let idle: (() => void)[] = [];
beforeEach(() => {
  idle = [];
  vi.stubGlobal('requestIdleCallback', (cb: () => void) => idle.push(cb));
  vi.stubGlobal('cancelIdleCallback', (id: number) => {
    idle[id - 1] = () => {};
  });
});
afterEach(() => {
  vi.unstubAllGlobals();
});
function runIdle() {
  const pending = idle;
  idle = [];
  pending.forEach((cb) => cb());
}

function mountUnscheduled() {
  const gates = {
    firstPage: null as null | Promise<void>,
    count: null as null | Promise<void>,
    /** 続きのページ（カーソルつき）の応答を止める */
    nextPage: null as null | Promise<void>,
    /** 失敗させるページの先頭の位置（0 は一ページ目） */
    fail: new Set<number>(),
  };
  let failures = 0;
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
      if (start > 0 && gates.nextPage) await gates.nextPage;
      if (gates.fail.has(start)) {
        // 要求を繰り返す作りに戻った時に、メモリを使い切る前に止めて数の assert で落とす
        if (++failures > 10) await new Promise(() => {});
        return { error: { message: 'boom' } };
      }
      const matched = UNSCHEDULED_1001.filter((t) => serverMatches(t, q));
      // 応答ごとに写しを返す（本物の API と同じく、前の応答の物を後から書き換えない）
      const tasks = matched.slice(start, start + PER_PAGE).map((t) => ({ ...t }));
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

const firstPages = (userIds?: string[]) =>
  calls('/schedule/unscheduled').filter(
    ([, { params }]) =>
      params.query.cursor === undefined &&
      JSON.stringify(params.query.user_id) === JSON.stringify(userIds),
  );

describe('ガントの期間なし（件数と一覧）', () => {
  it('はじめは件数の口だけを一度引き、idle の前に押すと一ページ目が届くまで開かず、最後の 1 件まで読む', async () => {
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

  it('idle で一ページ目だけを先に読み、その後に押すと背景の取り直しを待たずに先読みの一覧ですぐ開く', async () => {
    const { wrapper, gates } = mountUnscheduled();
    await settle();
    // idle が来るまでは一覧を読まない
    expect(calls('/schedule/unscheduled')).toHaveLength(0);
    expect(idle.length).toBeGreaterThan(0);

    runIdle();
    await settle();
    // 一ページ目だけ（残りのページは開くまで読まない）
    expect(calls('/schedule/unscheduled').map(([, { params }]) => params.query.cursor)).toEqual([
      undefined,
    ]);

    // 開いた時の背景の取り直しの応答を止めておく
    let release!: () => void;
    gates.firstPage = new Promise((resolve) => (release = resolve));
    await wrapper.get('[data-testid="gantt-unscheduled"]').trigger('click');
    await settle();
    // 取り直しはまだ届いていないが、先読みの一ページ目で開いて出ている（待っていない）
    expect(firstPages()).toHaveLength(2);
    expect(drawerOpen(wrapper)).toBe(true);
    expect(wrapper.findAll('[data-testid="gantt-unscheduled-list"] button')).toHaveLength(200);

    // 取り直しが届いた後に残りのページを読み、最後の 1 件まで出る
    release();
    await settle();
    expect(firstPages()).toHaveLength(2);
    expect(wrapper.findAll('[data-testid="gantt-unscheduled-list"] button')).toHaveLength(1001);
  });

  it('閉じて開き直すと、前の一覧ですぐ開き、背景の取り直しで他の利用者の変更が出る', async () => {
    const original = UNSCHEDULED_1001[0]!.title;
    try {
      const { wrapper, gates } = mountUnscheduled();
      await settle();
      runIdle();
      await settle();
      await wrapper.get('[data-testid="gantt-unscheduled"]').trigger('click');
      await settle();
      const first = () =>
        wrapper.findAll('[data-testid="gantt-unscheduled-list"] button').at(0)!.text();
      expect(first()).toContain(original);
      wrapper.getComponent({ name: 'Drawer' }).props('onClose')();
      await settle();
      expect(drawerOpen(wrapper)).toBe(false);

      // 他の利用者が題を変えた
      UNSCHEDULED_1001[0]!.title = '他の利用者が変えた題';
      const before = firstPages().length;
      let release!: () => void;
      gates.firstPage = new Promise((resolve) => (release = resolve));
      await wrapper.get('[data-testid="gantt-unscheduled"]').trigger('click');
      await settle();
      // 取り直しの応答の前に、前の一覧ですぐ開く
      expect(drawerOpen(wrapper)).toBe(true);
      expect(first()).toContain(original);
      expect(firstPages().length).toBe(before + 1);
      // 取り直しが届くと、変更が出る
      release();
      await settle();
      expect(first()).toContain('他の利用者が変えた題');
    } finally {
      UNSCHEDULED_1001[0]!.title = original;
    }
  });

  it('担当者の絞りを替えたら、古い先読みの一覧を見せず、新しい絞りで読み直す', async () => {
    const { wrapper, gates } = mountUnscheduled();
    await settle();
    runIdle();
    await settle();
    expect(firstPages()).toHaveLength(1);

    // 絞りを替えた直後（新しい絞りの先読みの前）に押しても、前の絞りの一覧では開かない
    page.ctx.urlParsed.searchAll = { member: ['u-c'] };
    await settle();
    let release!: () => void;
    gates.firstPage = new Promise((resolve) => (release = resolve));
    await wrapper.get('[data-testid="gantt-unscheduled"]').trigger('click');
    await settle();
    expect(drawerOpen(wrapper)).toBe(false);
    expect(firstPages(['u-c'])).toHaveLength(1);
    release();
    await settle();
    expect(drawerOpen(wrapper)).toBe(true);
    const shown = wrapper.findAll('[data-testid="gantt-unscheduled-list"] button');
    expect(shown).toHaveLength(333);
    const assignedToC = new Set(
      UNSCHEDULED_1001.filter((t) => t.assignees.some((a) => a.user_id === 'u-c')).map(
        (t) => t.seq_key,
      ),
    );
    for (const item of shown) {
      expect(assignedToC.has(item.text().match(/ENG-\d+/)![0])).toBe(true);
    }
  });

  it('担当者の絞りを替えると、新しい絞りの件数が届いた後の idle で、その絞りの一ページ目を読み直す', async () => {
    const { wrapper } = mountUnscheduled();
    await settle();
    runIdle();
    await settle();
    page.ctx.urlParsed.searchAll = { member: ['u-c'] };
    await settle();
    expect(firstPages(['u-c'])).toHaveLength(0);
    runIdle();
    await settle();
    expect(firstPages(['u-c'])).toHaveLength(1);
    await wrapper.get('[data-testid="gantt-unscheduled"]').trigger('click');
    await settle();
    expect(drawerOpen(wrapper)).toBe(true);
    // 開いた時は先読みの分ですぐ出し、背景で一回取り直す
    expect(firstPages(['u-c'])).toHaveLength(2);
  });
});

describe('ガントの期間なしの一覧の読み込みの失敗', () => {
  const cursors = () =>
    calls('/schedule/unscheduled').map(
      ([, { params }]) => params.query.cursor as string | undefined,
    );
  const rows = (wrapper: ReturnType<typeof mount>) =>
    wrapper.findAll('[data-testid="gantt-unscheduled-list"] > button');
  const failure = (wrapper: ReturnType<typeof mount>) =>
    wrapper.find('[data-testid="gantt-unscheduled-list"] [role="alert"]');
  const retry = (wrapper: ReturnType<typeof mount>) => failure(wrapper).get('button');
  const open = async (wrapper: ReturnType<typeof mount>) => {
    await wrapper.get('[data-testid="gantt-unscheduled"]').trigger('click');
    await settle();
  };
  const close = async (wrapper: ReturnType<typeof mount>) => {
    wrapper.getComponent({ name: 'Drawer' }).props('onClose')();
    await settle();
  };

  it('続きのページが失敗し続けても要求を繰り返さず、読めた分と誤りを出す。再試行は一度に一回だけ撃つ', async () => {
    const { wrapper, gates } = mountUnscheduled();
    await settle();
    gates.fail.add(200);
    await open(wrapper);
    expect(cursors()).toEqual([undefined, '200']);
    expect(rows(wrapper)).toHaveLength(200);
    expect(failure(wrapper).text()).toContain('続きを読み込めませんでした');
    // 待っても増えない
    await settle();
    expect(cursors()).toEqual([undefined, '200']);

    // 応答を待つ間に重ねて押しても、要求は一つ。また失敗したら、また止まる
    let release!: () => void;
    gates.nextPage = new Promise((resolve) => (release = resolve));
    const button = retry(wrapper);
    await button.trigger('click');
    await button.trigger('click');
    await settle();
    expect(cursors()).toEqual([undefined, '200', '200']);
    release();
    await settle();
    expect(cursors()).toEqual([undefined, '200', '200']);
    expect(failure(wrapper).exists()).toBe(true);
  });

  it('再試行が通ると誤りを消し、失敗したページから残りを最後まで読む', async () => {
    const { wrapper, gates } = mountUnscheduled();
    await settle();
    gates.fail.add(400);
    await open(wrapper);
    expect(cursors()).toEqual([undefined, '200', '400']);
    expect(rows(wrapper)).toHaveLength(400);

    gates.fail.clear();
    await retry(wrapper).trigger('click');
    await settle();
    expect(cursors()).toEqual([undefined, '200', '400', '400', '600', '800', '1000']);
    expect(rows(wrapper)).toHaveLength(1001);
    expect(failure(wrapper).exists()).toBe(false);
  });

  it('開き直すと前の誤りを見せずに取り直し、続きを一度だけ試す', async () => {
    const { wrapper, gates } = mountUnscheduled();
    await settle();
    gates.fail.add(200);
    await open(wrapper);
    expect(failure(wrapper).exists()).toBe(true);
    await close(wrapper);
    expect(cursors()).toEqual([undefined, '200']);

    // まだ失敗する: 取り直しと続きを一度ずつ撃って止まる
    await open(wrapper);
    expect(cursors()).toEqual([undefined, '200', undefined, '200']);
    expect(failure(wrapper).exists()).toBe(true);
    await close(wrapper);

    // 直った: 取り直しの間は前の誤りを出さず、最後まで読む
    gates.fail.clear();
    let release!: () => void;
    gates.firstPage = new Promise((resolve) => (release = resolve));
    await open(wrapper);
    expect(drawerOpen(wrapper)).toBe(true);
    expect(rows(wrapper)).toHaveLength(200);
    expect(failure(wrapper).exists()).toBe(false);
    release();
    await settle();
    expect(rows(wrapper)).toHaveLength(1001);
    expect(failure(wrapper).exists()).toBe(false);
  });

  it('背景の取り直しが失敗したら、続きを読みに行かずに誤りを出し、再試行で取り直して最後まで読む', async () => {
    const { wrapper, gates } = mountUnscheduled();
    await settle();
    runIdle();
    await settle();
    gates.fail.add(0);
    await open(wrapper);
    // 先読みの一ページ目と、失敗した取り直し
    expect(cursors()).toEqual([undefined, undefined]);
    expect(rows(wrapper)).toHaveLength(200);
    expect(failure(wrapper).exists()).toBe(true);
    await retry(wrapper).trigger('click');
    await settle();
    expect(cursors()).toEqual([undefined, undefined, undefined]);
    expect(failure(wrapper).exists()).toBe(true);

    gates.fail.clear();
    await retry(wrapper).trigger('click');
    await settle();
    expect(rows(wrapper)).toHaveLength(1001);
    expect(failure(wrapper).exists()).toBe(false);
  });

  it('一ページ目から読めない時も誤りを出し、再試行で最後まで読む', async () => {
    const { wrapper, gates } = mountUnscheduled();
    await settle();
    gates.fail.add(0);
    await open(wrapper);
    expect(drawerOpen(wrapper)).toBe(true);
    expect(cursors()).toEqual([undefined]);
    expect(failure(wrapper).text()).toContain('読み込みに失敗しました');

    gates.fail.clear();
    await retry(wrapper).trigger('click');
    await settle();
    expect(rows(wrapper)).toHaveLength(1001);
    expect(failure(wrapper).exists()).toBe(false);
  });

  it('開いたまま絞りを替えると、前の絞りの誤りを残さず、新しい絞りで最後まで読む', async () => {
    const { wrapper, gates } = mountUnscheduled();
    await settle();
    gates.fail.add(200);
    await open(wrapper);
    expect(failure(wrapper).exists()).toBe(true);

    gates.fail.clear();
    page.ctx.urlParsed.searchAll = { member: ['u-c'] };
    await settle();
    expect(rows(wrapper)).toHaveLength(333);
    expect(failure(wrapper).exists()).toBe(false);
    expect(cursors()).toEqual([undefined, '200', undefined, '200']);
  });
});
