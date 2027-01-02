import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ref } from 'vue';
import { enableAutoUnmount, flushPromises, mount, type VueWrapper } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { createPinia } from 'pinia';

// 依存の辺の強弱と強調。一覧の行に hover・focus した課題、無ければ開いている課題の辺を、arc の
// highlightTaskId に辺の端の id で渡す。広い画面だけ（狭い画面は辺を描かぬ）
const { GET, page, seen } = vi.hoisted(() => ({
  GET: vi.fn(),
  page: { searchAll: {} as Record<string, string[]> },
  // 図が受けた highlightTaskId の移り（描き直しの数を数える）
  seen: [] as (string | undefined)[],
}));
vi.mock('@vueuse/core', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@vueuse/core')>();
  const { ref: vueRef } = await import('vue');
  return { ...actual, useMediaQuery: () => vueRef(true) };
});
vi.mock('vike/client/router', () => ({ navigate: vi.fn() }));
vi.mock('vike-vue/usePageContext', () => ({
  usePageContext: () => ({
    routeParams: { tenant: 'acme' },
    urlParsed: { searchAll: page.searchAll },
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
  useResolvedProjectId: () => ({
    projectId: ref('p-eng'),
    isProjectNotFound: ref(false),
    isResolving: ref(false),
    isError: ref(false),
  }),
}));
vi.mock('@/lib/api-vue-query', () => ({ fetchClient: { GET } }));
vi.mock('@koyori-app/arc-vue', async () => {
  const { defineComponent, h, watch } = await import('vue');
  return {
    GanttChart: defineComponent({
      name: 'GanttChart',
      props: ['tasks', 'today', 'deps', 'scrollContainer', 'highlightTaskId', 'depEmphasis'],
      emits: ['task-click'],
      setup: (props) => {
        watch(
          () => props.highlightTaskId,
          (id) => seen.push(id),
        );
        return () => h('div');
      },
    }),
  };
});
vi.mock('@koyori-app/arc-vue/style.css', () => ({}));
vi.mock('@/components/tasks/TaskDetailOverlay.vue', async () => {
  const { defineComponent, h } = await import('vue');
  return {
    __esModule: true,
    default: defineComponent({ name: 'TaskDetailOverlay', setup: () => () => h('div') }),
  };
});

import Page from '../+Page.vue';

enableAutoUnmount(afterEach);

// 描き直しの一こま（requestAnimationFrame）は手で進める
let frames: Map<number, FrameRequestCallback>;
let nextFrame: number;
function flushFrames() {
  const due = [...frames.values()];
  frames.clear();
  for (const callback of due) callback(0);
}
beforeEach(() => {
  frames = new Map();
  nextFrame = 1;
  vi.stubGlobal('requestIdleCallback', () => 0);
  vi.stubGlobal('cancelIdleCallback', () => {});
  vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => {
    const id = nextFrame++;
    frames.set(id, callback);
    return id;
  });
  vi.stubGlobal('cancelAnimationFrame', (id: number) => frames.delete(id));
  seen.length = 0;
});
afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  GET.mockReset();
  page.searchAll = {};
  window.history.replaceState(null, '', '/');
});

const today = new Date();
const day = `${today.getFullYear()}-${String(today.getMonth() + 1).padStart(2, '0')}-${String(today.getDate()).padStart(2, '0')}`;
function task(id: string, key: string, assignees: string[] = []) {
  return {
    id,
    seq_id: Number(key.split('-')[1]),
    seq_key: key,
    title: `題 ${key}`,
    project: { id: 'p-eng', key: 'ENG', name: 'Engineering', is_personal: false },
    status: { id: 's', name: 'Todo', color: '#888', is_done_state: false },
    priority: 'Medium',
    progress_pct: 0,
    assignees: assignees.map((user_id) => ({ user_id, role: 'assignee' })),
    planned_start_on: day,
    soft_deadline: `${day}T12:00:00Z`,
  };
}
// b は alice と bob の二人が担当する（担当者で群れると二つの行に出る）
const TASKS = [task('a', 'ENG-1', ['u1']), task('b', 'ENG-2', ['u1', 'u2']), task('c', 'ENG-3')];
const RELATIONS = [
  { from_task_id: 'a', to_task_id: 'b', type: 'blocks' },
  { from_task_id: 'b', to_task_id: 'c', type: 'blocks' },
];
const MEMBERS = [
  { id: 'u1', username: 'alice', avatar_url: null },
  { id: 'u2', username: 'bob', avatar_url: null },
];

