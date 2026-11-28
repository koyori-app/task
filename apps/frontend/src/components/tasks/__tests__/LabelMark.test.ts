import { mount } from '@vue/test-utils';
import { describe, expect, it } from 'vitest';

import LabelMark from '../LabelMark.vue';

function dot(wrapper: ReturnType<typeof mount>) {
  return wrapper.find('.rounded-full');
}

describe('LabelMark', () => {
  it('絵文字も持つラベルは画像を優先する', () => {
    const icon_url = '/label.png';
    const wrapper = mount(LabelMark, {
      props: { label: { color: '#e11d48', icon_url, icon_emoji: '🐛' } },
    });
    expect(wrapper.get('img').attributes()).toMatchObject({
      src: icon_url,
      alt: '',
      'aria-hidden': 'true',
    });
    expect(wrapper.text()).toBe('');
    expect(dot(wrapper).exists()).toBe(false);
  });

  it.each(['🐛', null])(
    '画像の読み込みに失敗すると代わりの表示に切り替える（絵文字 %s）',
    async (icon_emoji) => {
      const label = { color: '#e11d48', icon_url: '/missing.png', icon_emoji };
      const wrapper = mount(LabelMark, { props: { label } });
      await wrapper.get('img').trigger('error');
      expect(wrapper.find('img').exists()).toBe(false);
      expect(wrapper.text()).toBe(icon_emoji ?? '');
      expect(dot(wrapper).exists()).toBe(icon_emoji === null);

      await wrapper.setProps({ label: { ...label, icon_url: '/new.png' } });
      expect(wrapper.get('img').attributes('src')).toBe('/new.png');
    },
  );

  it.each([undefined, null, ''])('画像 URL が %s なら絵文字を出す', (icon_url) => {
    const wrapper = mount(LabelMark, {
      props: { label: { color: '#e11d48', icon_url, icon_emoji: '🫟' } },
    });
    expect(wrapper.find('img').exists()).toBe(false);
    expect(wrapper.text()).toBe('🫟');
    expect(wrapper.attributes('aria-hidden')).toBe('true');
    expect(dot(wrapper).exists()).toBe(false);
  });

  it.each([
    ['無い', {}],
    ['null', { icon_url: null, icon_emoji: null }],
    ['空文字', { icon_url: '', icon_emoji: '' }],
  ])('絵文字が%sラベルは色の丸を出す', (_, extra) => {
    const wrapper = mount(LabelMark, { props: { label: { color: '#e11d48', ...extra } } });
    expect(wrapper.text()).toBe('');
    expect(wrapper.find('img').exists()).toBe(false);
    expect(dot(wrapper).exists()).toBe(true);
    expect(dot(wrapper).attributes('style')).toContain('background-color');
    expect(dot(wrapper).attributes('aria-hidden')).toBe('true');
  });
});
