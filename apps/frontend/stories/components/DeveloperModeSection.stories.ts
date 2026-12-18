import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { expect, fn, userEvent, waitFor, within } from 'storybook/test';
import { createPinia, setActivePinia } from 'pinia';
import { provide } from 'vue';
import { QueryClient, VUE_QUERY_CLIENT } from '@tanstack/vue-query';

import DeveloperModeSection from '@/components/settings/DeveloperModeSection.vue';

const json = (data: unknown, status = 200) =>
  new Response(JSON.stringify(data), { status, headers: { 'Content-Type': 'application/json' } });

const me = (developer_mode: boolean) => ({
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
  developer_mode,
});

/** GET /me はその時点の値を、PATCH /me は送られた値を返す（アカウントに保存される流れ） */
function mockFetch(initial: boolean) {
  return () => {
    setActivePinia(createPinia());
    let current = initial;
    const original = globalThis.fetch;
    globalThis.fetch = fn().mockImplementation(async (req: Request) => {
      const { pathname } = new URL(req.url, 'http://localhost');
      if (!pathname.endsWith('/v1/auth/me')) return json({ message: 'not-found' }, 404);
      if (req.method === 'PATCH') {
        current = ((await req.json()) as { developer_mode: boolean }).developer_mode;
      }
      return json(me(current));
    });
    return () => {
      globalThis.fetch = original;
    };
  };
}

/**
 * 開発者モードの切り替え。環境設定（この端末だけ）と違い、アカウントに保存して端末をまたいで引き継ぐ。
 * 表示はサーバーの応答で変わる。
 */
const meta = {
  title: 'Components/DeveloperModeSection',
  component: DeveloperModeSection,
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
} satisfies Meta<typeof DeveloperModeSection>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Disabled: Story = {
  name: '無効（既定）',
  beforeEach: mockFetch(false),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByText(/アカウントに保存され/)).toBeInTheDocument();
    const toggle = await canvas.findByRole('switch', { name: '開発者モード' });
    await waitFor(() => expect(toggle).toBeEnabled());
    await expect(toggle).toHaveAttribute('aria-checked', 'false');

    await userEvent.click(toggle);
    await waitFor(() => expect(toggle).toHaveAttribute('aria-checked', 'true'));
    await expect(canvas.queryByRole('alert')).toBeNull();
  },
};

export const Enabled: Story = {
  name: '有効',
  beforeEach: mockFetch(true),
  play: async ({ canvasElement }) => {
    const toggle = await within(canvasElement).findByRole('switch', { name: '開発者モード' });
    await waitFor(() => expect(toggle).toHaveAttribute('aria-checked', 'true'));
  },
};
