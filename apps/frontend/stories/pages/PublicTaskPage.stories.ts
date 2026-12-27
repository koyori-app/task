import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { expect, fn, within } from 'storybook/test';
import PublicTaskPage from '@/components/tasks/PublicTaskPage.vue';
import type {
  ErrorData,
  PublicTaskData,
} from '@/pages/@tenant/projects/@projectKey/tasks/@taskId/+data';

const TENANT_ID = '11111111-2222-3333-4444-555555555555';
const PROJECT_ID = '66666666-7777-8888-9999-aaaaaaaaaaaa';
const TASK_ID = 'bbbbbbbb-cccc-dddd-eeee-ffffffffffff';
const BASE = `/v1/tenants/${TENANT_ID}/projects/${PROJECT_ID}`;
const TASK_BASE = `${BASE}/tasks/${TASK_ID}`;
const ROUTE = { tenant: 'acme', projectKey: 'ENG', taskId: 'ENG-42' };
const RESOLVED = {
  tenantDisplayId: 'acme',
  projectKey: 'ENG',
  tenantId: TENANT_ID,
  projectId: PROJECT_ID,
};

const publicData: PublicTaskData = {
  mode: 'public',
  route: ROUTE,
  descriptionHtml: '<p>アカウントが無くても読める説明です。</p>',
  descriptionSource: 'アカウントが無くても読める説明です。',
  resolved: RESOLVED,
  publicAccess: { attachments: true, reviews: false },
  task: {
    id: TASK_ID,
    project_id: PROJECT_ID,
    seq_id: 42,
    title: '公開タスクの見本',
    description: 'アカウントが無くても読める説明です。',
    status_id: 'status-1',
    members_only: false,
  } as PublicTaskData['task'],
};

const errorData: ErrorData = {
  mode: 'error',
  route: ROUTE,
  descriptionHtml: null,
  descriptionSource: null,
  resolved: null,
  status: 404,
  message: 'このタスクは閲覧できません。',
};

const jsonResponse = (data: unknown, status = 200) =>
  new Response(JSON.stringify(data), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });

let fetchSpy: ReturnType<typeof fn>;

function createFetchSpy() {
  return fn().mockImplementation(async (input: RequestInfo | URL) => {
    const url = input instanceof Request ? input.url : String(input);
    const path = new URL(url, 'http://localhost').pathname.replace(/^\/api/, '');
    if (path === `${BASE}/statuses`) {
      return jsonResponse([{ id: 'status-1', name: '進行中' }]);
    }
    if (path === `${TASK_BASE}/comments`) {
      return jsonResponse({
        comments: [
          {
            id: 'c1',
            user: { name: '田中太郎' },
            body: '公開コメントです。',
            is_deleted: false,
            replies: [],
          },
        ],
        mentions: {},
      });
    }
    if (path === `${TASK_BASE}/activities`) {
      return jsonResponse({ activities: [], total: 0, next_cursor: null });
    }
    if (path === `${TASK_BASE}/relations`) {
      return jsonResponse({ parent: null, subtasks: [], blocks: [], blocked_by: [] });
    }
    if (path === `${TASK_BASE}/attachments`) {
      return jsonResponse({
        attachments: [{ id: 'att1', drive_file_id: 'file-1', name: 'spec.pdf' }],
      });
    }
    if (path === `${TASK_BASE}/forge`) {
      return jsonResponse({ pull_requests: [] });
    }
    return jsonResponse({ message: 'not found' }, 404);
  });
}

// 公開画面は描画直後（setup の watch）に読み込むので、ストーリーの beforeEach より前に
// fetch を差し替えておく必要がある。decorator は部品の setup より先に呼ばれる。
const meta = {
  title: 'Pages/PublicTaskPage',
  component: PublicTaskPage,
  decorators: [
    (story) => {
      fetchSpy = createFetchSpy();
      globalThis.fetch = fetchSpy as unknown as typeof fetch;
      return { components: { story }, template: '<story />' };
    },
  ],
  parameters: {
    layout: 'fullscreen',
    docs: {
      description: {
        component:
          '公開タスクの読み取り専用ページ。書き込みや管理系の API は呼ばず、許可された添付・レビューだけを補足で読む。',
      },
    },
  },
} satisfies Meta<typeof PublicTaskPage>;

export default meta;
type Story = StoryObj<typeof meta>;

export const PublicReadOnly: Story = {
  name: '公開タスク（読み取り専用）',
  args: { data: publicData },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(
      canvas.findByRole('heading', { name: '公開タスクの見本' }),
    ).resolves.toBeInTheDocument();
    await expect(canvas.findByText('公開コメントです。')).resolves.toBeInTheDocument();
    await expect(canvas.findByText(/進行中/)).resolves.toBeInTheDocument();
    await expect(canvas.findByText('spec.pdf')).resolves.toBeInTheDocument();
    const urls = (fetchSpy!.mock.calls as [Request | string][]).map(([req]) =>
      typeof req === 'string' ? req : req.url,
    );
    await expect(urls.some((u) => u.includes('/attachments'))).toBe(true);
    await expect(urls.some((u) => u.includes('/reviews'))).toBe(false);
    await expect(canvas.queryByRole('button')).not.toBeInTheDocument();
  },
};

export const ErrorState: Story = {
  name: '閲覧できない（404）',
  args: { data: errorData },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('このタスクは閲覧できません。')).resolves.toBeInTheDocument();
    await expect(canvas.findByRole('button', { name: '再試行' })).resolves.toBeInTheDocument();
  },
};
