import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { expect, fireEvent, waitFor, within } from 'storybook/test';
import { createPinia, setActivePinia } from 'pinia';

import IdCopyMenu from '@/components/IdCopyMenu.vue';
import UserAvatar from '@/components/UserAvatar.vue';
import { idCopyMenu } from '@/composables/useIdCopyMenu';
import { useAuthStore } from '@/stores/auth';

/**
 * 開発者モードの ID のコピー。アバター（とサイドバーのプロジェクトの見出し）を右クリックすると、
 * 画面に 1 つだけ置いたメニューが開く。開発者モードが無効ならブラウザの標準のメニューのまま。
 */
const meta = {
  title: 'Components/IdCopyMenu',
  component: IdCopyMenu,
  parameters: { a11y: { test: 'error' } },
  beforeEach: () => {
    setActivePinia(createPinia());
    useAuthStore().setUser({
      id: '00000000-0000-4000-8000-00000000000a',
      email: 'yupix@example.com',
      username: 'yupix',
      email_verified: true,
      is_admin: false,
      is_suspended: false,
      totp_enabled: false,
      developer_mode: true,
    });
    return () => {
      idCopyMenu.value = null;
    };
  },
  render: () => ({
    components: { IdCopyMenu, UserAvatar },
    setup: () => ({
      user: { id: '00000000-0000-4000-8000-00000000000b', username: 'alice' },
    }),
    template: '<div class="p-6"><UserAvatar :user="user" /><IdCopyMenu /></div>',
  }),
} satisfies Meta<typeof IdCopyMenu>;

export default meta;
type Story = StoryObj<typeof meta>;

export const OnAvatar: Story = {
  name: 'アバターの右クリック',
  play: async ({ canvasElement }) => {
    const avatar = within(canvasElement).getByRole('img', { name: 'alice' });
    await fireEvent.contextMenu(avatar, { clientX: 40, clientY: 40 });
    const menu = await within(document.body).findByRole('menu', { name: 'alice のメニュー' });
    await waitFor(() =>
      expect(within(menu).getByRole('menuitem', { name: 'ユーザー ID をコピー' })).toBeVisible(),
    );
  },
};
