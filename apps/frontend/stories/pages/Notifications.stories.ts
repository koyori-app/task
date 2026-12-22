import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { expect, fn, userEvent, waitFor, within } from 'storybook/test';
import { provide } from 'vue';
import { QueryClient, VUE_QUERY_CLIENT } from '@tanstack/vue-query';
import NotificationsPage from '@/pages/notifications/+Page.vue';

const PAGE_CONTEXT_KEY = 'vike-vue:usePageContext';
const TENANT_UUID = '11111111-1111-1111-1111-111111111111';
const PROJECT = { tenant_id: TENANT_UUID, id: 'proj-1', key: 'FE' };

const tenants = [
  {
    id: TENANT_UUID,
    display_id: 'acme',
    name: 'Acme',
    description: '',
    icon_url: '',
    owner_id: '00000000-0000-0000-0000-000000000002',
    require_2fa: false,
  },
];

type Row = {
  id: string;
  notification_type: string;
  payload: unknown;
  project: typeof PROJECT | null;
  task: { id: string; seq_id: number; title: string } | null;
  cursor: string;
  read_at: string | null;
  created_at: string;
};

function row(i: number, overrides: Partial<Row> = {}): Row {
  return {
    id: `n-${i}`,
    notification_type: 'comment_added',
    payload: { author: 'alice' },
    project: PROJECT,
    task: { id: `task-${i}`, seq_id: i, title: `タスク ${i}` },
    cursor: `c-${i}`,
    read_at: '2026-12-01T00:00:00Z',
    created_at: new Date(Date.now() - i * 60_000).toISOString(),
    ...overrides,
  };
}

const sampleRows = (): Row[] => [
  row(1, {
    notification_type: 'assigned',
    payload: { assigned_by: 'alice', role: 'assignee' },
    task: { id: 'task-1', seq_id: 1, title: 'ログイン画面' },
    read_at: null,
  }),
  row(2, {
    notification_type: 'review_round_created',
    payload: { reviewer: 'bob', pr_number: 618, round: 1 },
    task: null,
    read_at: null,
  }),
  row(3, { payload: { author: 'carol' } }),
  row(4, { notification_type: 'deadline_soon', payload: null, task: null }),
];

type MockOptions = { rows?: () => Row[]; listStatus?: number; markStatus?: number; hang?: boolean };

const PAGE_SIZE = 30;

function createMockFetch(options: MockOptions = {}) {
  const original = globalThis.fetch;
  const rows = (options.rows ?? sampleRows)();
  let listStatus = options.listStatus ?? 200;
  const fetchSpy = fn().mockImplementation(async (req: Request | string) => {
    const url = new URL(typeof req === 'string' ? req : req.url, 'http://localhost');
    const method = typeof req === 'string' ? 'GET' : req.method;
    const json = (data: unknown, status = 200) =>
      new Response(data === null ? null : JSON.stringify(data), {
        status,
        headers: { 'Content-Type': 'application/json' },
      });
    if (/\/v1\/tenants\/?$/.test(url.pathname)) return json(tenants);
    if (options.hang) return new Promise<Response>(() => {});
    if (method === 'PATCH') {
      if (options.markStatus) return json({ message: 'server error' }, options.markStatus);
      const now = new Date().toISOString();
      if (url.pathname.endsWith('/read-all')) {
        for (const r of rows) r.read_at ??= now;
        return json(null, 204);
      }
      const id = url.pathname.match(/notifications\/([^/]+)\/read$/)?.[1];
      const target = rows.find((r) => r.id === id);
      if (!target) return json({ message: 'not found' }, 404);
      target.read_at ??= now;
      return json(target);
    }
    if (listStatus !== 200) return json({ message: 'server error' }, listStatus);
    const limit = Number(url.searchParams.get('limit') ?? 50);
    const cursor = url.searchParams.get('cursor');
    const start = cursor ? rows.findIndex((r) => r.cursor === cursor) + 1 : 0;
    const page = rows.slice(start, start + limit);
    return json({
      unread_count: rows.filter((r) => !r.read_at).length,
      next_cursor: start + limit < rows.length ? (page.at(-1)?.cursor ?? null) : null,
      notifications: page,
    });
  });
  globalThis.fetch = fetchSpy;
  return {
    fetchSpy,
    setListStatus: (status: number) => {
      listStatus = status;
    },
    restore: () => {
      globalThis.fetch = original;
    },
  };
}

