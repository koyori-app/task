import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { expect, fn, userEvent, waitFor, within } from 'storybook/test';
import { provide } from 'vue';
import { QueryClient, VUE_QUERY_CLIENT } from '@tanstack/vue-query';
import { createPinia, setActivePinia } from 'pinia';

import TenantMembersPage from '@/pages/@tenant/settings/members/+Page.vue';
import { useAuthStore } from '@/stores/auth';

const PAGE_CONTEXT_KEY = 'vike-vue:usePageContext';

const mockContext = {
  urlPathname: '/acme-inc/settings/members',
  routeParams: { tenant: 'acme-inc' },
};

const TENANT_UUID = '11111111-1111-1111-1111-111111111111';
const OWNER_ID = '00000000-0000-0000-0000-000000000002';
const MEMBERS_PATH = '/v1/tenants/{tenant_id}/members';

const sampleTenant = {
  id: TENANT_UUID,
  display_id: 'acme-inc',
  name: 'Acme Inc',
  description: 'プロダクト開発チーム全体のタスクを管理するテナント。',
  icon_url: '',
  owner_id: OWNER_ID,
  drive_quota_bytes: null,
  require_2fa: false,
};

/** 画像の読み込みを待たずに済むよう、data URI の SVG を使う（外へは出ない）。 */
const AVATAR_IMAGE_URL = `data:image/svg+xml;utf8,${encodeURIComponent(
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 8"><rect width="8" height="8" fill="#2563eb"/><circle cx="4" cy="4" r="2" fill="#fff"/></svg>',
)}`;

const member = (
  id: string,
  username: string,
  role: string,
  userId: string,
  avatarUrl: string | null = null,
) => ({
  id,
  tenant_id: TENANT_UUID,
  user_id: userId,
  role,
  user: { id: userId, username, avatar_url: avatarUrl },
});

/** オーナーも `Owner` の所属行を持つ（API は一覧の先頭に返す）。 */
const ownerMember = member('aaaaaaaa-0000-4000-8000-000000000001', 'shadcn', 'Owner', OWNER_ID);

const sampleMembers = [
  ownerMember,
  member(
    'aaaaaaaa-0000-4000-8000-000000000002',
    'rei.tanaka',
    'Admin',
    '00000000-0000-0000-0000-000000000003',
    AVATAR_IMAGE_URL,
  ),
  member(
    'aaaaaaaa-0000-4000-8000-000000000003',
    'daisuke.sato',
    'Member',
    '00000000-0000-0000-0000-000000000004',
  ),
  member(
    'aaaaaaaa-0000-4000-8000-000000000004',
    'asuka.kobayashi',
    'Viewer',
    '00000000-0000-0000-0000-000000000005',
  ),
];

const jsonResponse = (data: unknown, status = 200) =>
  new Response(JSON.stringify(data), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });

const sampleInvitations = [
  {
    id: '00000000-0000-0000-0000-0000000000a1',
    tenant_id: TENANT_UUID,
    email: 'new.hire@example.com',
    role: 'Member',
    expires_at: '2999-01-08T00:00:00Z',
    created_at: '2999-01-01T00:00:00Z',
  },
  {
    id: '00000000-0000-0000-0000-0000000000a2',
    tenant_id: TENANT_UUID,
    email: 'contractor@example.com',
    role: 'Viewer',
    expires_at: '2000-01-08T00:00:00Z',
    created_at: '2000-01-01T00:00:00Z',
  },
];

/** 本人確認の印の有無。パスワードで確かめると印が立つ。 */
const reauthStatus = (fresh: boolean) => ({
  fresh,
  expires_at: null,
  remaining_secs: fresh ? 300 : null,
  window_secs: 300,
  methods: { password: true, passkey: false, oauth: [] },
});

type MockOptions = {
  /** 直近の本人確認が無い */
  staleAuth?: boolean;
  members?: typeof sampleMembers;
  me?: { id: string; username: string };
  rejectMembers?: boolean;
  hangMembers?: boolean;
  rejectWrite?: number;
  /** 招待の一覧を 1 件ずつのページに分ける */
  pagedInvitations?: boolean;
};

let fetchSpy: ReturnType<typeof fn> | null = null;

