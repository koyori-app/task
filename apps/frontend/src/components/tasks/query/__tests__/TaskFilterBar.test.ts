import { describe, it, expect } from 'vitest';
import { mount } from '@vue/test-utils';
import TaskFilterBar from '../TaskFilterBar.vue';
function setup(modelValue = '') {
  return mount(TaskFilterBar, {
    props: {
      modelValue,
      statuses: [
        { id: '1', name: 'Todo' },
        { id: '2', name: 'Done' },
      ],
      labels: [{ id: 'bug', name: '保留' }],
      members: [],
    },
  });
}
describe('filter buttons edit the expression', () => {
  it('adds multiple statuses as OR values', async () => {
    const w = setup();
    const item = (text: string) =>
      w.findAll('[role="menuitemcheckbox"]').find((e) => e.text() === text)!;
    await item('Todo').trigger('click');
    await w.setProps({ modelValue: w.emitted('update:modelValue')!.at(-1)![0] as string });
    await item('Done').trigger('click');
    expect(w.emitted('update:modelValue')!.at(-1)).toEqual(['status:Todo,Done']);
    w.unmount();
  });
  it('shows exclusions and gray active buttons', () => {
    const w = setup('-label:保留');
    expect(w.text()).toContain('ラベル: 保留以外');
    expect(
      w
        .findAll('*')
        .some((node) => node.classes().includes('[&>button]:[--button-background:var(--soft)]')),
    ).toBe(true);
    w.unmount();
  });
  it('uses one due value and separate archived/subtask flags', async () => {
    const w = setup('is:archived');
    await w
      .findAll('[role="menuitemradio"]')
      .find((e) => e.text() === '7 日以内')!
      .trigger('click');
    expect(w.emitted('update:modelValue')!.at(-1)).toEqual(['is:archived due:<7d']);
    await w
      .findAll('[role="menuitemcheckbox"]')
      .find((e) => e.text() === 'サブタスクだけ')!
      .trigger('click');
    expect(w.emitted('update:modelValue')!.at(-1)).toEqual(['is:archived is:subtask']);
    w.unmount();
  });
});

it('matches names without case and displays priority labels', async () => {
  const w = setup('status:done priority:HIGH');
  expect(w.text()).toContain('ステータス: Done');
  expect(w.text()).toContain('優先度: 高');
  await w
    .findAll('[role="menuitemcheckbox"]')
    .find((e) => e.text() === 'Done')!
    .trigger('click');
  expect(w.emitted('update:modelValue')!.at(-1)).toEqual(['priority:HIGH']);
  expect(
    w
      .findAll('[role="menuitemradio"]')
      .find((e) => e.text() === '指定なし')!
      .attributes('aria-checked'),
  ).toBe('true');
  w.unmount();
});

describe('buttons unselect what they show as selected', () => {
  const click = (w: ReturnType<typeof setup>, text: string) =>
    w
      .findAll('[role="menuitemcheckbox"]')
      .find((e) => e.text() === text)!
      .trigger('click');
  it.each([
    ['author:@ME', '自分が作成', ''],
    ['in:COMMENT', 'コメントだけを探す', ''],
    ['is:ARCHIVED', 'アーカイブ済み', ''],
  ])('removes %s via the %s button', async (expr, text, expected) => {
    const w = setup(expr);
    await click(w, text);
    expect(w.emitted('update:modelValue')!.at(-1)).toEqual([expected]);
    w.unmount();
  });
  it('does not treat author:me (without @) as myself, since the backend reads it as a username', async () => {
    const w = setup('author:me');
    const mine = w.findAll('[role="menuitemcheckbox"]').find((e) => e.text() === '自分が作成')!;
    expect(mine.attributes('aria-checked')).toBe('false');
    w.unmount();
  });
  it('removes the value from the second term of a repeated key', async () => {
    const w = setup('status:Todo status:Done');
    await click(w, 'Done');
    expect(w.emitted('update:modelValue')!.at(-1)).toEqual(['status:Todo']);
    w.unmount();
  });
  it('keeps the other values of a shared flag term', async () => {
    const w = setup('no:assignee,label');
    await click(w, 'ラベルなし');
    expect(w.emitted('update:modelValue')!.at(-1)).toEqual(['no:assignee']);
    w.unmount();
  });
});

