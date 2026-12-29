import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { expect, fn, userEvent, waitFor, within } from 'storybook/test';
import { provide } from 'vue';
import { QueryClient, VUE_QUERY_CLIENT } from '@tanstack/vue-query';
import { createPinia, setActivePinia } from 'pinia';

import TenantSettingsPage from '@/pages/@tenant/settings/+Page.vue';
import { useAuthStore } from '@/stores/auth';

const PAGE_CONTEXT_KEY = 'vike-vue:usePageContext';

const mockContext = {
  urlPathname: '/acme-inc/settings',
  routeParams: { tenant: 'acme-inc' },
};

const TENANT_UUID = '11111111-1111-1111-1111-111111111111';
const OWNER_ID = '00000000-0000-0000-0000-000000000002';

const sampleTenant = {
  id: TENANT_UUID,
  display_id: 'acme-inc',
  name: 'Acme Inc',
  description: 'プロダクト開発チーム全体のタスクを管理するテナント。',
  icon_url: '',
  owner_id: OWNER_ID,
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
  me?: { id: string; username: string };
  noTenant?: boolean;
  rejectWrite?: number;
  hangTenants?: boolean;
  /** 一覧が返すテナントに上書きする欄 */
  tenant?: {
    icon_emoji?: string | null;
    icon_url?: string;
    membership?: 'Member';
    member_role?: 'Admin' | 'Member';
  };
};

let fetchSpy: ReturnType<typeof fn> | null = null;
/** PUT の body。mock 側が Request を読み切るので、送った中身はここに控える。 */
let putBodies: unknown[] = [];