function mountPage() {
  GET.mockImplementation(async (path: string) => {
    if (path.endsWith('/schedule/relations')) {
      return { data: { relations: RELATIONS, truncated: false } };
    }
    if (path.endsWith('/schedule/unscheduled/count')) return { data: { total: 0 } };
    if (path.endsWith('/schedule/unscheduled')) {
      return { data: { total: 0, tasks: [], members: [], next_cursor: null } };
    }
    return {
      data: {
        tasks: TASKS,
        members: MEMBERS,
        sprints: [],
        milestones: [],
        range: { from: '', to: '' },
        next_cursor: null,
      },
    };
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return mount(Page, { global: { plugins: [[VueQueryPlugin, { queryClient }], createPinia()] } });
}

const chart = (wrapper: VueWrapper) => wrapper.getComponent({ name: 'GanttChart' });
const highlight = (wrapper: VueWrapper) => chart(wrapper).props('highlightTaskId');
const row = (wrapper: VueWrapper, rowId: string) =>
  wrapper.get(`[data-testid="gantt-row-${rowId}"]`);

/**
 * 行が :focus-visible に当たるか（keyboard で移した focus か）を、その行の要素に決める。happy-dom は
 * focus の有無だけで当てるので、押し方の違いを試験ごとに与える。'throw' は :focus-visible を知らぬ
 * browser（matches が throw する）
 */
function focusVisibleOn(element: Element, visible: boolean | 'throw') {
  vi.spyOn(element, 'matches').mockImplementation((selector: string) => {
    if (selector !== ':focus-visible') return Element.prototype.matches.call(element, selector);
    if (visible === 'throw') throw new SyntaxError(`unknown pseudo-class ${selector}`);
    return visible;
  });
}

const group = (wrapper: VueWrapper, key: string) =>
  wrapper.get(`[data-testid="gantt-group-${key}"]`);
/** pointer の event（happy-dom の PointerEvent に頼らず、pointerId と buttons を持たせる） */
function pointer(type: string, pointerId: number, buttons = 0) {
  const event = new Event(type, { bubbles: true });
  Object.defineProperties(event, {
    pointerId: { value: pointerId },
    buttons: { value: buttons },
  });
  return event;
}
// 図の箱（GanttChart を包む、押しを受ける要素）を pointer の id で押す
async function pressChart(wrapper: VueWrapper, pointerId = 1) {
  chart(wrapper).element.parentElement!.dispatchEvent(pointer('pointerdown', pointerId, 1));
  await flushPromises();
}
const nextTask = () => new Promise((resolve) => setTimeout(resolve, 0));

async function settle() {
  await flushPromises();
  flushFrames();
  await flushPromises();
}

describe('依存の辺の強弱と強調', () => {
  it('辺を強弱の階層（tiered）で描かせる', async () => {
    const wrapper = mountPage();
    await settle();
    expect(chart(wrapper).props('depEmphasis')).toBe('tiered');
    expect(chart(wrapper).props('deps')).toHaveLength(2);
    expect(highlight(wrapper)).toBeUndefined();
  });

  it('一覧の行に hover すると、その課題の辺を強調し、離れると戻す', async () => {
    const wrapper = mountPage();
    await settle();
    await row(wrapper, 'b').trigger('mouseenter');
    await settle();
    expect(highlight(wrapper)).toBe('b');
    await row(wrapper, 'b').trigger('mouseleave');
    await settle();
    expect(highlight(wrapper)).toBeUndefined();
  });

  it('keyboard で移した focus（:focus-visible）で強調し、focus が離れると戻す', async () => {
    const wrapper = mountPage();
    await settle();
    focusVisibleOn(row(wrapper, 'a').element, true);
    await row(wrapper, 'a').trigger('focus');
    await settle();
    expect(highlight(wrapper)).toBe('a');
    await row(wrapper, 'a').trigger('blur');
    await settle();
    expect(highlight(wrapper)).toBeUndefined();
  });

  it('mouse や tap で押した時の focus（:focus-visible に当たらぬ）では強調せぬ', async () => {
    const wrapper = mountPage();
    await settle();
    focusVisibleOn(row(wrapper, 'a').element, false);
    await row(wrapper, 'a').trigger('focus');
    await settle();
    expect(highlight(wrapper)).toBeUndefined();
  });

  it(':focus-visible を知らぬ browser（matches が throw）では、focus で強調する', async () => {
    const wrapper = mountPage();
    await settle();
    focusVisibleOn(row(wrapper, 'a').element, 'throw');
    await row(wrapper, 'a').trigger('focus');
    await settle();
    expect(highlight(wrapper)).toBe('a');
  });

  it('立てなかった focus の blur は、hover の強調を消さぬ', async () => {
    const wrapper = mountPage();
    await settle();
    focusVisibleOn(row(wrapper, 'a').element, false);
    await row(wrapper, 'b').trigger('mouseenter');
    await row(wrapper, 'a').trigger('focus');
    await row(wrapper, 'a').trigger('blur');
    await settle();
    expect(highlight(wrapper)).toBe('b');
  });

  it('担当者で群れた図では、課題の最初の行の id（辺の端の id）を渡す', async () => {
    page.searchAll = { group: ['assignee'] };
    const wrapper = mountPage();
    await settle();
    // b は alice（u1）と bob（u2）の二つの行に出る。辺は名の順で先の alice の行を結ぶ
    expect(chart(wrapper).props('deps')).toContainEqual(
      expect.objectContaining({ blocker_task_id: 'a:u1', blocked_task_id: 'b:u1' }),
    );
    await row(wrapper, 'b:u2').trigger('mouseenter');
    await settle();
    expect(highlight(wrapper)).toBe('b:u1');
  });

  it('開いている課題の辺は、hover が無い間も強調し、hover が先に立つ', async () => {
    const wrapper = mountPage();
    await settle();
    await row(wrapper, 'a').trigger('click');
    await settle();
    expect(highlight(wrapper)).toBe('a');
    await row(wrapper, 'c').trigger('mouseenter');
    await settle();
    expect(highlight(wrapper)).toBe('c');
    await row(wrapper, 'c').trigger('mouseleave');
    await settle();
    expect(highlight(wrapper)).toBe('a');
  });

  it('行から行へ速く移る時は、間の「強調なし」を描かず、一こまに一度だけ描き直す', async () => {
    const wrapper = mountPage();
    await settle();
    seen.length = 0;
    await row(wrapper, 'a').trigger('mouseenter');
    await row(wrapper, 'a').trigger('mouseleave');
    await row(wrapper, 'b').trigger('mouseenter');
    await settle();
    expect(seen).toEqual(['b']);
  });

  it('依存の矢印を切ると、強調も渡さぬ', async () => {
    page.searchAll = { deps: ['off'] };
    const wrapper = mountPage();
    await settle();
    await row(wrapper, 'b').trigger('mouseenter');
    await settle();
    expect(highlight(wrapper)).toBeUndefined();
  });

  it('乗った行が一覧から消えると hover の強調を解き、行が戻っても立てぬ', async () => {
    const wrapper = mountPage();
    await settle();
    await row(wrapper, 'a').trigger('mouseenter');
    await settle();
    expect(highlight(wrapper)).toBe('a');
    // 群れを畳むと行が消える（消えた行には mouseleave が来ない）
    await group(wrapper, 'p-eng').trigger('click');
    await settle();
    expect(highlight(wrapper)).toBeUndefined();
    await group(wrapper, 'p-eng').trigger('click');
    await settle();
    expect(highlight(wrapper)).toBeUndefined();
  });

  it('担当者で群れた図で乗った行の群れを畳むと、別の群れの同じ課題の行に解決されぬ', async () => {
    page.searchAll = { group: ['assignee'] };
    const wrapper = mountPage();
    await settle();
    await row(wrapper, 'b:u2').trigger('mouseenter');
    await settle();
    expect(highlight(wrapper)).toBe('b:u1');
    // bob の群れ（u2）を畳む。b は alice の群れにも出るが、乗っていた行は消えた
    await group(wrapper, 'u2').trigger('click');
    await settle();
    expect(highlight(wrapper)).toBeUndefined();
  });

  it('focus した行が一覧から消えると focus の強調を解き、行が戻っても立てぬ', async () => {
    const wrapper = mountPage();
    await settle();
    focusVisibleOn(row(wrapper, 'a').element, true);
    await row(wrapper, 'a').trigger('focus');
    await settle();
    expect(highlight(wrapper)).toBe('a');
    await group(wrapper, 'p-eng').trigger('click');
    await settle();
    expect(highlight(wrapper)).toBeUndefined();
    await group(wrapper, 'p-eng').trigger('click');
    await settle();
    expect(highlight(wrapper)).toBeUndefined();
  });

  it('消えた行の hover は、開いている課題の強調を隠さぬ', async () => {
    page.searchAll = { group: ['assignee'] };
    const wrapper = mountPage();
    await settle();
    // 担当の無い c を開き、bob の群れの b の行に乗る
    await row(wrapper, 'c').trigger('click');
    await row(wrapper, 'b:u2').trigger('mouseenter');
    await settle();
    expect(highlight(wrapper)).toBe('b:u1');
    await group(wrapper, 'u2').trigger('click');
    await settle();
    expect(highlight(wrapper)).toBe('c');
  });

  it('図を押している間は強調を描き直さず、離した後に最新の強調を描く', async () => {
    const wrapper = mountPage();
    await settle();
    focusVisibleOn(row(wrapper, 'a').element, true);
    await row(wrapper, 'a').trigger('focus');
    await settle();
    expect(highlight(wrapper)).toBe('a');
    // 棒を押すと、mousedown で行の focus が外れる
    await pressChart(wrapper);
    await row(wrapper, 'a').trigger('blur');
    await settle();
    expect(highlight(wrapper)).toBe('a');
    window.dispatchEvent(pointer('pointerup', 1));
    await nextTask();
    await settle();
    expect(highlight(wrapper)).toBeUndefined();
  });

  it('押しを取り消された時と、窓が focus を失った時も、押している間の保留を解く', async () => {
    const wrapper = mountPage();
    await settle();
    for (const release of ['pointercancel', 'blur']) {
      await row(wrapper, 'b').trigger('mouseenter');
      await settle();
      await pressChart(wrapper);
      await row(wrapper, 'b').trigger('mouseleave');
      await settle();
      expect(highlight(wrapper), release).toBe('b');
      window.dispatchEvent(release === 'blur' ? new Event('blur') : pointer(release, 1));
      await nextTask();
      await settle();
      expect(highlight(wrapper), release).toBeUndefined();
    }
  });

  it('押し始めたのと別の pointer の pointerup と pointercancel では保留を解かず、同じ id の pointerup で解く', async () => {
    const wrapper = mountPage();
    await settle();
    focusVisibleOn(row(wrapper, 'a').element, true);
    await row(wrapper, 'a').trigger('focus');
    await settle();
    // mouse（id 1）で棒を押したまま、別の指（id 2）でページの空白をタップする
    await pressChart(wrapper, 1);
    await row(wrapper, 'a').trigger('blur');
    window.dispatchEvent(pointer('pointerup', 2));
    window.dispatchEvent(pointer('pointercancel', 2));
    await nextTask();
    await settle();
    expect(highlight(wrapper)).toBe('a');
    window.dispatchEvent(pointer('pointerup', 1));
    await nextTask();
    await settle();
    expect(highlight(wrapper)).toBeUndefined();
  });

  it('押している間の別の pointer の pointerdown は、押し始めた id を上書きせぬ', async () => {
    const wrapper = mountPage();
    await settle();
    await row(wrapper, 'b').trigger('mouseenter');
    await settle();
    await pressChart(wrapper, 1);
    await pressChart(wrapper, 2);
    await row(wrapper, 'b').trigger('mouseleave');
    window.dispatchEvent(pointer('pointerup', 2));
    await nextTask();
    await settle();
    expect(highlight(wrapper)).toBe('b');
    window.dispatchEvent(pointer('pointerup', 1));
    await nextTask();
    await settle();
    expect(highlight(wrapper)).toBeUndefined();
  });

  it('押し始めた pointer がボタンを離したまま動いた時（pointerup が窓の外に落ちた時）に解く', async () => {
    const wrapper = mountPage();
    await settle();
    await row(wrapper, 'b').trigger('mouseenter');
    await settle();
    await pressChart(wrapper, 1);
    await row(wrapper, 'b').trigger('mouseleave');
    // 押したまま動く間は解かぬ
    window.dispatchEvent(pointer('pointermove', 1, 1));
    await nextTask();
    await settle();
    expect(highlight(wrapper)).toBe('b');
    window.dispatchEvent(pointer('pointermove', 1, 0));
    await nextTask();
    await settle();
    expect(highlight(wrapper)).toBeUndefined();
  });
});
