import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { expect, fn, userEvent, within } from 'storybook/test';
import { provide } from 'vue';
import { QueryClient, VUE_QUERY_CLIENT } from '@tanstack/vue-query';
import ProjectNewPage from '@/pages/@tenant/projects/new/+Page.vue';

const PAGE_CONTEXT_KEY = 'vike-vue:usePageContext';

const mockContext = {
  urlPathname: '/tenant-123/projects/new',
  routeParams: { tenant: 'tenant-123' },
};

const TENANT_UUID = '11111111-1111-1111-1111-111111111111';

/** 見ている人のテナントでの関わり方。既定はオーナー（作成フォームを出す） */
type Viewer = { membership: 'Owner' | 'Member'; member_role: 'Admin' | 'Member' | null };
const OWNER: Viewer = { membership: 'Owner', member_role: null };

const sampleTenants = (displayId: string, viewer: Viewer = OWNER) => [
  {
    id: TENANT_UUID,
    display_id: displayId,
    name: 'テストテナント',
    description: '',
    icon_url: '',
    owner_id: '00000000-0000-0000-0000-000000000002',
    require_2fa: false,
    ...viewer,
  },
];

const isListTenantsUrl = (url: string) => {
  try {
    const pathname = new URL(url, 'http://localhost').pathname;
    return /\/v1\/tenants\/?$/.test(pathname);
  } catch {
    return /\/v1\/tenants\/?(?:\?|$)/.test(url) && !/\/v1\/tenants\/[^/?]/.test(url);
  }
};

const jsonResponse = (data: unknown, status = 200) =>
  new Response(JSON.stringify(data), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });

type MockOptions = { rejectCreate?: number; viewer?: Viewer };

let fetchSpy: ReturnType<typeof fn> | null = null;

