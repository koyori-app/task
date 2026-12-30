import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { expect, fn, screen, userEvent, waitFor, within } from 'storybook/test';
import { provide } from 'vue';
import { QueryClient, VUE_QUERY_CLIENT } from '@tanstack/vue-query';
import MyTasksPage from '@/pages/@tenant/my-tasks/+Page.vue';
import type { components } from '@/generated/api';

const PAGE_CONTEXT_KEY = 'vike-vue:usePageContext';

const mockContext = {
  urlPathname: '/tenant-123/my-tasks',
  routeParams: { tenant: 'tenant-123' },
};

const TENANT_UUID = '11111111-1111-1111-1111-111111111111';

const sampleTenants = (displayId: string) => [
  {
    id: TENANT_UUID,
    display_id: displayId,
    name: 'テストテナント',
    description: '',
    icon_url: '',
    owner_id: '00000000-0000-0000-0000-000000000002',
    require_2fa: false,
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

/** テナント配下のプロジェクト一覧（`GET /v1/tenants/{tenant_id}/projects`）。詳細のオーバーレイが project key を UUID に解決する */
const isListProjectsUrl = (url: string) =>
  /\/v1\/tenants\/[^/]+\/projects\/?$/.test(new URL(url, 'http://localhost').pathname);

const isMyTasksUrl = (url: string) =>
  new URL(url, 'http://localhost').pathname.endsWith('/users/me/tasks');

const sampleProjects = [
  {
    id: 'proj-1',
    key: 'FE',
    name: 'フロントエンド',
    description: '',
    tenant_id: TENANT_UUID,
    is_personal: false,
  },
  {
    id: 'proj-2',
    key: 'BE',
    name: 'バックエンド',
    description: '',
    tenant_id: TENANT_UUID,
    is_personal: false,
  },
  {
    id: 'proj-personal',
    key: 'P',
    name: '個人 Inbox',
    description: '',
    tenant_id: TENANT_UUID,
    is_personal: true,
  },
];

/** 選んだタスクの詳細（`GET /v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}`）。詳細のオーバーレイが引く */
const TASK_DETAIL_PATH = /\/v1\/tenants\/[^/]+\/projects\/([^/]+)\/tasks\/([^/]+)\/?$/;
/** プロジェクトのステータスの一覧（`GET /v1/tenants/{tenant_id}/projects/{project_id}/statuses`）。詳細の表示に要る */
const PROJECT_STATUSES_PATH = /\/v1\/tenants\/[^/]+\/projects\/([^/]+)\/statuses\/?$/;
const pathOf = (url: string) => new URL(url, 'http://localhost').pathname;

const jsonResponse = (data: unknown, status = 200) =>
  new Response(JSON.stringify(data), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });

const sampleTasks = [
  {
    id: 'task-1',
    seq_id: 1,
    seq_key: 'FE-1',
    title: '仕様書のレビュー',
    priority: 'high',
    soft_deadline: '2026-06-20T00:00:00Z',
    hard_deadline: null,
    is_personal: false,
    project: { id: 'proj-1', name: 'フロントエンド', key: 'FE', is_personal: false },
    status: { id: 's1', name: 'In Progress', color: '#3b82f6', is_done_state: false },
  },
  {
    id: 'task-2',
    seq_id: 5,
    seq_key: 'BE-5',
    title: 'APIのドキュメント作成',
    priority: 'medium',
    soft_deadline: null,
    hard_deadline: null,
    is_personal: false,
    project: { id: 'proj-2', name: 'バックエンド', key: 'BE', is_personal: false },
    status: { id: 's2', name: 'Todo', color: '#6b7280', is_done_state: false },
  },
  {
    id: 'task-3',
    seq_id: 1,
    seq_key: 'P-1',
    title: '個人メモ',
    priority: 'low',
    soft_deadline: null,
    hard_deadline: null,
    is_personal: true,
    project: { id: 'proj-personal', name: '個人 Inbox', key: 'P', is_personal: true },
    status: { id: 's3', name: 'Todo', color: '#6b7280', is_done_state: false },
  },
];

type ProjectStatus = components['schemas']['ProjectStatusResponse'];
type TaskDetail = components['schemas']['TaskDetailResponse'];

const PRIORITY_OF = { high: 'High', medium: 'Medium', low: 'Low' } as const;

/** My Tasks の一覧のタスクが使うステータスを、プロジェクトのステータスの一覧の形で返す */
const sampleStatusesOf = (projectId: string): ProjectStatus[] =>
  [
    { id: 's1', name: 'In Progress', color: '#3b82f6', category: 'in_progress' as const },
    { id: 's2', name: 'Todo', color: '#6b7280', category: 'todo' as const },
    { id: 's3', name: 'Todo', color: '#6b7280', category: 'todo' as const },
  ].map((status, position) => ({
    ...status,
    position,
    is_default: position === 1,
    is_default_done: false,
    is_done_state: false,
    project_id: projectId,
    created_at: '2026-06-01T00:00:00Z',
  }));

/**
 * 一覧のタスクを詳細の形で返す。詳細の口の `{id}` はタスクの id・番号・キーのどれでも引ける
 * （オーバーレイは選んだキーから番号を引いて渡す）
 */
const sampleTaskDetailOf = (projectId: string, id: string): TaskDetail | null => {
  const task = sampleTasks.find(
    (t) =>
      t.project.id === projectId && (t.id === id || String(t.seq_id) === id || t.seq_key === id),
  );
  if (!task) return null;
  return {
    id: task.id,
    seq_id: task.seq_id,
    title: task.title,
    description: null,
    priority: PRIORITY_OF[task.priority as keyof typeof PRIORITY_OF],
    status_id: task.status.id,
    project_id: projectId,
    parent_task_id: null,
    soft_deadline: task.soft_deadline,
    hard_deadline: task.hard_deadline,
    is_archived: false,
    progress_pct: 0,
    assignees: [],
    labels: [],
    created_at: '2026-06-01T00:00:00Z',
    updated_at: '2026-06-01T00:00:00Z',
    attachments: [],
    custom_field_values: [],
    reactions: [],
  };
};

type MockOptions = {
  tasks?: typeof sampleTasks;
  rejectTasks?: boolean;
  rejectTenantsList?: boolean;
  hang?: boolean;
};

function createMockFetch(overrides: MockOptions = {}) {
  const original = globalThis.fetch;
  const fetchSpy = fn().mockImplementation(async (req: Request | string) => {
    const url = typeof req === 'string' ? req : req.url;
    if (isListTenantsUrl(url)) {
      if (overrides.rejectTenantsList) {
        return jsonResponse({ message: 'server error' }, 500);
      }
      return jsonResponse(sampleTenants(mockContext.routeParams.tenant));
    }
    if (overrides.rejectTasks) throw new TypeError('Failed to fetch');
    if (overrides.hang) return new Promise<Response>(() => {});
    if (isListProjectsUrl(url)) return jsonResponse(sampleProjects);
    // 詳細のオーバーレイが引く、選んだタスクの詳細とステータスの一覧
    const statuses = PROJECT_STATUSES_PATH.exec(pathOf(url));
    if (statuses) return jsonResponse(sampleStatusesOf(statuses[1]!));
    const detail = TASK_DETAIL_PATH.exec(pathOf(url));
    if (detail) {
      const task = sampleTaskDetailOf(detail[1]!, detail[2]!);
      return task ? jsonResponse(task) : jsonResponse({ message: 'not found' }, 404);
    }
    // タスクの一覧の形は、その口にだけ返す。他の口（詳細のオーバーレイが引くタスクの詳細など）に
    // 返すと、一覧を待つ部品が配列でない値を受けて描画ごと落ちる
    if (!isMyTasksUrl(url)) return jsonResponse({ message: 'not found' }, 404);
    const tasks = overrides.tasks ?? sampleTasks;
    const requestUrl = new URL(url, 'http://localhost');
    const limit = Number(requestUrl.searchParams.get('limit') ?? 50);
    const offset = Number(requestUrl.searchParams.get('offset') ?? 0);
    return jsonResponse({ tasks: tasks.slice(offset, offset + limit), total: tasks.length });
  });
  globalThis.fetch = fetchSpy;
  return {
    fetchSpy,
    restore: () => {
      globalThis.fetch = original;
    },
  };
}

let activeMock: ReturnType<typeof createMockFetch> | null = null;

function mockDecoratorBeforeEach(overrides: MockOptions = {}) {
  return () => {
    activeMock = createMockFetch(overrides);
    return () => {
      activeMock?.restore();
      activeMock = null;
    };
  };
}

const meta = {
  title: 'Pages/MyTasks',
  component: MyTasksPage,
  tags: ['autodocs'],
  parameters: {
    layout: 'padded',
    docs: {
      description: {
        component:
          '現在のテナントで自分に割り当てられたタスクの一覧ページ。fetch モックで typed client を差し替え済み（GET /v1/tenants で display_id → UUID を解決する）。',
      },
    },
  },
  decorators: [
    () => ({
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
    }),
  ],
} satisfies Meta<typeof MyTasksPage>;

export default meta;
type Story = StoryObj<typeof meta>;

export const WithTasks: Story = {
  name: 'タスクあり（個人 + プロジェクト）',
  beforeEach: mockDecoratorBeforeEach(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('仕様書のレビュー')).resolves.toBeInTheDocument();
    await expect(canvas.findByText('APIのドキュメント作成')).resolves.toBeInTheDocument();
    await expect(canvas.findByText('個人メモ')).resolves.toBeInTheDocument();
    await expect(canvas.findByText('個人 Inbox')).resolves.toBeInTheDocument();
    await expect(canvas.findByText('3件')).resolves.toBeInTheDocument();
    await expect(canvas.queryByText('クイックキャプチャ')).toBeNull();
  },
};

