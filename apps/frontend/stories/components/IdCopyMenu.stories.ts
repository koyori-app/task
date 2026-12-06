import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { expect, fireEvent, waitFor, within } from 'storybook/test';
import { Dialog } from '@koyori-app/ui-vue';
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

/** モーダルの Dialog の外は inert なので、メニューは Dialog の中に出て、項目へフォーカスが移る */
export const InModalDialog: Story = {
  name: 'モーダルの Dialog の中のアバター',
  render: () => ({
    components: { Dialog, IdCopyMenu, UserAvatar },
    setup: () => ({
      user: { id: '00000000-0000-4000-8000-00000000000b', username: 'alice' },
    }),
    template:
      '<Dialog :open="true" title="タスクの詳細"><UserAvatar :user="user" /></Dialog><IdCopyMenu />',
  }),
  play: async () => {
    const dialog = await within(document.body).findByRole('dialog', { name: 'タスクの詳細' });
    await fireEvent.contextMenu(within(dialog).getByRole('img', { name: 'alice' }), {
      clientX: 40,
      clientY: 40,
    });
    const item = await within(dialog).findByRole('menuitem', { name: 'ユーザー ID をコピー' });
    await waitFor(() => expect(item).toHaveFocus());
  },
};