function mockFetch(overrides: MockOptions = {}) {
  return () => {
    const original = globalThis.fetch;
    fetchSpy = fn().mockImplementation(async (req: Request | string | URL, init?: RequestInit) => {
      const url = req instanceof Request ? req.url : String(req);
      const method = req instanceof Request ? req.method : 'GET';
      // API 以外（IconPicker が読む絵文字データなど）は本物の fetch に通す
      if (!new URL(url, 'http://localhost').pathname.includes('/v1/')) return original(req, init);
      if (isListTenantsUrl(url)) {
        return jsonResponse(sampleTenants(mockContext.routeParams.tenant, overrides.viewer));
      }
      if (method === 'POST' && url.includes('/projects')) {
        if (overrides.rejectCreate) {
          return jsonResponse({ message: 'error' }, overrides.rejectCreate);
        }
        const body = await (req as Request).json();
        return jsonResponse(
          {
            id: 'proj-new',
            tenant_id: TENANT_UUID,
            name: body.name,
            description: body.description ?? '',
            key: body.key ?? 'AUTO',
            is_personal: false,
            icon_emoji: body.icon_emoji ?? null,
            icon_url: null,
            personal_owner_id: null,
          },
          201,
        );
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

function storyDecorator() {
  return () => ({
    setup() {
      const queryClient = new QueryClient({
        defaultOptions: {
          queries: { retry: false, gcTime: 0, staleTime: 0 },
          mutations: { retry: false },
        },
      });
      provide(VUE_QUERY_CLIENT, queryClient);
      provide(PAGE_CONTEXT_KEY, mockContext);
    },
    template: '<story />',
  });
}

const meta = {
  title: 'Pages/ProjectNew',
  component: ProjectNewPage,
  tags: ['autodocs'],
  parameters: {
    layout: 'padded',
    docs: {
      description: {
        component:
          'プロジェクト作成ページ（デザイン準拠のフルページ）。Details カード＋フッター。fetch モックで検証。',
      },
    },
  },
  decorators: [storyDecorator()],
} satisfies Meta<typeof ProjectNewPage>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Default: Story = {
  name: '作成フォーム表示',
  beforeEach: mockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(
      canvas.findByRole('heading', { name: 'プロジェクトを作成' }),
    ).resolves.toBeInTheDocument();
    await expect(canvas.findByLabelText('名前')).resolves.toBeInTheDocument();
    await expect(canvas.findByLabelText('キー')).resolves.toBeInTheDocument();
    // v2: 既定ステータスのプレビューカード
    await expect(canvas.findByText('ワークフローステータス')).resolves.toBeInTheDocument();
    for (const status of ['Backlog', 'Todo', 'In Progress', 'Done']) {
      await expect(canvas.findByText(status)).resolves.toBeInTheDocument();
    }
    await expect(canvas.findByText('Default')).resolves.toBeInTheDocument();
    await expect(canvas.findByText('Done state')).resolves.toBeInTheDocument();
  },
};

export const CreateFlow: Story = {
  name: '作成（キー自動提案→POST）',
  beforeEach: mockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    const name = await canvas.findByLabelText('名前');
    await user.type(name, 'New Project');
    await expect(canvas.getByLabelText('キー')).toHaveValue('NEWPROJECT');

    await user.click(canvas.getByRole('button', { name: 'プロジェクトを作成' }));

    const post = (fetchSpy!.mock.calls as [Request | string][])
      .map(([req]) => req)
      .filter((req): req is Request => typeof req !== 'string')
      .find((req) => req.method === 'POST');
    await expect(post).toBeTruthy();
    await expect(post!.url).toContain(`/v1/tenants/${TENANT_UUID}/projects`);
  },
};

/** 検索欄はフォームの中にある。Enter でフォームが送信されると、選ぶ前にプロジェクトが作られる */
export const IconSearchEnterDoesNotSubmit: Story = {
  name: 'アイコンの検索欄で Enter → フォームを送信しない',
  beforeEach: mockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await user.type(await canvas.findByLabelText('名前'), 'New Project');

    await user.click(canvas.getByRole('button', { name: 'アイコンを選択: 未設定' }));
    const search = await within(await canvas.findByRole('dialog')).findByRole('searchbox');
    // 送信は submit イベントで数える（POST は検証の後に遅れて出るので、直後には数えられない）
    const onSubmit = fn();
    search.closest('form')!.addEventListener('submit', onSubmit);

    // 検索語が空の Enter
    await user.click(search);
    await user.keyboard('{Enter}');
    // 当たらない語の Enter
    await user.type(search, 'zzzzzz{Enter}');

    await expect(onSubmit).not.toHaveBeenCalled();
  },
};

export const CreateFailure: Story = {
  name: '作成失敗',
  beforeEach: mockFetch({ rejectCreate: 500 }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    const name = await canvas.findByLabelText('名前');
    await user.type(name, 'X Project');
    await user.click(canvas.getByRole('button', { name: 'プロジェクトを作成' }));
    await expect(await canvas.findByRole('alert')).toHaveTextContent(
      'プロジェクトを作成できませんでした',
    );
  },
};

/** テナントの Member が URL を直接開いた。フォームの代わりに案内文を出す */
export const MemberForbidden: Story = {
  name: 'テナントの Member（作成できない）',
  beforeEach: mockFetch({ viewer: { membership: 'Member', member_role: 'Member' } }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(
      canvas.findByText('プロジェクトを作成できるのは、テナントのオーナーと Admin だけです。'),
    ).resolves.toBeInTheDocument();
    await expect(canvas.queryByLabelText('名前')).toBeNull();
  },
};

export const CreateForbidden: Story = {
  name: '作成が 403（権限不足の文言）',
  beforeEach: mockFetch({ rejectCreate: 403 }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    const name = await canvas.findByLabelText('名前');
    await user.type(name, 'X Project');
    await user.click(canvas.getByRole('button', { name: 'プロジェクトを作成' }));
    await expect(await canvas.findByRole('alert')).toHaveTextContent(
      'プロジェクトを作成できるのは、テナントのオーナーと Admin だけです。',
    );
  },
};

/** 上限を超えた名前と説明は、送らずに欄の下へ理由を出す */
export const TooLong: Story = {
  name: '名前と説明が上限を超える',
  beforeEach: mockFetch(),
  play: async ({ canvasElement }) => {
    const page = within(canvasElement.ownerDocument.body);
    const user = userEvent.setup();
    await user.click(await page.findByLabelText('名前'));
    await user.paste('a'.repeat(256));
    await user.click(page.getByLabelText('説明'));
    await user.paste('あ'.repeat(10_001));
    await user.click(page.getByRole('button', { name: 'プロジェクトを作成' }));
    await expect(
      page.findByText('名前は 255 文字以内で入力してください'),
    ).resolves.toBeInTheDocument();
    await expect(page.getByText('説明は 10,000 文字以内で入力してください')).toBeInTheDocument();
  },
};
