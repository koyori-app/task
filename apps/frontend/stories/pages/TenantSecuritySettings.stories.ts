import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { QueryClient, VUE_QUERY_CLIENT } from '@tanstack/vue-query';
import { createPinia, setActivePinia } from 'pinia';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { provide } from 'vue';

import TenantSecurityPage from '@/pages/@tenant/settings/security/+Page.vue';

const TENANT_UUID = '11111111-1111-1111-1111-111111111111';

const sampleTenant = {
  id: TENANT_UUID,
  display_id: 'acme-inc',
  name: 'Acme Inc',
  description: '',
  icon_url: '',
  owner_id: '00000000-0000-0000-0000-000000000002',
  drive_quota_bytes: null,
  require_2fa: false,
  membership: 'Owner',
  member_role: null,
};

const jsonResponse = (data: unknown, status = 200) =>
  new Response(JSON.stringify(data), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });

type MockOptions = {
  tenant?: { require_2fa?: boolean; membership?: 'Member'; member_role?: 'Admin' | 'Member' };
  /** 直近の本人確認が無い */
  staleAuth?: boolean;
  /** 操作する本人が 2FA を設定していない */
  needs2fa?: boolean;
};

/** 送った操作。mock 側が Request を読み切るので、中身はここに控える。 */
let writes: { path: string; body: unknown }[] = [];

function mockFetch(options: MockOptions = {}) {
  return () => {
    const original = globalThis.fetch;
    writes = [];
    globalThis.fetch = async (input, init) => {
      const request = new Request(input, init);
      const path = new URL(request.url).pathname;
      if (!path.includes('/v1/')) return original(input, init);
      if (path.endsWith('/v1/tenants')) {
        return jsonResponse([{ ...sampleTenant, ...options.tenant }]);
      }
      if (path.endsWith('/v1/auth/reauth')) {
        const fresh = !options.staleAuth;
        return jsonResponse({
          fresh,
          expires_at: null,
          remaining_secs: fresh ? 300 : null,
          window_secs: 300,
          methods: { password: true, passkey: false, oauth: [] },
        });
      }
      if (path.endsWith('/require-2fa') || path.endsWith('/revoke-all')) {
        const body = await request.json();
        writes.push({ path, body });
        if (options.needs2fa) return jsonResponse({ message: '2fa-setup-required' }, 403);
        if (path.endsWith('/revoke-all')) return new Response(null, { status: 204 });
        return jsonResponse({ ...sampleTenant, ...options.tenant, require_2fa: body.enabled });
      }
      return jsonResponse([]);
    };
    return () => {
      globalThis.fetch = original;
    };
  };
}

const meta = {
  title: 'Pages/TenantSecuritySettings',
  component: TenantSecurityPage,
  tags: ['autodocs'],
  parameters: {
    layout: 'fullscreen',
    docs: {
      description: {
        component:
          'テナント設定のセキュリティページ。オーナーと Admin が、2 段階認証の必須化の切り替えと API トークンの一括失効を行う。どちらも直前の本人確認が要る。',
      },
    },
  },
  decorators: [
    () => ({
      setup() {
        setActivePinia(createPinia());
        provide(
          VUE_QUERY_CLIENT,
          new QueryClient({
            defaultOptions: {
              queries: { retry: false, gcTime: 0, staleTime: 0 },
              mutations: { retry: false },
            },
          }),
        );
        provide('vike-vue:usePageContext', {
          urlPathname: '/acme-inc/settings/security',
          routeParams: { tenant: 'acme-inc' },
        });
      },
      template: '<story />',
    }),
  ],
} satisfies Meta<typeof TenantSecurityPage>;

export default meta;
type Story = StoryObj<typeof meta>;

const findSwitch = (canvasElement: HTMLElement) =>
  within(canvasElement).findByRole('switch', { name: '2 段階認証を必須にする' });

export const Default: Story = {
  name: '必須にしていない',
  beforeEach: mockFetch(),
  play: async ({ canvasElement }) => {
    await expect(await findSwitch(canvasElement)).toHaveAttribute('aria-checked', 'false');
  },
};

