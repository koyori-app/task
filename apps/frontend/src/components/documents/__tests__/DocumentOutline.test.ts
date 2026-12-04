import { mount } from '@vue/test-utils';
import { expect, it } from 'vitest';
import DocumentOutline from '../DocumentOutline.vue';

const items = [
  { level: 2, text: '概要', pos: 1 },
  { level: 3, text: '詳細', pos: 10 },
  { level: 2, text: 'まとめ', pos: 20 },
];

it('いま読んでいる見出しだけに aria-current を付け、いちばん浅い見出しを字下げの基準にする', async () => {
  const wrapper = mount(DocumentOutline, { props: { items, active: 1 } });
  const buttons = wrapper.findAll('button');
  expect(buttons.map((b) => b.attributes('aria-current'))).toEqual([
    undefined,
    'location',
    undefined,
  ]);
  expect(buttons[0]!.attributes('style')).toContain('padding-inline-start: 0.75rem');
  expect(buttons[1]!.attributes('style')).toContain('padding-inline-start: 1.5rem');
  await buttons[2]!.trigger('click');
  expect(wrapper.emitted('select')?.[0]).toEqual([items[2]]);
});

it('見出しが無ければ何も出さない', () => {
  expect(mount(DocumentOutline, { props: { items: [] } }).html()).toBe('<!--v-if-->');
});
