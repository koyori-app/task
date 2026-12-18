import { afterEach, describe, expect, it } from 'vitest';
import { defineComponent, h } from 'vue';
import { enableAutoUnmount, mount } from '@vue/test-utils';

import TaskBlockMark from '../TaskBlockMark.vue';

enableAutoUnmount(afterEach);

const blockers = (n: number) =>
  Array.from({ length: n }, (_, i) => ({ id: `b-${i}`, seq_id: 52 + i }));

function mountMark(props: { blockers?: { id: string; seq_id: number }[]; blockingCount?: number }) {
  return mount(TaskBlockMark, { props: { taskId: 't-1', seqId: 1, projectKey: 'ENG', ...props } });
}

describe('TaskBlockMark', () => {
  it('待ちも止めているも無ければ何も出さない', () => {
    expect(mountMark({ blockers: [], blockingCount: 0 }).html()).toBe('<!--v-if-->');
    expect(mountMark({}).html()).toBe('<!--v-if-->');
  });
  it('blocker が 1 件なら「ENG-52 待ち」', () => {
    const mark = mountMark({ blockers: blockers(1) }).get('[data-task-block-mark="blocked"]');
    expect(mark.text()).toBe('ENG-52 待ち');
    expect(mark.attributes()).toMatchObject({ 'data-task-id': 't-1', 'data-task-seq-id': '1' });
  });
  it('blocker が 8 件なら「ENG-52 ほか 7 件待ち」', () => {
    expect(mountMark({ blockers: blockers(8) }).text()).toBe('ENG-52 ほか 7 件待ち');
  });
  it('止めている件数を出す', () => {
    const w = mountMark({ blockingCount: 5 });
    expect(w.get('[data-task-block-mark="blocking"]').text()).toBe('5 件を止めている');
    expect(w.find('[data-task-block-mark="blocked"]').exists()).toBe(false);
  });
  it('両方あれば 2 つ並べる', () => {
    const marks = mountMark({ blockers: blockers(1), blockingCount: 2 }).findAll(
      '[data-task-block-mark]',
    );
    expect(marks.map((m) => m.attributes('data-task-block-mark'))).toEqual(['blocked', 'blocking']);
  });
  it('押すと edit を出し、親（行）へクリックを伝えない', async () => {
    let rowClicks = 0;
    const Host = defineComponent({
      setup: () => () =>
        h('div', { onClick: () => rowClicks++ }, [
          h(TaskBlockMark, {
            taskId: 't-1',
            seqId: 1,
            projectKey: 'ENG',
            blockers: blockers(1),
            blockingCount: 1,
          }),
        ]),
    });
    const w = mount(Host);
    for (const mark of w.findAll('[data-task-block-mark]')) await mark.trigger('click');
    expect(w.getComponent(TaskBlockMark).emitted('edit')).toEqual([[1], [1]]);
    expect(rowClicks).toBe(0);
  });
});