export const Required: Story = {
  name: '必須にしている（Admin の表示）',
  beforeEach: mockFetch({
    tenant: { require_2fa: true, membership: 'Member', member_role: 'Admin' },
  }),
  play: async ({ canvasElement }) => {
    await expect(await findSwitch(canvasElement)).toHaveAttribute('aria-checked', 'true');
  },
};

export const EnableAfterConfirm: Story = {
  name: '有効化は確認してから送る',
  beforeEach: mockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    const toggle = await findSwitch(canvasElement);
    await user.click(toggle);

    const dialog = within(
      await canvas.findByRole('dialog', { name: '2 段階認証を必須にしますか？' }),
    );
    await expect(writes).toHaveLength(0);
    await user.click(dialog.getByRole('button', { name: '必須にする' }));

    await expect(canvas.findByText('2 段階認証を必須にしました。')).resolves.toBeInTheDocument();
    await expect(toggle).toHaveAttribute('aria-checked', 'true');
    await expect(writes.map((write) => write.body)).toEqual([{ enabled: true }]);
    await expect(writes[0]!.path).toContain(`/v1/tenants/${TENANT_UUID}/require-2fa`);
  },
};

export const RevokeAfterConfirm: Story = {
  name: '一括失効は確認してから送る',
  beforeEach: mockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await user.click(await canvas.findByRole('button', { name: 'すべて失効' }));

    const dialog = within(
      await canvas.findByRole('dialog', {
        name: 'このテナントの API トークンをすべて失効しますか？',
      }),
    );
    await expect(writes).toHaveLength(0);
    await user.click(dialog.getByRole('button', { name: 'すべて失効' }));

    await expect(canvas.findByText('API トークンを失効しました。')).resolves.toBeInTheDocument();
    await expect(writes.map((write) => write.body)).toEqual([{ confirm_tenant_id: TENANT_UUID }]);
  },
};

export const NeedsOwn2fa: Story = {
  name: '本人に 2 段階認証が無い',
  beforeEach: mockFetch({ needs2fa: true, tenant: { require_2fa: true } }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const toggle = await findSwitch(canvasElement);
    await userEvent.click(toggle);

    await expect(
      canvas.findByRole('link', { name: '2 段階認証を設定する' }),
    ).resolves.toHaveAttribute('href', '/settings/security');
    await expect(toggle).toHaveAttribute('aria-checked', 'true');
  },
};

/** 本人確認の dialog は確認の dialog の上に開き、取り消すと確認に戻る。 */
export const CancelReauth: Story = {
  name: '本人確認を取り消すと確認に戻る',
  beforeEach: mockFetch({ staleAuth: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await user.click(await findSwitch(canvasElement));
    await user.click(await canvas.findByRole('button', { name: '必須にする' }));

    const reauth = within(await canvas.findByRole('dialog', { name: '本人確認' }));
    await waitFor(() =>
      expect(reauth.getByText(/テナントのセキュリティを変更する前に/)).toBeVisible(),
    );
    await user.click(reauth.getByRole('button', { name: 'キャンセル' }));

    await waitFor(() =>
      expect(canvas.queryByRole('dialog', { name: '本人確認' })).not.toBeInTheDocument(),
    );
    await waitFor(() => expect(canvas.getByRole('button', { name: '必須にする' })).toBeEnabled());
    await expect(writes).toHaveLength(0);
    await expect(canvas.queryByRole('alert')).not.toBeInTheDocument();
  },
};

export const MemberCannotChange: Story = {
  name: 'Member には注記だけを出す',
  beforeEach: mockFetch({ tenant: { membership: 'Member', member_role: 'Member' } }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText(/テナントのオーナーと Admin だけ/)).resolves.toHaveAttribute(
      'role',
      'status',
    );
    await expect(canvas.queryByRole('switch')).not.toBeInTheDocument();
    await expect(canvas.queryByRole('button')).not.toBeInTheDocument();
  },
};