function mockFetch(overrides: MockOptions = {}) {
  return () => {
    const original = globalThis.fetch;
    putBodies = [];
    let fresh = !overrides.staleAuth;
    fetchSpy = fn().mockImplementation(async (req: Request | string | URL, init?: RequestInit) => {
      const url = req instanceof Request ? req.url : String(req);
      const method = req instanceof Request ? req.method : 'GET';
      const pathname = new URL(url, 'http://localhost').pathname;
      // API 以外（IconPicker が読む絵文字データなど）は本物の fetch に通す
      if (!pathname.includes('/v1/')) return original(req, init);

      if (/\/v1\/tenants\/?$/.test(pathname) && method === 'GET') {
        if (overrides.hangTenants) return new Promise<Response>(() => {});
        return jsonResponse(overrides.noTenant ? [] : [{ ...sampleTenant, ...overrides.tenant }]);
      }
      if (pathname.endsWith('/v1/auth/reauth')) return jsonResponse(reauthStatus(fresh));
      if (pathname.endsWith('/v1/auth/reauth/password')) {
        fresh = true;
        return new Response(null, { status: 204 });
      }
      if (pathname.includes('/v1/auth/me')) {
        return jsonResponse(overrides.me ?? { id: OWNER_ID, username: 'shadcn', avatar_url: null });
      }
      if (pathname.endsWith(`/v1/tenants/${TENANT_UUID}`)) {
        if (overrides.rejectWrite) return jsonResponse({ message: 'error' }, overrides.rejectWrite);
        if (method === 'DELETE') return new Response(null, { status: 204 });
        const body = await (req as Request).json();
        if (method === 'PUT') putBodies.push(body);
        return jsonResponse({ ...sampleTenant, ...body });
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

function storyDecorator() {
  return (_story: unknown, context: { parameters?: { currentUser?: StoryUser } }) => ({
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
      provide(VUE_QUERY_CLIENT, queryClient);
      provide(PAGE_CONTEXT_KEY, mockContext);
    },
    template: '<story />',
  });
}

const meta = {
  title: 'Pages/TenantSettings',
  component: TenantSettingsPage,
  tags: ['autodocs'],
  parameters: {
    layout: 'fullscreen',
    docs: {
      description: {
        component:
          'テナント設定の一般ページ。基本情報は owner と Admin が編集できる。既定値・アクセス・owner 移譲は未実装のため表示のみで、削除は owner のみ実行できる。',
      },
    },
  },
  decorators: [storyDecorator()],
} satisfies Meta<typeof TenantSettingsPage>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Default: Story = {
  name: '設定表示（プリフィル・URL は変更不可）',
  beforeEach: mockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByRole('heading', { name: '一般' })).resolves.toBeInTheDocument();
    await expect(canvas.findByLabelText('テナント名')).resolves.toHaveValue('Acme Inc');
    await expect(canvas.getByLabelText('URL')).toBeDisabled();
    await expect(canvas.getByLabelText('URL')).toHaveValue('acme-inc');
    // 変更していないので保存バーは出ない
    await expect(canvas.queryByText('保存されていない変更があります')).not.toBeInTheDocument();
  },
};

export const SaveBarAppearsOnEdit: Story = {
  name: '編集すると保存バーが出る → 保存（PUT）',
  beforeEach: mockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    const name = await canvas.findByLabelText('テナント名');
    await user.clear(name);
    await user.type(name, 'Acme Corp');

    await expect(canvas.findByText('保存されていない変更があります')).resolves.toBeInTheDocument();
    await user.click(canvas.getByRole('button', { name: '変更を保存' }));

    const put = (fetchSpy!.mock.calls as [Request | string][])
      .map(([req]) => req)
      .filter((req): req is Request => typeof req !== 'string')
      .find((req) => req.method === 'PUT');
    await expect(put).toBeTruthy();
    await expect(put!.url).toContain(`/v1/tenants/${TENANT_UUID}`);
    // 名前だけ直した保存は絵文字の欄を送らない（未設定の絵文字を書き換えない）
    await expect(putBodies.at(-1)).not.toHaveProperty('icon_emoji');
    await expect(putBodies.at(-1)).not.toHaveProperty('clear_icon_emoji');
  },
};

/** アイコンのトリガーを押し、開いたパネルを返す。 */
async function openIconPanel(canvasElement: HTMLElement, user: ReturnType<typeof userEvent.setup>) {
  const canvas = within(canvasElement);
  await user.click(await canvas.findByRole('button', { name: /^テナントアイコンを変更/ }));
  return canvas.findByRole('dialog', { name: 'テナントアイコンを変更' });
}

/**
 * 絵文字は選んでも保存対象に入っておらず、画面を離れると黙って消えていた。
 * 保存バーが出ること、PUT の body に載ることの両方を固定する。
 */
export const EmojiSelectionIsSaved: Story = {
  name: '絵文字を選ぶと保存バーが出る → PUT に icon_emoji が載る',
  beforeEach: mockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();

    const panel = await openIconPanel(canvasElement, user);
    // 同じ絵文字がカテゴリにも出るので「おすすめ」の中で探す。名前はデータの読み込み後に付く
    const suggested = within(await within(panel).findByRole('group', { name: 'おすすめ' }));
    await user.click(await suggested.findByRole('button', { name: 'ロケット' }));
    await waitFor(() => expect(panel).not.toBeVisible());
    await expect(
      canvas.getByRole('button', { name: 'テナントアイコンを変更: ロケット' }),
    ).toBeInTheDocument();

    await expect(canvas.findByText('保存されていない変更があります')).resolves.toBeInTheDocument();
    await user.click(canvas.getByRole('button', { name: '変更を保存' }));

    await waitFor(() => expect(putBodies.at(-1)).toMatchObject({ icon_emoji: '🚀' }));
    await expect(putBodies.at(-1)).not.toHaveProperty('clear_icon_emoji');
  },
};

export const ClearIconIsSaved: Story = {
  name: 'なしにする → PUT に clear_icon_emoji が載る',
  beforeEach: mockFetch({ tenant: { icon_emoji: '🦊' } }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();

    const panel = await openIconPanel(canvasElement, user);
    await user.click(within(panel).getByRole('button', { name: 'なしにする' }));
    await expect(
      canvas.findByRole('button', { name: 'テナントアイコンを変更: 未設定' }),
    ).resolves.toBeInTheDocument();

    await expect(canvas.findByText('保存されていない変更があります')).resolves.toBeInTheDocument();
    await user.click(canvas.getByRole('button', { name: '変更を保存' }));

    await waitFor(() => expect(putBodies.at(-1)).toMatchObject({ clear_icon_emoji: true }));
    await expect(putBodies.at(-1)).not.toHaveProperty('icon_emoji');
  },
};