let activeMock: ReturnType<typeof createMockFetch> | null = null;

function withMock(options: MockOptions = {}) {
  return () => {
    activeMock = createMockFetch(options);
    return () => {
      activeMock?.restore();
      activeMock = null;
    };
  };
}

function calls(method: string, pathSuffix: RegExp) {
  return (activeMock!.fetchSpy.mock.calls as [Request | string][])
    .map(([req]) => (typeof req === 'string' ? { method: 'GET', url: req } : req))
    .filter((req) => req.method === method && pathSuffix.test(new URL(req.url).pathname));
}

const meta = {
  title: 'Pages/Notifications',
  component: NotificationsPage,
  parameters: {
    layout: 'padded',
    docs: {
      description: {
        component:
          '自分あての通知の一覧（/notifications）。fetch モックで通知 API とテナント一覧（tenant_id → display_id）を差し替え済み。',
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
        provide(PAGE_CONTEXT_KEY, { urlPathname: '/notifications', routeParams: {} });
      },
      template: '<story />',
    }),
  ],
} satisfies Meta<typeof NotificationsPage>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Default: Story = {
  name: '既読・未読・レビュー・タスクが混ざる',
  beforeEach: withMock(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(
      canvas.findByText('alice があなたを担当に追加しました'),
    ).resolves.toBeInTheDocument();
    const rows = canvas.getAllByTestId('notification-row');
    await expect(rows).toHaveLength(4);
    await expect(rows[0]).toHaveAttribute('data-unread', 'true');
    await expect(within(rows[0]!).getByText('未読')).toBeInTheDocument();
    await expect(rows[2]).not.toHaveAttribute('data-unread');
    await expect(within(rows[2]!).queryByText('未読')).toBeNull();

    await waitFor(() =>
      expect(within(rows[0]!).getByRole('link')).toHaveAttribute(
        'href',
        '/acme/projects/FE/tasks/FE-1',
      ),
    );
    await expect(within(rows[0]!).getByText('FE-1 ログイン画面')).toBeInTheDocument();
    await expect(within(rows[1]!).getByRole('link')).toHaveAttribute(
      'href',
      '/acme/projects/FE/reviews/618',
    );
    // タスクの無い通知は本文を省略せず折り返す。プロジェクト一覧が引けなくても key を出す
    const reviewText = within(rows[1]!).getByText(/bob が PR #618 のレビュー/);
    await expect(reviewText).not.toHaveClass('truncate');
    await expect(within(rows[1]!).getByText('FE')).toBeInTheDocument();
    // 古い行で payload が null でも落ちず、1970 年の日時も出さない
    await expect(within(rows[3]!).getByText('期限が近づいています')).toBeInTheDocument();
  },
};

export const Empty: Story = {
  name: '通知なし',
  beforeEach: withMock({ rows: () => [] }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('通知はありません')).resolves.toBeInTheDocument();
    await expect(canvas.getByRole('button', { name: 'すべて既読にする' })).toBeDisabled();
  },
};

export const Loading: Story = {
  name: '読み込み中',
  beforeEach: withMock({ hang: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByLabelText('読み込み中')).resolves.toBeInTheDocument();
  },
};

export const LoadError: Story = {
  name: '取得失敗と再試行',
  beforeEach: withMock({ listStatus: 500 }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('通知の読み込みに失敗しました')).resolves.toBeInTheDocument();
    activeMock!.setListStatus(200);
    await userEvent.click(canvas.getByRole('button', { name: '再試行' }));
    await expect(
      canvas.findByText('alice があなたを担当に追加しました'),
    ).resolves.toBeInTheDocument();
  },
};

export const MarkOneRead: Story = {
  name: '1 件を既読にする',
  beforeEach: withMock(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await canvas.findByText('alice があなたを担当に追加しました');
    const first = () => canvas.getAllByTestId('notification-row')[0]!;
    await userEvent.click(within(first()).getByRole('button', { name: '既読にする' }));

    await waitFor(() => expect(within(first()).queryByText('未読')).toBeNull());
    await expect(calls('PATCH', /\/notifications\/n-1\/read$/)).toHaveLength(1);
    await expect(first()).not.toHaveAttribute('data-unread');
  },
};