function mockFetch(overrides: MockOptions = {}) {
  return () => {
    const original = globalThis.fetch;
    let current = structuredClone(overrides.members ?? sampleMembers);
    fetchSpy = fn().mockImplementation(async (req: Request | string) => {
      const url = typeof req === 'string' ? req : req.url;
      const method = typeof req === 'string' ? 'GET' : req.method;
      const pathname = new URL(url, 'http://localhost').pathname;
      if (method === 'GET' && pathname.endsWith('/bots')) return jsonResponse([]);

      if (/\/v1\/tenants\/?$/.test(pathname) && method === 'GET') {
        return jsonResponse([sampleTenant]);
      }
      if (pathname.endsWith('/v1/auth/reauth')) {
        return jsonResponse(reauthStatus(!overrides.staleAuth));
      }
      if (pathname.includes('/v1/auth/me')) {
        const currentUser = overrides.me ?? { id: OWNER_ID, username: 'shadcn' };
        return jsonResponse({ ...currentUser, avatar_url: null });
      }
      if (pathname.endsWith('/invitations') && method === 'GET') {
        if (overrides.pagedInvitations) {
          const first = !new URL(url, 'http://localhost').searchParams.has('cursor');
          return jsonResponse({
            invitations: [sampleInvitations[first ? 0 : 1]],
            total: sampleInvitations.length,
            next_cursor: first ? 'next' : null,
          });
        }
        return jsonResponse({
          invitations: sampleInvitations,
          total: sampleInvitations.length,
          next_cursor: null,
        });
      }
      if (pathname.endsWith('/invitations') && method === 'POST') {
        const body = await (req as Request).json();
        return jsonResponse({ ...sampleInvitations[0], ...body }, 201);
      }
      if (pathname.endsWith('/members') && method === 'GET') {
        if (overrides.hangMembers) return new Promise<Response>(() => {});
        if (overrides.rejectMembers) return jsonResponse({ message: 'error' }, 500);
        return jsonResponse(current);
      }
      if (pathname.includes('/members/')) {
        if (overrides.rejectWrite) return jsonResponse({ message: 'error' }, overrides.rejectWrite);
        const userId = pathname.split('/').at(-1)!;
        if (method === 'DELETE') {
          current = current.filter((m) => m.user_id !== userId);
          return new Response(null, { status: 204 });
        }
        const body = await (req as Request).json();
        current = current.map((m) => (m.user_id === userId ? { ...m, role: body.role } : m));
        return jsonResponse(current.find((m) => m.user_id === userId));
      }
      return jsonResponse([]);
    });
    globalThis.fetch = fetchSpy;
    return () => {
      globalThis.fetch = original;
      fetchSpy = null;
    };
  };
}

type StoryUser = { id: string; username: string; avatar_url: null };
type StoryParameters = {
  currentUser?: StoryUser;
  preloadMembers?: boolean;
};

function storyDecorator() {
  return (_story: unknown, context: { parameters?: StoryParameters }) => ({
    setup() {
      setActivePinia(createPinia());
      const currentUser = context.parameters?.currentUser ?? {
        id: OWNER_ID,
        username: 'shadcn',
        avatar_url: null,
      };
      useAuthStore().setUser({
        ...currentUser,
        email: `${currentUser.username}@example.com`,
        email_verified: true,
        is_admin: false,
        is_suspended: false,
        totp_enabled: false,
      });
      const queryClient = new QueryClient({
        defaultOptions: {
          queries: { retry: false, gcTime: 0, staleTime: 0 },
          mutations: { retry: false },
        },
      });
      queryClient.setQueryData(['get', '/v1/auth/me'], currentUser);
      if (context.parameters?.preloadMembers) {
        queryClient.setQueryData(['get', '/v1/tenants'], [sampleTenant]);
        queryClient.setQueryData(
          ['get', MEMBERS_PATH, { params: { path: { tenant_id: TENANT_UUID } } }],
          sampleMembers,
        );
      }
      provide(VUE_QUERY_CLIENT, queryClient);
      provide(PAGE_CONTEXT_KEY, mockContext);
    },
    template: '<story />',
  });
}