export const IconPanelImageTab: Story = {
  name: 'テナントアイコンの画像を選べる',
  beforeEach: mockFetch(),
  play: async ({ canvasElement }) => {
    const user = userEvent.setup();
    const panel = await openIconPanel(canvasElement, user);
    await user.click(within(panel).getByRole('tab', { name: '画像' }));
    await waitFor(() =>
      expect(within(panel).getByRole('button', { name: '画像を選ぶ' })).toBeVisible(),
    );
    await expect(canvasElement.querySelector('input[type="file"]')).toHaveAttribute(
      'accept',
      'image/png,image/jpeg',
    );
  },
};

export const DiscardRestoresValues: Story = {
  name: '取り消すと元に戻る',
  beforeEach: mockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    const name = await canvas.findByLabelText('テナント名');
    await user.clear(name);
    await user.type(name, '書きかけ');
    await user.click(await canvas.findByRole('button', { name: '取り消す' }));

    await waitFor(() => expect(canvas.getByLabelText('テナント名')).toHaveValue('Acme Inc'));
    await expect(canvas.queryByText('保存されていない変更があります')).not.toBeInTheDocument();
  },
};

/** 名前を空にしたまま保存できると、API に弾かれるだけで理由が分からない。 */
export const EmptyNameBlocksSave: Story = {
  name: '名前が空なら保存できない',
  beforeEach: mockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await user.clear(await canvas.findByLabelText('テナント名'));

    await expect(canvas.findByRole('button', { name: '変更を保存' })).resolves.toBeDisabled();
  },
};

/** Admin は基本情報を直せるが、テナントの削除とオーナーの移譲は出ない。 */
export const AdminCanEdit: Story = {
  name: 'Admin は編集できる（危険な操作は出ない）',
  beforeEach: mockFetch({ tenant: { membership: 'Member', member_role: 'Admin' } }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    const name = await canvas.findByLabelText('テナント名');
    await waitFor(() => expect(name).toBeEnabled());
    await expect(canvas.queryByText('危険な操作')).not.toBeInTheDocument();
    await expect(canvas.queryByText(/テナントのオーナーと Admin だけ/)).not.toBeInTheDocument();

    await user.clear(name);
    await user.type(name, 'Acme Corp');
    await user.click(await canvas.findByRole('button', { name: '変更を保存' }));
    await waitFor(() => expect(putBodies.at(-1)).toMatchObject({ name: 'Acme Corp' }));
  },
};

export const MemberCannotEdit: Story = {
  name: 'Member は編集できない',
  parameters: {
    currentUser: {
      id: '00000000-0000-0000-0000-000000000004',
      username: 'daisuke.sato',
      avatar_url: null,
    },
  },
  beforeEach: mockFetch({
    me: {
      id: '00000000-0000-0000-0000-000000000004',
      username: 'daisuke.sato',
    },
    tenant: { membership: 'Member', member_role: 'Member' },
  }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByLabelText('テナント名')).resolves.toBeDisabled();
    await expect(canvas.getByLabelText('説明')).toBeDisabled();
    // IconPicker も空の role="status" を持つので、注記は文言で探す
    await expect(canvas.findByText(/テナントのオーナーと Admin だけ/)).resolves.toHaveAttribute(
      'role',
      'status',
    );
    // オーナーと Admin でなければアイコンのパネルは開かない
    await expect(canvas.getByRole('button', { name: /^テナントアイコンを変更/ })).toBeDisabled();
    await expect(canvas.queryByRole('button', { name: '削除' })).not.toBeInTheDocument();
  },
};

export const SaveError: Story = {
  name: '保存に失敗',
  beforeEach: mockFetch({ rejectWrite: 500 }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    const name = await canvas.findByLabelText('テナント名');
    await user.clear(name);
    await user.type(name, 'Acme Corp');
    await user.click(canvas.getByRole('button', { name: '変更を保存' }));

    await expect(canvas.findByText('テナントを更新できませんでした')).resolves.toBeInTheDocument();
  },
};

