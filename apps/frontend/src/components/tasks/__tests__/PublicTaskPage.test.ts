import { afterEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import PublicTaskPage from '../PublicTaskPage.vue';
import type {
  ErrorData,
  PublicTaskData,
} from '@/pages/@tenant/projects/@projectKey/tasks/@taskId/+data';

const TENANT_ID = '11111111-2222-3333-4444-555555555555';
const PROJECT_ID = '66666666-7777-8888-9999-aaaaaaaaaaaa';
const TASK_ID = 'bbbbbbbb-cccc-dddd-eeee-ffffffffffff';
const BASE = `/api/v1/tenants/${TENANT_ID}/projects/${PROJECT_ID}`;
const TASK_BASE = `${BASE}/tasks/${TASK_ID}`;

const ROUTE = { tenant: 'acme', projectKey: 'ENG', taskId: 'ENG-42' };
const RESOLVED = {
  tenantDisplayId: 'acme',
  projectKey: 'ENG',
  tenantId: TENANT_ID,
  projectId: PROJECT_ID,
};

function taskData(overrides: Partial<PublicTaskData> = {}): PublicTaskData {
  return {
    mode: 'public',
    route: ROUTE,
    descriptionHtml: '<p>説明</p>',
    descriptionSource: '説明',
    resolved: RESOLVED,
    publicAccess: { attachments: false, reviews: false },
    task: {
      id: TASK_ID,
      project_id: PROJECT_ID,
      seq_id: 42,
      title: '公開タスク',
      description: '説明',
      status_id: 'status-1',
      members_only: false,
    } as PublicTaskData['task'],
    ...overrides,
  };
}

function errorData(): ErrorData {
  return {
    mode: 'error',
    route: ROUTE,
    descriptionHtml: null,
    descriptionSource: null,
    resolved: null,
    status: 404,
    message: 'このタスクは閲覧できません。',
  };
}

function jsonResponse(body: unknown, status = 200, headers: Record<string, string> = {}) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json', ...headers },
  });
}

type Backend = {
  requests: string[];
  statusesStatus?: number;
  commentsPages?: unknown[][];
};

function stubBackend(options: Backend) {
  const { requests } = options;
  const commentsPages = options.commentsPages ?? [
    [{ id: 'c1', user: { name: 'Alice' }, body: '1 ページ目', is_deleted: false, replies: [] }],
  ];
  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: RequestInfo | URL) => {
      const url = input instanceof Request ? input.url : input.toString();
      const parsed = new URL(url, 'http://localhost');
      const path = parsed.pathname;
      requests.push(path + parsed.search);
      if (path === `${BASE}/statuses`) {
        if (options.statusesStatus && options.statusesStatus >= 400) {
          return jsonResponse({ message: 'error' }, options.statusesStatus);
        }
        return jsonResponse([{ id: 'status-1', name: '進行中' }]);
      }
      if (path === `${TASK_BASE}/comments`) {
        const cursor = parsed.searchParams.get('cursor');
        const index = cursor ? Number(cursor.replace('page-', '')) : 0;
        const page = commentsPages[index] ?? [];
        const next = index + 1 < commentsPages.length ? `page-${index + 1}` : null;
        return jsonResponse(
          { comments: page, mentions: {} },
          200,
          next ? { 'x-next-cursor': next } : {},
        );
      }
      if (path === `${TASK_BASE}/activities`) {
        return jsonResponse({
          activities: [
            { id: 'a1', event_type: 'task_updated', created_at: '2026-01-01T00:00:00Z' },
          ],
          total: 1,
          next_cursor: null,
        });
      }
      if (path === `${TASK_BASE}/relations`) {
        return jsonResponse({
          parent: null,
          subtasks: [{ id: 'sub1', title: '子タスク' }],
          blocks: [],
          blocked_by: [],
        });
      }
      if (path === `${TASK_BASE}/attachments`) {
        return jsonResponse({
          attachments: [{ id: 'att1', drive_file_id: 'file-1', name: 'spec.pdf' }],
        });
      }
      if (path === `${TASK_BASE}/forge`) {
        return jsonResponse({
          pull_requests: [{ id: 'pr1', number: 7, title: 'PR 題', state: 'open' }],
        });
      }
      if (path === `${BASE}/reviews/pull-requests`) {
        return jsonResponse([{ id: 'r1', round: 2 }]);
      }
      return jsonResponse({ message: 'not found' }, 404);
    }),
  );
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('PublicTaskPage', () => {
  it('renders the error state with a retry button', async () => {
    const wrapper = mount(PublicTaskPage, { props: { data: errorData() } });
    expect(wrapper.text()).toContain('このタスクは閲覧できません。');
    expect(wrapper.find('button').text()).toBe('再試行');
  });

  it('loads only read-only supplements and merges comment pages', async () => {
    const requests: string[] = [];
    stubBackend({
      requests,
      commentsPages: [
        [{ id: 'c1', user: { name: 'Alice' }, body: '1 ページ目', is_deleted: false, replies: [] }],
        [{ id: 'c2', user: { name: 'Bob' }, body: '2 ページ目', is_deleted: false, replies: [] }],
      ],
    });
    const wrapper = mount(PublicTaskPage, { props: { data: taskData() } });
    await flushPromises();
    await vi.waitFor(() => expect(wrapper.text()).toContain('2 ページ目'));

    expect(wrapper.text()).toContain('公開タスク');
    expect(wrapper.text()).toContain('進行中');
    expect(wrapper.text()).toContain('1 ページ目');
    expect(wrapper.text()).toContain('子タスク');
    expect(wrapper.text()).toContain('PR 題');
    expect(wrapper.html()).toContain('<p>説明</p>');

    // 許可されていない添付・レビューと、書き込み・管理系は呼ばない。
    expect(requests.some((r) => r.includes('/attachments'))).toBe(false);
    expect(requests.some((r) => r.includes('/reviews'))).toBe(false);
    expect(requests.some((r) => r.includes('/assignable-users'))).toBe(false);
    expect(requests.some((r) => r.includes('/members'))).toBe(false);
    expect(requests.filter((r) => r.includes('/comments'))).toHaveLength(2);
    expect(requests.some((r) => r.includes('cursor=page-1'))).toBe(true);
  });

  it('requests attachments and reviews only when public access allows them', async () => {
    const requests: string[] = [];
    stubBackend({ requests });
    const wrapper = mount(PublicTaskPage, {
      props: {
        data: taskData({ publicAccess: { attachments: true, reviews: true } }),
      },
    });
    await flushPromises();
    await vi.waitFor(() => expect(wrapper.text()).toContain('spec.pdf'));

    expect(wrapper.find('a').attributes('href')).toBe('/api/v1/drive/files/file-1/content');
    expect(wrapper.text()).toContain('R2');
    expect(requests.some((r) => r.includes('/attachments'))).toBe(true);
    expect(requests.some((r) => r.includes('/reviews/pull-requests'))).toBe(true);
  });

  it('shows a distinct message for rate limiting', async () => {
    const requests: string[] = [];
    stubBackend({ requests, statusesStatus: 429 });
    const wrapper = mount(PublicTaskPage, { props: { data: taskData() } });
    await flushPromises();
    await vi.waitFor(() => expect(wrapper.text()).toContain('アクセスが集中しています'));
    expect(wrapper.text()).toContain('再試行');
  });
});
