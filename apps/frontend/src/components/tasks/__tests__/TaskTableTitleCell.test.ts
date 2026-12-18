import { afterEach, describe, expect, it, vi } from 'vitest';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';

import TaskTableTitleCell from '../TaskTableTitleCell.vue';

enableAutoUnmount(afterEach);

function mountCell(
  narrow: boolean,
  extra: { showBlockMarks?: boolean; blockers?: { id: string; seq_id: number }[] } = {},
) {
  return mount(TaskTableTitleCell, {
    props: {
      tenantDisplayId: 'acme',
      projectKey: 'ENG',
      seqId: 42,
      title: 'タイトル',
      priority: 'High',
      narrow,
      taskId: 't-42',
      ...extra,
    },
  });
}

describe('TaskTableTitleCell', () => {
  // TASK-524: 狭い形はセル全体を的にし、包含ブロックは <td> ではなくセルの中の div
  it('narrow なら relative の div・広げたリンク・compact のコピーのボタンを出す', () => {
    const wrapper = mountCell(true);
    const link = wrapper.get('a[data-task-seq-key]');

    expect(wrapper.classes()).toContain('relative');
    expect(link.classes()).toEqual(expect.arrayContaining(['after:absolute', 'after:inset-0']));
    const copy = wrapper.get('[data-task-id-copy]');
    expect(copy.classes()).toEqual(expect.arrayContaining(['relative', 'z-10']));
    expect(copy.find('[data-task-id-number]').text()).toBe('-42');
  });

  it('対照: narrow でなければセルを的にせず、ID のボタンも出さない', () => {
    const wrapper = mountCell(false);

    expect(wrapper.classes()).not.toContain('relative');
    expect(wrapper.get('a[data-task-seq-key]').classes()).not.toContain('after:absolute');
    expect(wrapper.find('[data-task-id-copy]').exists()).toBe(false);
  });

  it('リンクを押すと select が出て、ID を押してもコピーだけで出ない', async () => {
    const writeText = vi.fn(async () => {});
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
    const wrapper = mountCell(true);

    await wrapper.get('[data-task-id-copy]').trigger('click');
    await flushPromises();
    expect(writeText).toHaveBeenCalledWith('ENG-42');
    expect(wrapper.emitted('select')).toBeUndefined();

    await wrapper.get('a[data-task-seq-key]').trigger('click', { button: 0 });
    expect(wrapper.emitted('select')).toEqual([[42]]);
    delete (navigator as { clipboard?: unknown }).clipboard;
  });

  describe('ブロック関係のチップ', () => {
    const blockers = [
      { id: 'b-52', seq_id: 52 },
      { id: 'b-60', seq_id: 60 },
    ];
    it.each([true, false])(
      'narrow=%s でもチップを出し、押すと select ではなく editBlocking',
      async (narrow) => {
        const wrapper = mountCell(narrow, { showBlockMarks: true, blockers });
        const mark = wrapper.get('[data-task-block-mark="blocked"]');
        expect(mark.text()).toBe('ENG-52 ほか 1 件待ち');
        expect(mark.attributes('data-task-id')).toBe('t-42');
        await mark.trigger('click');
        expect(wrapper.emitted('editBlocking')).toEqual([[42]]);
        expect(wrapper.emitted('select')).toBeUndefined();
      },
    );
    it('narrow ではチップを的（after）より上に置く', () => {
      const wrapper = mountCell(true, { showBlockMarks: true, blockers });
      expect(wrapper.get('[data-task-block-mark]').element.parentElement!.className).toContain(
        'z-10',
      );
    });
    it('環境設定がオフならチップを出さない', () => {
      for (const narrow of [true, false])
        expect(
          mountCell(narrow, { showBlockMarks: false, blockers })
            .find('[data-task-block-mark]')
            .exists(),
        ).toBe(false);
    });
  });
});
