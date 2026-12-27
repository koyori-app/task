import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { expect, fn, userEvent, waitFor, within } from 'storybook/test';
import { createPinia, setActivePinia } from 'pinia';
import { provide } from 'vue';
import { QueryClient, VUE_QUERY_CLIENT } from '@tanstack/vue-query';

import ReviewSettingsSection from '@/components/settings/ReviewSettingsSection.vue';

const json = (data: unknown, status = 200) =>
  new Response(JSON.stringify(data), { status, headers: { 'Content-Type': 'application/json' } });

const me = (review_auto_approve: boolean, review_auto_request_changes: boolean) => ({
  id: '00000000-0000-4000-8000-00000000000a',
  username: 'yupix',
  email: 'yupix@example.com',
  email_verified: true,
  is_admin: false,
  is_suspended: false,
  totp_enabled: false,
  has_password: true,
  bio: null,
  avatar_url: null,
  developer_mode: false,
  review_auto_approve,
  review_auto_request_changes,
});

/** GET /me はその時点の値を、PATCH /me は送られた値を返す（アカウントに保存される流れ） */
function mockFetch(initial: { approve: boolean; requestChanges: boolean }) {
  return () => {
    setActivePinia(createPinia());
    let current = initial;
    const original = globalThis.fetch;
    globalThis.fetch = fn().mockImplementation(async (req: Request) => {
      const { pathname } = new URL(req.url, 'http://localhost');
      if (!pathname.endsWith('/v1/auth/me')) return json({ message: 'not-found' }, 404);
      if (req.method === 'PATCH') {
        const body = (await req.json()) as {
          review_auto_approve?: boolean;
          review_auto_request_changes?: boolean;
        };
        current = {
          approve: body.review_auto_approve ?? current.approve,
          requestChanges: body.review_auto_request_changes ?? current.requestChanges,
        };
      }
      return json(me(current.approve, current.requestChanges));
    });
    return () => {
      globalThis.fetch = original;
    };
  };
}

/**
 * 本人名義の自動の承認・変更要求の切り替え。アカウントに保存し、GitHub・Forgejo の
 * 全プロジェクトに共通で効く。表示はサーバーの応答で変わる。
 */
const meta = {
  title: 'Components/ReviewSettingsSection',
  component: ReviewSettingsSection,
  parameters: { a11y: { test: 'error' } },
  decorators: [
    () => ({
      setup() {
        provide(
          VUE_QUERY_CLIENT,
          new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } }),
        );
      },
      template: '<div class="max-w-2xl p-6"><story /></div>',
    }),
  ],
} satisfies Meta<typeof ReviewSettingsSection>;

export default meta;
type Story = StoryObj<typeof meta>;

export const ApproveOff: Story = {
  name: '承認だけ OFF',
  beforeEach: mockFetch({ approve: false, requestChanges: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByText(/GitHub・Forgejo の全プロジェクト/)).toBeInTheDocument();
    const request = await canvas.findByRole('switch', { name: '変更を自動で要求する' });
    const approve = await canvas.findByRole('switch', { name: '自動で承認する' });
    await waitFor(() => expect(approve).toBeEnabled());
    await expect(request).toHaveAttribute('aria-checked', 'true');
    await expect(approve).toHaveAttribute('aria-checked', 'false');

    await userEvent.click(approve);
    await waitFor(() => expect(approve).toHaveAttribute('aria-checked', 'true'));
    await userEvent.click(request);
    await waitFor(() => expect(request).toHaveAttribute('aria-checked', 'false'));
    await expect(canvas.queryByRole('alert')).toBeNull();
  },
};