const meta = {
  title: 'Pages/TenantMembersSettings',
  component: TenantMembersPage,
  tags: ['autodocs'],
  parameters: {
    layout: 'fullscreen',
    docs: {
      description: {
        component:
          'テナント設定のメンバーページ。owner は API が返す Owner の行で表示する。一覧・ロール変更・除外は tenant_members API、招待の送信・保留中の一覧・再送・取り消しは tenant_invitations API に繋いでいる。',
      },
    },
  },
  decorators: [storyDecorator()],
} satisfies Meta<typeof TenantMembersPage>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Default: Story = {
  name: 'メンバー一覧（オーナーは操作なし）',
  beforeEach: mockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(
      canvas.findByRole('heading', { level: 1, name: 'メンバー' }),
    ).resolves.toBeInTheDocument();
    await expect(canvas.findByText('rei.tanaka')).resolves.toBeInTheDocument();

    // オーナーはロールを変えられず、外せもしない
    await expect(canvas.findByText('new.hire@example.com')).resolves.toBeInTheDocument();
    await expect(canvas.getByText('オーナー')).toBeInTheDocument();
    await expect(canvas.queryByRole('button', { name: /^shadcnのロール/ })).not.toBeInTheDocument();
    await expect(canvas.queryByLabelText('shadcnを外す')).not.toBeInTheDocument();

    // オーナー以外は操作できる
    await expect(canvas.getByRole('button', { name: /^rei\.tanakaのロール/ })).toBeInTheDocument();
    await expect(canvas.getByLabelText('rei.tanakaを外す')).toBeInTheDocument();
  },
};

export const MoreInvitations: Story = {
  name: '保留中の招待の続きを読む',
  beforeEach: mockFetch({ pagedInvitations: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('new.hire@example.com')).resolves.toBeInTheDocument();
    await expect(canvas.queryByText('contractor@example.com')).not.toBeInTheDocument();

    await userEvent.click(canvas.getByRole('button', { name: 'もっと見る' }));

    await expect(canvas.findByText('contractor@example.com')).resolves.toBeInTheDocument();
    await expect(canvas.getByText('new.hire@example.com')).toBeInTheDocument();
    await waitFor(() =>
      expect(canvas.queryByRole('button', { name: 'もっと見る' })).not.toBeInTheDocument(),
    );
  },
};

export const ChangeRole: Story = {
  name: 'ロール変更（PUT）',
  beforeEach: mockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const page = within(canvasElement.ownerDocument.body);
    const user = userEvent.setup();

    await user.click(await canvas.findByRole('button', { name: /^daisuke\.satoのロール/ }));
    await user.click(await page.findByRole('option', { name: /Viewer/ }));

    const put = (fetchSpy!.mock.calls as [Request | string][])
      .map(([req]) => req)
      .filter((req): req is Request => typeof req !== 'string')
      .find((req) => req.method === 'PUT');
    await expect(put).toBeTruthy();
    await expect(put!.url).toContain('/members/00000000-0000-0000-0000-000000000004');
  },
};

export const GrantAdminAsksForReauth: Story = {
  name: 'Admin にする前に本人確認を求める',
  beforeEach: mockFetch({ staleAuth: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const page = within(canvasElement.ownerDocument.body);
    const user = userEvent.setup();

    await user.click(await canvas.findByRole('button', { name: /^daisuke\.satoのロール/ }));
    await user.click(await page.findByRole('option', { name: /^Admin/ }));

    const dialog = within(await page.findByRole('dialog', { name: '本人確認' }));
    await waitFor(() => expect(dialog.getByText(/Admin の権限を渡す前に/)).toBeVisible());
    const put = (fetchSpy!.mock.calls as [Request | string][]).find(
      ([req]) => typeof req !== 'string' && req.method === 'PUT',
    );
    await expect(put).toBeUndefined();
  },
};

export const RemoveMember: Story = {
  name: 'メンバーを外す（DELETE）',
  beforeEach: mockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();

    await user.click(await canvas.findByLabelText('asuka.kobayashiを外す'));
    // 確認ダイアログを経てから送る。dialog は DOM に出た後に開く（open が付き、現れる）ので、
    // 出ただけでなく開ききって見えるのを待つ
    await waitFor(() =>
      expect(canvas.getByRole('dialog', { name: 'メンバーを外しますか？' })).toBeVisible(),
    );
    await user.click(canvas.getByRole('button', { name: '外す' }));

    await waitFor(() => expect(canvas.queryByText('asuka.kobayashi')).not.toBeInTheDocument());
    const del = (fetchSpy!.mock.calls as [Request | string][])
      .map(([req]) => req)
      .filter((req): req is Request => typeof req !== 'string')
      .find((req) => req.method === 'DELETE');
    await expect(del).toBeTruthy();
  },
};

/** API が返すエラーを、実装されていない規則に読み替えずそのまま表示する。 */
export const RoleChangeError: Story = {
  name: 'ロール変更に失敗',
  beforeEach: mockFetch({ rejectWrite: 409 }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const page = within(canvasElement.ownerDocument.body);
    const user = userEvent.setup();

    await user.click(await canvas.findByRole('button', { name: /^rei\.tanakaのロール/ }));
    await user.click(await page.findByRole('option', { name: /^Member/ }));

    await expect(canvas.findByText('ロールを変更できませんでした。')).resolves.toBeInTheDocument();
  },
};