export const MarkAllRead: Story = {
  name: 'すべて既読にする',
  beforeEach: withMock(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await canvas.findByText('alice があなたを担当に追加しました');
    const button = canvas.getByRole('button', { name: 'すべて既読にする' });
    await waitFor(() => expect(button).toBeEnabled());
    await userEvent.click(button);

    await waitFor(() => expect(canvas.queryAllByText('未読')).toHaveLength(0));
    await expect(calls('PATCH', /\/notifications\/read-all$/)).toHaveLength(1);
    await expect(canvas.getByRole('button', { name: 'すべて既読にする' })).toBeDisabled();
  },
};

export const LoadMore: Story = {
  name: 'もっと見る（31 件）',
  beforeEach: withMock({ rows: () => Array.from({ length: 31 }, (_, i) => row(i + 1)) }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await canvas.findByText('FE-30 タスク 30');
    await expect(canvas.getAllByTestId('notification-row')).toHaveLength(PAGE_SIZE);
    await expect(canvas.queryByText('FE-31 タスク 31')).toBeNull();

    await userEvent.click(canvas.getByRole('button', { name: 'もっと見る' }));
    await expect(canvas.findByText('FE-31 タスク 31')).resolves.toBeInTheDocument();
    const listCalls = calls('GET', /\/users\/me\/notifications$/).map((req) => new URL(req.url));
    await expect(listCalls.some((url) => url.searchParams.get('cursor') === 'c-30')).toBe(true);
    await expect(canvas.queryByRole('button', { name: 'もっと見る' })).toBeNull();
  },
};

export const LoadMoreFails: Story = {
  name: 'もっと見るの失敗は一覧を残す',
  beforeEach: withMock({ rows: () => Array.from({ length: 31 }, (_, i) => row(i + 1)) }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await canvas.findByText('FE-30 タスク 30');
    activeMock!.setListStatus(500);
    await userEvent.click(canvas.getByRole('button', { name: 'もっと見る' }));

    await expect(canvas.findByRole('alert')).resolves.toHaveTextContent(
      '続きを読み込めませんでした',
    );
    await expect(canvas.getAllByTestId('notification-row')).toHaveLength(PAGE_SIZE);
    await expect(canvas.queryByText('通知の読み込みに失敗しました')).toBeNull();

    activeMock!.setListStatus(200);
    await userEvent.click(canvas.getByRole('button', { name: 'もう一度読み込む' }));
    await expect(canvas.findByText('FE-31 タスク 31')).resolves.toBeInTheDocument();
    await expect(canvas.queryByRole('alert')).toBeNull();
  },
};

export const MarkReadFails: Story = {
  name: '既読の失敗',
  beforeEach: withMock({ markStatus: 500 }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await canvas.findByText('alice があなたを担当に追加しました');
    const first = canvas.getAllByTestId('notification-row')[0]!;
    await userEvent.click(within(first).getByRole('button', { name: '既読にする' }));

    await waitFor(() => expect(calls('PATCH', /\/notifications\/n-1\/read$/)).toHaveLength(1));
    await waitFor(() =>
      expect(within(first).getByRole('button', { name: '既読にする' })).toBeEnabled(),
    );
    await expect(first).toHaveAttribute('data-unread', 'true');
    await expect(within(first).getByText('未読')).toBeInTheDocument();
  },
};

export const OpenMarksRead: Story = {
  name: 'リンクを開くと既読にする',
  beforeEach: withMock(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await canvas.findByText('alice があなたを担当に追加しました');
    const first = () => canvas.getAllByTestId('notification-row')[0]!;
    const link = await waitFor(() => {
      const el = within(first()).getByRole('link');
      expect(el).toHaveAttribute('href', '/acme/projects/FE/tasks/FE-1');
      return el;
    });
    // 遷移はストーリーの外へ出るので止める。既読の要求は遷移を止めなくても飛ぶ
    link.addEventListener('click', (event) => event.preventDefault(), { once: true });
    await userEvent.click(link);

    await waitFor(() => expect(calls('PATCH', /\/notifications\/n-1\/read$/)).toHaveLength(1));
    await waitFor(() => expect(first()).not.toHaveAttribute('data-unread'));
  },
};