export const ResolvesTenantUuid: Story = {
  name: 'テナント解決（display_id → UUID）',
  beforeEach: mockDecoratorBeforeEach(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('仕様書のレビュー')).resolves.toBeInTheDocument();

    // 回帰ガード: タスク API のパスには route param（display_id）ではなく解決済み UUID を使う。
    // display_id をそのまま渡すと backend が UUID parse エラー（400）を返す（#(この修正) で実発生）。
    const calledUrls = (activeMock!.fetchSpy.mock.calls as [Request | string][]).map(([req]) =>
      typeof req === 'string' ? req : req.url,
    );
    const taskUrls = calledUrls.filter((url) => url.includes('/users/me/tasks'));
    await expect(taskUrls.length).toBeGreaterThan(0);
    for (const url of taskUrls) {
      await expect(url).toContain(`/v1/tenants/${TENANT_UUID}/users/me/tasks`);
      await expect(url).not.toContain('/v1/tenants/tenant-123/');
    }
  },
};

export const Empty: Story = {
  name: 'タスクなし',
  beforeEach: mockDecoratorBeforeEach({ tasks: [] }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    // 今日のタブが 0 件でも、他のタブにはあるかもしれないので「割り当て 0 件」とは言わない
    await expect(
      canvas.findByText('今日が期限の未完了タスクはありません'),
    ).resolves.toBeInTheDocument();
    await expect(canvas.queryByText('割り当てられたタスクは0件です')).toBeNull();
    await expect(canvas.findByText('0件')).resolves.toBeInTheDocument();
  },
};