/** 打ち間違いで消えないよう、URL と同じ文字列を打つまで削除できない。 */
export const DeleteNeedsTypedSlug: Story = {
  name: '削除は URL を打つまで押せない',
  beforeEach: mockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const page = within(canvasElement.ownerDocument.body);
    const user = userEvent.setup();

    await user.click(await canvas.findByRole('button', { name: '削除' }));
    await expect(
      page.findByRole('heading', { name: '「Acme Inc」を削除しますか？' }),
    ).resolves.toBeInTheDocument();

    const confirm = page.getByRole('button', { name: 'テナントを削除' });
    await expect(confirm).toBeDisabled();

    await user.type(page.getByLabelText(/確認のため/), 'acme-inc');
    await waitFor(() => expect(confirm).toBeEnabled());
    await user.click(confirm);

    const del = (fetchSpy!.mock.calls as [Request | string][])
      .map(([req]) => req)
      .filter((req): req is Request => typeof req !== 'string')
      .find((req) => req.method === 'DELETE');
    await expect(del).toBeTruthy();
    await expect(del!.url).toContain(`/v1/tenants/${TENANT_UUID}`);
  },
};

/** 本人確認の dialog は削除の dialog の上に開き、確かめると押し直さずに削除へ進む。 */
export const DeleteAsksForReauth: Story = {
  name: '削除の前に本人確認を求める',
  beforeEach: mockFetch({ staleAuth: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const page = within(canvasElement.ownerDocument.body);
    const user = userEvent.setup();
    const deletes = () =>
      (fetchSpy!.mock.calls as [Request | string][]).filter(
        ([req]) => typeof req !== 'string' && req.method === 'DELETE',
      );

    await user.click(await canvas.findByRole('button', { name: '削除' }));
    await user.type(await page.findByLabelText(/確認のため/), 'acme-inc');
    await user.click(page.getByRole('button', { name: 'テナントを削除' }));

    const dialog = within(await page.findByRole('dialog', { name: '本人確認' }));
    await waitFor(() => expect(dialog.getByText(/テナントを削除する前に/)).toBeVisible());
    await expect(deletes()).toHaveLength(0);
    await user.click(dialog.getByRole('button', { name: /パスワード/ }));
    await user.type(await dialog.findByLabelText('パスワード'), 'Correct123!');
    await user.click(dialog.getByRole('button', { name: '確かめる' }));

    await waitFor(() => expect(deletes()).toHaveLength(1));
  },
};

export const AccessTogglesDisabled: Story = {
  name: 'アクセスの切り替え（公開の許可と未実装の項目）',
  beforeEach: mockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const publicToggle = await canvas.findByRole('switch', {
      name: 'インターネットへの公開を許可',
    });
    await expect(publicToggle).toHaveAttribute('aria-checked', 'false');
    await expect(publicToggle).toBeEnabled();

    const toggle = await canvas.findByRole('switch', { name: 'メールのドメインで参加を許す' });
    await expect(toggle).toBeDisabled();
    // 未実装の項目は表示だけで状態は変えない
    await expect(canvas.queryByText('保存されていない変更があります')).not.toBeInTheDocument();
  },
};

export const Loading: Story = {
  name: '読み込み中',
  beforeEach: mockFetch({ hangTenants: true }),
};

export const NotFound: Story = {
  name: 'テナントなし',
  beforeEach: mockFetch({ noTenant: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('テナントが見つかりません')).resolves.toBeInTheDocument();
  },
};

/** 上限を超えた欄の下に理由を出し、保存できないようにする */
export const TooLongBlocksSave: Story = {
  name: '名前と説明が上限を超えると保存できない',
  beforeEach: mockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await user.click(await canvas.findByLabelText('テナント名'));
    await user.paste('a'.repeat(256));
    await user.click(canvas.getByLabelText('説明'));
    await user.paste('あ'.repeat(10_001));
    await expect(
      canvas.findByText('テナント名は 255 文字以内で入力してください'),
    ).resolves.toBeInTheDocument();
    await expect(canvas.getByText('説明は 10,000 文字以内で入力してください')).toBeInTheDocument();
    await expect(canvas.getByRole('button', { name: '変更を保存' })).toBeDisabled();
  },
};
