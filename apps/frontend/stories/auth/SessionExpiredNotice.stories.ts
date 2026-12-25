import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { expect, within } from 'storybook/test';

import SessionExpiredNotice from '@/components/auth/SessionExpiredNotice.vue';

/** レイアウトの上に出す、セッション切れの帯 */
const meta = {
  title: 'Auth/SessionExpiredNotice',
  component: SessionExpiredNotice,
  parameters: { a11y: { test: 'error' } },
  args: { onHold: false },
} satisfies Meta<typeof SessionExpiredNotice>;
export default meta;
type Story = StoryObj<typeof meta>;

/** 2 秒後に /signin へ移動する */
export const Redirecting: Story = {};

/** 未保存の共同編集があり、移動を止めている。サインイン画面は新しいタブで開く */
export const OnHold: Story = {
  args: { onHold: true },
  play: async ({ canvasElement }) => {
    const link = within(canvasElement).getByRole('link', { name: 'サインイン画面を開く' });
    await expect(link).toHaveAttribute('target', '_blank');
    await expect(link).toHaveAttribute('href', '/signin');
  },
};