export const RemoveError: Story = {
  name: '除外に失敗',
  beforeEach: mockFetch({ rejectWrite: 500 }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(await canvas.findByLabelText('daisuke.satoを外す'));
    await userEvent.click(await canvas.findByRole('button', { name: '外す' }));

    // 失敗はダイアログの中に出し、ダイアログは閉じない
    const dialog = await canvas.findByRole('dialog', { name: 'メンバーを外しますか？' });
    await expect(
      within(dialog).findByText('メンバーを外せませんでした。'),
    ).resolves.toBeInTheDocument();
  },
};

export const OwnerOnly: Story = {
  name: 'オーナーだけ',
  beforeEach: mockFetch({ members: [ownerMember] }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('オーナー')).resolves.toBeInTheDocument();
    await expect(canvas.getByText('1')).toBeInTheDocument();
  },
};

export const MemberReadOnly: Story = {
  name: 'Member は閲覧のみ',
  parameters: {
    preloadMembers: true,
    currentUser: {
      id: '00000000-0000-0000-0000-000000000004',
      username: 'daisuke.sato',
      avatar_url: null,
    },
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(
      canvas.findByRole('button', { name: /^asuka\.kobayashiのロール/ }),
    ).resolves.toBeDisabled();
    await expect(canvas.findByLabelText('asuka.kobayashiを外す')).resolves.toBeDisabled();
    // 招待は管理者だけの操作なので、欄ごと出さない
    await expect(canvas.queryByRole('button', { name: '招待' })).not.toBeInTheDocument();
  },
};

/** `Admin` を付ける・外すのはオーナーだけなので、Admin には他の Admin の行の操作を出さない。 */
export const AdminView: Story = {
  name: 'Admin から見た一覧（他の Admin は操作なし）',
  parameters: {
    currentUser: {
      id: '00000000-0000-0000-0000-000000000003',
      username: 'rei.tanaka',
      avatar_url: null,
    },
  },
  beforeEach: mockFetch({
    me: { id: '00000000-0000-0000-0000-000000000003', username: 'rei.tanaka' },
    members: [
      ...sampleMembers,
      member(
        'aaaaaaaa-0000-4000-8000-000000000005',
        'kenji.mori',
        'Admin',
        '00000000-0000-0000-0000-000000000006',
      ),
    ],
  }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('kenji.mori')).resolves.toBeInTheDocument();
    await expect(
      canvas.queryByRole('button', { name: /^kenji\.moriのロール/ }),
    ).not.toBeInTheDocument();
    await expect(canvas.queryByLabelText('kenji.moriを外す')).not.toBeInTheDocument();
    await expect(canvas.getByLabelText('kenji.moriの所属を編集')).toBeInTheDocument();

    // 対照: 自分のロールと、Member の行は操作できる
    await expect(
      canvas.getByRole('button', { name: 'rei.tanakaのロール: Admin' }),
    ).toBeInTheDocument();
    await expect(
      canvas.getByRole('button', { name: /^daisuke\.satoのロール/ }),
    ).toBeInTheDocument();
    await expect(canvas.getByLabelText('daisuke.satoを外す')).toBeEnabled();
  },
};

export const Invite: Story = {
  name: '招待を送る（保留中の一覧つき）',
  beforeEach: mockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();

    await expect(canvas.findByText('new.hire@example.com')).resolves.toBeInTheDocument();
    await expect(canvas.getByText('期限切れ')).toBeInTheDocument();

    await user.type(canvas.getByLabelText('招待するメールアドレス'), 'someone@example.com');
    await user.click(canvas.getByRole('button', { name: '招待' }));

    await expect(
      canvas.findByText('someone@example.com に招待を送りました。'),
    ).resolves.toBeInTheDocument();
    const post = (fetchSpy!.mock.calls as [Request | string][])
      .map(([req]) => req)
      .filter((req): req is Request => typeof req !== 'string')
      .find((req) => req.method === 'POST' && req.url.endsWith('/invitations'));
    await expect(post).toBeTruthy();
  },
};

export const Loading: Story = {
  name: '読み込み中',
  beforeEach: mockFetch({ hangMembers: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('メンバーを読み込み中…')).resolves.toBeInTheDocument();
  },
};

export const LoadError: Story = {
  name: '取得エラー',
  beforeEach: mockFetch({ rejectMembers: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('メンバーを読み込めませんでした')).resolves.toBeInTheDocument();
  },
};
