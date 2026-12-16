import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { QueryClient, VUE_QUERY_CLIENT } from '@tanstack/vue-query';
import { createPinia, setActivePinia } from 'pinia';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { provide } from 'vue';

import TenantAuditLogsPage from '@/pages/@tenant/settings/audit-logs/+Page.vue';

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

const USER_AGENT =
  'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36';
const person = (id: string, username: string, account_kind = 'human') => ({
  id,
  username,
  account_kind,
  avatar_url: null,
});

let sequence = 0;
const log = (action: string, resource_type: string, overrides: Record<string, unknown> = {}) => {
  sequence += 1;
  return {
    id: `log-${sequence}`,
    actor_id: 'u-1',
    actor_type: 'user',
    actor: person('u-1', 'hanako.yamada'),
    action,
    resource_type,
    resource_id: '22222222-2222-4222-8222-222222222222',
    resource_user: null,
    tenant_id: TENANT_UUID,
    metadata: null,
    ip_address: '203.0.113.42',
    user_agent: USER_AGENT,
    created_at: new Date(Date.UTC(2026, 11, 16, 3, 0) - sequence * 3_600_000).toISOString(),
    ...overrides,
  };
};

const FIRST_PAGE = [
  log('tenant.member.role.change', 'user', {
    metadata: { username: 'daisuke.sato', before: 'Member', after: 'Admin' },
  }),
  log('tenant.update', 'tenant', {
    metadata: { changed_fields: ['name', 'icon_url'], before: {}, after: {} },
  }),
  log('tenant.drive_quota.update', 'tenant', {
    metadata: { before: null, after: 10_737_418_240 },
  }),
  log('tenant.invitation.create', 'tenant_invitation', {
    metadata: { email: 'a.very.long.address.for.wrapping@subdomain.example.com', role: 'Member' },
  }),
  log('bot.created', 'bot', {
    resource_user: person('b-1', 'release-bot', 'bot'),
    ip_address: null,
    user_agent: null,
  }),
];
const SECOND_PAGE = [
  log('tenant.require_2fa.update', 'tenant', {
    actor_id: null,
    actor: null,
    metadata: { before: false, after: true },
  }),
];

const jsonResponse = (data: unknown, status = 200) =>
  new Response(JSON.stringify(data), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });

type MockOptions = {
  tenant?: { membership?: 'Member'; member_role?: 'Admin' | 'Member' };
  empty?: boolean;
  fail?: boolean;
};

let auditRequests = 0;

function mockFetch(options: MockOptions = {}) {
  return () => {
    const original = globalThis.fetch;
    auditRequests = 0;
    globalThis.fetch = async (input, init) => {
      const request = new Request(input, init);
      const url = new URL(request.url);
      if (!url.pathname.includes('/v1/')) return original(input, init);
      if (url.pathname.endsWith('/v1/tenants')) {
        return jsonResponse([{ ...sampleTenant, ...options.tenant }]);
      }
      if (url.pathname.endsWith('/audit-logs')) {
        auditRequests += 1;
        if (options.fail) return jsonResponse({ message: 'internal-error' }, 500);
        if (options.empty) return jsonResponse({ logs: [] });
        return url.searchParams.has('cursor')
          ? jsonResponse({ logs: SECOND_PAGE })
          : jsonResponse({ logs: FIRST_PAGE, next_cursor: 'next' });
      }
      return jsonResponse([]);
    };
    return () => {
      globalThis.fetch = original;
    };
  };
}

const meta = {
  title: 'Pages/TenantAuditLogs',
  component: TenantAuditLogsPage,
  tags: ['autodocs'],
  parameters: {
    layout: 'fullscreen',
    docs: {
      description: {
        component:
          'テナント設定の監査ログのページ。オーナーと Admin が、テナントの管理操作と BOT の操作を新しい順に読む。',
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
            defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 } },
          }),
        );
        provide('vike-vue:usePageContext', {
          urlPathname: '/acme-inc/settings/audit-logs',
          routeParams: { tenant: 'acme-inc' },
        });
      },
      template: '<story />',
    }),
  ],
} satisfies Meta<typeof TenantAuditLogsPage>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Default: Story = {
  name: '一覧',
  beforeEach: mockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('Member → Admin')).resolves.toBeInTheDocument();
    await expect(canvas.getAllByRole('listitem')).toHaveLength(FIRST_PAGE.length);
  },
};

export const LoadMore: Story = {
  name: '続きを読み込む',
  beforeEach: mockFetch({ tenant: { membership: 'Member', member_role: 'Admin' } }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(await canvas.findByRole('button', { name: 'さらに読み込む' }));
    await waitFor(() =>
      expect(canvas.getAllByRole('listitem')).toHaveLength(FIRST_PAGE.length + SECOND_PAGE.length),
    );
    await expect(canvas.getByText('システム')).toBeInTheDocument();
    await expect(canvas.queryByRole('button', { name: 'さらに読み込む' })).not.toBeInTheDocument();
  },
};

/** 長いメールアドレスと User-Agent を折り返し、横にはみ出さない。 */
export const Narrow: Story = {
  name: '狭い幅で折り返す',
  beforeEach: mockFetch(),
  decorators: [() => ({ template: '<div style="width: 320px"><story /></div>' })],
  play: async ({ canvasElement }) => {
    const list = await within(canvasElement).findByRole('list');
    await expect(list.scrollWidth).toBeLessThanOrEqual(list.clientWidth);
  },
};

export const Empty: Story = {
  name: '記録が無い',
  beforeEach: mockFetch({ empty: true }),
  play: async ({ canvasElement }) => {
    await expect(
      within(canvasElement).findByText('記録はまだありません。'),
    ).resolves.toBeInTheDocument();
  },
};

export const LoadError: Story = {
  name: '読み込みに失敗',
  beforeEach: mockFetch({ fail: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByRole('alert')).resolves.toHaveTextContent('読み込めませんでした');
    await expect(canvas.getByRole('button', { name: '再試行' })).toBeEnabled();
  },
};

export const MemberCannotView: Story = {
  name: 'Member には見せない',
  beforeEach: mockFetch({ tenant: { membership: 'Member', member_role: 'Member' } }),
  play: async ({ canvasElement }) => {
    await expect(
      within(canvasElement).findByText(/テナントのオーナーと Admin だけ/),
    ).resolves.toHaveAttribute('role', 'status');
    await expect(auditRequests).toBe(0);
  },
};