export const EmptyWeekFromUrl: Story = {
  name: 'URL のタブで開く（今週・タスクなし）',
  beforeEach: mockDecoratorBeforeEach({ tasks: [] }),
  decorators: [
    () => ({
      setup() {
        provide(PAGE_CONTEXT_KEY, { ...mockContext, urlParsed: { search: { tab: 'week' } } });
      },
      template: '<story />',
    }),
  ],
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(
      canvas.findByText('今週が期限の未完了タスクはありません'),
    ).resolves.toBeInTheDocument();
    await expect(canvas.getByRole('button', { name: '今週' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    const taskUrls = (activeMock!.fetchSpy.mock.calls as [Request | string][])
      .map(([req]) => (typeof req === 'string' ? req : req.url))
      .filter((url) => url.includes('/users/me/tasks'));
    await expect(taskUrls.every((url) => url.includes('filter=week'))).toBe(true);
  },
};

export const ApiError: Story = {
  name: 'API エラー',
  beforeEach: mockDecoratorBeforeEach({ rejectTasks: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('タスクの読み込みに失敗しました')).resolves.toBeInTheDocument();
  },
};

export const TenantResolveError: Story = {
  name: 'テナント解決エラー',
  beforeEach: mockDecoratorBeforeEach({ rejectTenantsList: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('タスクの読み込みに失敗しました')).resolves.toBeInTheDocument();
    await expect(canvas.queryByText('今日が期限の未完了タスクはありません')).toBeNull();
  },
};

export const FilterAndNavigate: Story = {
  name: 'フィルター切替と詳細遷移',
  beforeEach: mockDecoratorBeforeEach(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('仕様書のレビュー')).resolves.toBeInTheDocument();

    await userEvent.click(canvas.getByRole('button', { name: 'すべて' }));
    await waitFor(() =>
      expect(
        (activeMock!.fetchSpy.mock.calls as [Request | string][])
          .map(([req]) => (typeof req === 'string' ? req : req.url))
          .some((url) => url.includes('/users/me/tasks') && url.includes('filter=all')),
      ).toBe(true),
    );

    // 広い画面では詳細ページへ移らず、オーバーレイで開いて選択を URL に持つ
    await userEvent.click(canvas.getByRole('link', { name: '仕様書のレビュー' }));
    await waitFor(() => expect(window.location.search).toContain('selected=FE-1'));

    // オーバーレイの中に選んだタスクの詳細が出て、読み込みの失敗は出ない
    const dialog = await screen.findByRole('dialog');
    await expect(
      within(dialog).findByRole('heading', { name: '仕様書のレビュー' }),
    ).resolves.toBeInTheDocument();
    await expect(within(dialog).queryByText('タスクの読み込みに失敗しました')).toBeNull();
  },
};

const manyTasks = Array.from({ length: 51 }, (_, index) => ({
  ...sampleTasks[0],
  id: `task-${index + 1}`,
  seq_id: index + 1,
  seq_key: `FE-${index + 1}`,
  title: `割り当てタスク ${index + 1}`,
}));

export const Paginated: Story = {
  name: '51件のページングとフィルター連動',
  beforeEach: mockDecoratorBeforeEach({ tasks: manyTasks }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('51件')).resolves.toBeInTheDocument();
    await expect(canvas.findByText('割り当てタスク 50')).resolves.toBeInTheDocument();
    await expect(canvas.queryByText('割り当てタスク 51')).toBeNull();

    await userEvent.click(canvas.getByRole('button', { name: 'もっと見る' }));
    await expect(canvas.findByText('割り当てタスク 51')).resolves.toBeInTheDocument();
    await expect(canvas.queryByRole('button', { name: 'もっと見る' })).toBeNull();

    const taskRequestUrls = () =>
      (activeMock!.fetchSpy.mock.calls as [Request | string][])
        .map(([req]) => (typeof req === 'string' ? req : req.url))
        .filter((url) => url.includes('/users/me/tasks'));
    await expect(taskRequestUrls().some((url) => url.includes('limit=100'))).toBe(true);

    await userEvent.click(canvas.getByRole('button', { name: 'すべて' }));
    await waitFor(async () => {
      const lastUrl = taskRequestUrls().at(-1);
      await expect(lastUrl).toContain('filter=all');
      await expect(lastUrl).toContain('limit=50');
      await expect(lastUrl).toContain('offset=0');
    });
    await expect(canvas.findByRole('button', { name: 'もっと見る' })).resolves.toBeInTheDocument();
  },
};

export const Loading: Story = {
  name: 'ロード中',
  beforeEach: mockDecoratorBeforeEach({ hang: true }),
};
