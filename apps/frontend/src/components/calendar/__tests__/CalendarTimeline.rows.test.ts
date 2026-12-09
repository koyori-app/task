// 帯を動かす間の再計算を、動かしたタスクの載る行に絞る（TASK-626）。50 人・1000 タスクで、
// 一歩ごとにレーン配置を作り直した行の数（pack の呼び数）と負荷の計算に入れたタスクの数を数え、
// 動かした後の姿が「初めからその日付で描いた姿」と同じこと、取り消しで元に戻ること、フォーカスが
// 動かしている帯に残ることを確かめる。時間では縛らない（数えるだけ）
import { afterEach, describe, expect, it, vi } from 'vitest';
import { mount } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { defineComponent, h } from 'vue';
import type { components } from '@/generated/api';

const counts = vi.hoisted(() => ({ pack: 0, loadTasks: 0 }));
vi.mock('@/lib/api-vue-query', () => ({ fetchClient: { PUT: vi.fn() } }));
vi.mock('@/lib/calendar/timeline', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/lib/calendar/timeline')>();
  return {
    ...actual,
    pack: ((items) => {
      counts.pack += 1;
      return actual.pack(items);
    }) as typeof actual.pack,
  };
});
vi.mock('@/lib/calendar/load', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/lib/calendar/load')>();
  return {
    ...actual,
    dailyLoadByMember: ((tasks, timeZone, today) => {
      counts.loadTasks += tasks.length;
      return actual.dailyLoadByMember(tasks, timeZone, today);
    }) as typeof actual.dailyLoadByMember,
  };
});

import CalendarTimeline from '../CalendarTimeline.vue';
import { addDays } from '@/lib/calendar/timeline';

type ScheduleTask = components['schemas']['ScheduleTask'];
const FROM = '2026-10-12';
const members = Array.from({ length: 50 }, (_, i) => ({ id: `u-${i}`, username: `user${i}` }));

/** 1000 件。担当は 1 人が基本で、10 件に 1 件は 2 人、25 件に 1 件は担当なし */
function makeTasks(): ScheduleTask[] {
  return Array.from({ length: 1000 }, (_, i) => {
    const start = addDays(FROM, i % 10);
    const assignees =
      i % 25 === 0
        ? []
        : i % 10 === 0
          ? [
              { user_id: `u-${i % 50}`, role: 'primary' },
              { user_id: `u-${(i + 1) % 50}`, role: 'sub' },
            ]
          : [{ user_id: `u-${i % 50}`, role: 'primary' }];
    return {
      id: `t-${i}`,
      seq_id: i,
      seq_key: `ENG-${i}`,
      title: `タスク ${i}`,
      project: { id: 'p-1', key: 'ENG', name: 'Engineering', is_personal: false },
      status: { id: 's-1', name: 'Todo', color: '#888', is_done_state: false },
      priority: 'Medium',
      progress_pct: 0,
      logged_minutes: 0,
      planned_start_on: start,
      soft_deadline: `${addDays(start, 3 + (i % 4))}T00:00:00Z`,
      estimated_minutes: 120 + (i % 4) * 120,
      assignees,
    } as ScheduleTask;
  });
}

let wrapper: ReturnType<typeof mount> | undefined;
afterEach(() => {
  wrapper?.unmount();
  wrapper = undefined;
  document.body.innerHTML = '';
});

function mountTimeline(tasks: ScheduleTask[], target: HTMLElement = document.body) {
  const Host = defineComponent(
    () => () =>
      h(CalendarTimeline, {
        from: FROM,
        today: '2026-10-14',
        timeZone: 'UTC',
        tenantSlug: 'acme',
        tenantId: 'tenant-1',
        tasks,
        members,
      }),
  );
  return mount(Host, {
    attachTo: target,
    global: { plugins: [[VueQueryPlugin, { queryClient: new QueryClient() }]] },
  });
}

/** 行ごとの帯（タスクと位置）と山（読み上げ文言）。見え方の比べに使う */
function snapshot(root: ParentNode) {
  return [...root.querySelectorAll<HTMLElement>('[data-member-row]')].map((row) => ({
    row: row.dataset.memberRow,
    rows: row.style.gridTemplateRows,
    entries: [...row.querySelectorAll<HTMLElement>('[data-task-id]')].map(
      (e) => `${e.dataset.taskId} ${e.getAttribute('style')}`,
    ),
    loads: [...row.querySelectorAll('[data-load-date]')].map((e) => e.getAttribute('aria-label')),
  }));
}

/** そのタスクの開始予定日を初めから動かして描いた姿 */
function expectedAfterMove(tasks: ScheduleTask[], id: string, start: string) {
  // 文書の外に描いて比べる（動かしている方の行と混ぜない）
  const target = document.createElement('div');
  const host = mountTimeline(
    tasks.map((t) => (t.id === id ? { ...t, planned_start_on: start } : t)),
    target,
  );
  const snap = snapshot(target);
  host.unmount();
  return snap;
}

async function step(bar: HTMLElement, key: string) {
  const before = { ...counts };
  const t0 = performance.now();
  bar.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true }));
  await new Promise((r) => setTimeout(r));
  const ms = performance.now() - t0;
  return { pack: counts.pack - before.pack, loadTasks: counts.loadTasks - before.loadTasks, ms };
}

describe.each([
  ['担当 1 人', 't-7', 'u-7', 1],
  ['担当 2 人', 't-10', 'u-10', 2],
  ['担当なし', 't-25', '__unassigned__', 1],
])('CalendarTimeline の帯を動かす間の再計算（%s）', (_, id, rowId, rowsTouched) => {
  it('動かしたタスクの載る行だけを作り直し、姿・取り消し・フォーカスは変わらない', async () => {
    const tasks = makeTasks();
    const original = tasks.find((t) => t.id === id)!;
    wrapper = mountTimeline(tasks);
    const initial = snapshot(document.body);
    const bar = document.querySelector<HTMLElement>(
      `[data-member-row="${rowId}"] [data-task-id="${id}"]`,
    )!;
    bar.focus();

    const steps = [];
    for (let i = 0; i < 3; i++) steps.push(await step(bar, 'ArrowRight'));
    // eslint-disable-next-line no-console
    console.log(`ROWS ${id} ${JSON.stringify(steps)}`);
    for (const s of steps) expect(s.pack).toBe(rowsTouched);
    expect(document.activeElement).toBe(bar);
    const moved = snapshot(document.body);
    expect(moved).toEqual(expectedAfterMove(tasks, id, addDays(original.planned_start_on!, 3)));

    // 取り消し: 動かす前の結果をそのまま使う（作り直さない）
    const cancel = await step(bar, 'Escape');
    expect(cancel.pack).toBe(0);
    expect(snapshot(document.body)).toEqual(initial);
    expect(document.activeElement).toBe(bar);
  });
});