describe('ブロック関係の段', () => {
  const item = (w: ReturnType<typeof setup>, text: string) =>
    w.findAll('[role="menuitemcheckbox"]').find((e) => e.text() === text)!;
  it('その他に「ブロック関係」の見出しと 3 項目を出す', () => {
    const w = setup('');
    expect(w.text()).toContain('ブロック関係');
    for (const text of ['着手できる', 'ブロック中', '他を止めている'])
      expect(item(w, text).exists()).toBe(true);
    w.unmount();
  });
  it('-is:blocked は「以外」を付けずに「着手できる」と出し、チェックが付く', () => {
    const w = setup('-is:blocked');
    expect(w.text()).toContain('その他: 着手できる');
    expect(w.text()).not.toContain('以外');
    expect(item(w, '着手できる').attributes('aria-checked')).toBe('true');
    expect(item(w, 'ブロック中').attributes('aria-checked')).toBe('false');
    w.unmount();
  });
  it('複数選んだら件数を出す', () => {
    const w = setup('-is:blocked is:blocking');
    expect(w.text()).toContain('その他: 2 件');
    w.unmount();
  });
  it('既定の -is:blocked の後ろに足した除外も数える', () => {
    const w = setup('-is:blocked -is:archived');
    expect(w.text()).toContain('その他: 2 件');
    w.unmount();
  });
  it('着手できるからブロック中へ切り替えると -is:blocked を外して is:blocked にする', async () => {
    const w = setup('label:保留 -is:blocked');
    await item(w, 'ブロック中').trigger('click');
    expect(w.emitted('update:modelValue')!.at(-1)).toEqual(['label:保留 is:blocked']);
    await w.setProps({ modelValue: 'label:保留 is:blocked' });
    await item(w, '着手できる').trigger('click');
    expect(w.emitted('update:modelValue')!.at(-1)).toEqual(['label:保留 -is:blocked']);
    w.unmount();
  });
  it('他を止めているを付け外しする', async () => {
    const w = setup('-is:blocked');
    await item(w, '他を止めている').trigger('click');
    expect(w.emitted('update:modelValue')!.at(-1)).toEqual(['-is:blocked is:blocking']);
    await w.setProps({ modelValue: '-is:blocked is:blocking' });
    await item(w, '他を止めている').trigger('click');
    expect(w.emitted('update:modelValue')!.at(-1)).toEqual(['-is:blocked']);
    w.unmount();
  });
});

describe('作成のしかたの段', () => {
  const item = (w: ReturnType<typeof setup>, text: string) =>
    w.findAll('[role="menuitemcheckbox"]').find((e) => e.text() === text)!;
  it('その他に「作成のしかた」の見出しと 2 項目を出す', () => {
    const w = setup('');
    expect(w.text()).toContain('作成のしかた');
    for (const text of ['画面で作成・記録なし', '自動で作成'])
      expect(item(w, text).exists()).toBe(true);
    w.unmount();
  });
  it('自動で作成を選ぶと is:automated を足し、画面で作成・記録なしで -is:automated に入れ替える', async () => {
    const w = setup('label:保留');
    await item(w, '自動で作成').trigger('click');
    expect(w.emitted('update:modelValue')!.at(-1)).toEqual(['label:保留 is:automated']);
    await w.setProps({ modelValue: 'label:保留 is:automated' });
    expect(w.text()).toContain('その他: 自動で作成');
    await item(w, '画面で作成・記録なし').trigger('click');
    expect(w.emitted('update:modelValue')!.at(-1)).toEqual(['label:保留 -is:automated']);
    w.unmount();
  });
  it('-is:automated は「以外」を付けずに「画面で作成・記録なし」と出す', () => {
    const w = setup('-is:automated');
    expect(w.text()).toContain('その他: 画面で作成・記録なし');
    expect(w.text()).not.toContain('automated以外');
    expect(item(w, '画面で作成・記録なし').attributes('aria-checked')).toBe('true');
    expect(item(w, '自動で作成').attributes('aria-checked')).toBe('false');
    w.unmount();
  });
  it('既定の -is:blocked と並べると件数を出す', () => {
    const w = setup('-is:blocked -is:automated');
    expect(w.text()).toContain('その他: 2 件');
    w.unmount();
  });
});
