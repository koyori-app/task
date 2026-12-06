import { afterEach, describe, expect, it, vi } from 'vitest';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';

import IdCopyMenu from '@/components/IdCopyMenu.vue';
import { idCopyMenu } from '@/composables/useIdCopyMenu';

vi.mock('@koyori-app/ui-vue', async (orig) => ({
  ...(await orig<typeof import('@koyori-app/ui-vue')>()),
  toast: { success: vi.fn(), error: vi.fn(), info: vi.fn(), dismiss: vi.fn() },
}));

enableAutoUnmount(afterEach);
afterEach(() => {
  idCopyMenu.value = null;
  vi.unstubAllGlobals();
});

const menuItems = (label: string) => [
  ...document.body.querySelectorAll<HTMLElement>(
    `[role="menu"][aria-label="${label}"] [role="menuitem"]:not([hidden])`,
  ),
];

describe('IdCopyMenu', () => {
  it.each([
    ['user', 'ユーザー ID をコピー'],
    ['project', 'プロジェクト ID をコピー'],
  ] as const)('%s の対象には「%s」を出す', async (kind, label) => {
    mount(IdCopyMenu, { attachTo: document.body });
    idCopyMenu.value = { kind, id: 'uuid-1', name: '対象', x: 10, y: 20, container: null };
    await flushPromises();

    expect(menuItems('対象 のメニュー').map((i) => i.textContent?.trim())).toEqual([label]);
  });

  it('選ぶと select を出し、UUID をコピーして閉じる', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    vi.stubGlobal('navigator', { clipboard: { writeText } });
    const wrapper = mount(IdCopyMenu, { attachTo: document.body });
    idCopyMenu.value = { kind: 'user', id: 'uuid-1', name: 'yupix', x: 10, y: 20, container: null };
    await flushPromises();

    menuItems('yupix のメニュー')[0]!.click();
    await flushPromises();

    expect(wrapper.emitted('select')).toHaveLength(1);
    expect(writeText).toHaveBeenCalledWith('uuid-1');
    expect(idCopyMenu.value).toBeNull();
  });

  it('dialog の中で開いたら、メニューを dialog の中に出す', async () => {
    // モーダルの dialog の外は inert になり、メニューを押せない
    const dialog = document.createElement('dialog');
    dialog.setAttribute('open', '');
    document.body.append(dialog);
    mount(IdCopyMenu, { attachTo: document.body });
    idCopyMenu.value = {
      kind: 'user',
      id: 'uuid-1',
      name: 'yupix',
      x: 10,
      y: 20,
      container: dialog,
    };
    await flushPromises();

    expect(dialog.querySelector('[role="menu"][aria-label="yupix のメニュー"]')).not.toBeNull();
    dialog.remove();
  });
});
