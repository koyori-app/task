import { afterEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createSSRApp } from 'vue';
import { renderToString } from 'vue/server-renderer';
import { timelineDateTime } from '@/lib/activity-timeline';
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

const ACTIVITY_AT = '2026-12-27T05:22:26.056048Z';
// 公開では利用者・ステータスの表を引けない。表が無くても文になる種別を並べる
const ACTIVITIES = [
  {
    id: 'a1',
    event_type: 'status_changed',
    payload: { from: '未着手', to: '完了' },
    user: null,
    created_at: ACTIVITY_AT,
  },
  {
    id: 'a2',
    event_type: 'assignee_added',
    payload: { user_id: '99999999-0000-0000-0000-000000000001' },
    user: null,
    created_at: ACTIVITY_AT,
  },
  {
    id: 'a3',
    event_type: 'label_added',
    payload: { name: 'bug' },
    user: null,
    created_at: ACTIVITY_AT,
  },
  { id: 'a4', event_type: 'mystery_event', payload: {}, user: null, created_at: ACTIVITY_AT },
  {
    id: 'a5',
    event_type: 'forge_pull_request_linked',
    payload: { number: 12, title: 'PR 題', html_url: 'https://github.com/acme/app/pull/12' },
    user: null,
    created_at: ACTIVITY_AT,
  },
  // 公開では名前を出さないので、短い形（「コメント」「自分の担当分を完了に」）にしない
  { id: 'a6', event_type: 'comment_added', payload: {}, user: null, created_at: ACTIVITY_AT },
  { id: 'a7', event_type: 'assignee_completed', payload: {}, user: null, created_at: ACTIVITY_AT },
];

type Backend = {
  requests: string[];
  statusesStatus?: number;
  commentsPages?: unknown[][];
  findingsStatus?: number;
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
          activities: ACTIVITIES,
          total: ACTIVITIES.length,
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
          pull_requests: [
            {
              id: 'pr1',
              number: 7,
              title: 'PR 題',
              state: 'open',
              repo_owner: 'acme',
              repo_name: 'app',
            },
          ],
          commits: [],
          branches: [],
          repository: null,
          issue: null,
        });
      }
      if (path === `${BASE}/reviews`) {
        return jsonResponse([
          {
            id: 'r1',
            project_id: PROJECT_ID,
            pr_number: 7,
            round: 1,
            head_sha: 'abc',
            reviewer: { id: 'u1', username: 'alice' },
            reviewer_left_tenant: false,
            summary: '総評その1',
            pr_title: 'PR 題',
            pr_author: 'alice',
            created_at: '2026-01-01T00:00:00Z',
            finding_count: 1,
          },
        ]);
      }
      if (path === `${BASE}/review-findings`) {
        if (options.findingsStatus && options.findingsStatus >= 400) {
          return jsonResponse({ message: 'error' }, options.findingsStatus);
        }
        return jsonResponse([
          {
            id: 'f1',
            review_id: 'r1',
            pr_number: 7,
            round: 1,
            severity: 'high',
            title: '指摘タイトル',
            body: '指摘の本文',
            file: null,
            line: null,
            state: 'open',
            deferred_task_id: null,
            fixed_by: null,
            created_at: '2026-01-01T00:00:00Z',
            updated_at: '2026-01-01T00:00:00Z',
            transitions: [],
            available_actions: [],
          },
        ]);
      }
      if (path === `${BASE}/reviews/pull-requests`) {
        return jsonResponse([
          {
            pr_number: 7,
            rounds: 2,
            pr_title: 'PR 題',
            pr_author: 'alice',
            unresolved: 0,
            blocking: 0,
            blocking_fixed: 0,
            unresolved_fixed: 0,
            repository: 'acme/app',
            host: 'github',
            host_url: 'https://github.com',
            html_url: null,
            last_reviewed_at: null,
            state: 'open',
            merged_at: null,
            merge_effects_processed_at: null,
            pull_request_id: null,
          },
          {
            pr_number: 99,
            rounds: 5,
            pr_title: '別タスクの PR',
            pr_author: 'bob',
            unresolved: 0,
            blocking: 0,
            blocking_fixed: 0,
            unresolved_fixed: 0,
            repository: 'acme/app',
            host: 'github',
            host_url: 'https://github.com',
            html_url: null,
            last_reviewed_at: null,
            state: 'open',
            merged_at: null,
            merge_effects_processed_at: null,
            pull_request_id: null,
          },
        ]);
      }
      return jsonResponse({ message: 'not found' }, 404);
    }),
  );
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('PublicTaskPage', () => {
  it('does not fetch or show the loading text during SSR', async () => {
    const fetchMock = vi.fn(async () => jsonResponse({ message: 'not found' }, 404));
    vi.stubGlobal('fetch', fetchMock);
    const app = createSSRApp(PublicTaskPage, { data: taskData() });
    const html = await renderToString(app);
    expect(html).toContain('公開タスク');
    expect(html).not.toContain('読み込み中');
    // 活動の日時は閲覧者の時間帯で変わるので、SSR では描かない
    expect(html).not.toContain('data-public-activity');
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it('renders activities as Japanese lines with the local date and time', async () => {
    stubBackend({ requests: [] });
    const wrapper = mount(PublicTaskPage, { props: { data: taskData() } });
    await flushPromises();
    await vi.waitFor(() => expect(wrapper.findAll('[data-public-activity]')).toHaveLength(7));
    const rows = wrapper.findAll('[data-public-activity]');
    const texts = rows.map((row) => row.text());
    expect(texts[0]).toContain('ステータス: 未着手 → 完了');
    expect(texts[1]).toContain('担当者を追加');
    expect(texts[2]).toContain('ラベルを追加: bug');
    expect(texts[3]).toContain('操作しました');
    const pr = rows[4]!.get('a');
    expect(pr.text()).toBe('#12');
    expect(pr.attributes('href')).toBe('https://github.com/acme/app/pull/12');
    expect(texts[5]).toContain('コメントしました');
    expect(texts[6]).toContain('担当者が担当分を完了にしました');
    // 長いコミットメッセージや題が狭い画面で横にはみ出さない
    expect(rows[0]!.element.parentElement!.classList).toContain('wrap-anywhere');
    for (const [index, row] of rows.entries()) {
      expect(texts[index]).not.toMatch(/status_changed|assignee_added|label_added|mystery_event/);
      expect(texts[index]).not.toMatch(/T\d{2}:\d{2}:\d{2}/);
      expect(texts[index]).toContain(timelineDateTime(ACTIVITY_AT));
      expect(row.get('time').attributes('datetime')).toBe(ACTIVITY_AT);
    }
  });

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
    expect(wrapper.text()).toContain('PR #7');
    expect(wrapper.text()).toContain('R2');
    expect(wrapper.text()).toContain('総評その1');
    expect(wrapper.text()).toContain('指摘タイトル');
    expect(wrapper.text()).toContain('指摘の本文');
    expect(wrapper.text()).not.toContain('別タスクの PR');
    expect(requests.some((r) => r.includes('/attachments'))).toBe(true);
    expect(requests.some((r) => r.includes('/reviews/pull-requests'))).toBe(true);
    const roundsRequest = requests.find((r) => r.startsWith(`${BASE}/reviews?`));
    expect(roundsRequest).toContain('pr=7');
    expect(roundsRequest).toContain('repo=acme%2Fapp');
    expect(roundsRequest).toContain('host=github');
    expect(requests.some((r) => r.startsWith(`${BASE}/review-findings?`))).toBe(true);
  });

  it('shows an error with retry when the review findings request fails', async () => {
    const requests: string[] = [];
    stubBackend({ requests, findingsStatus: 429 });
    const wrapper = mount(PublicTaskPage, {
      props: {
        data: taskData({ publicAccess: { attachments: true, reviews: true } }),
      },
    });
    await flushPromises();
    await vi.waitFor(() =>
      expect(wrapper.text()).toContain(
        'アクセスが集中しています。しばらくしてから再試行してください。',
      ),
    );
    expect(wrapper.text()).not.toContain('総評その1');
    expect(wrapper.find('button').text()).toBe('再試行');
  });

  it('renders mentions as names and marks deleted comments', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = input instanceof Request ? input.url : input.toString();
        const path = new URL(url, 'http://localhost').pathname;
        if (path === `${BASE}/statuses`) return jsonResponse([]);
        if (path === `${TASK_BASE}/comments`) {
          return jsonResponse({
            comments: [
              {
                id: 'c1',
                user: { name: 'Alice' },
                body: '確認は <@11111111-2222-3333-4444-555555555555> まで',
                is_deleted: false,
                replies: [
                  {
                    id: 'r1',
                    user: { name: 'Bob' },
                    body: null,
                    is_deleted: true,
                  },
                ],
              },
            ],
            mentions: {
              '11111111-2222-3333-4444-555555555555': {
                status: 'member',
                name: '田中',
                avatar_url: null,
              },
            },
          });
        }
        if (path === `${TASK_BASE}/activities`) {
          return jsonResponse({ activities: [], total: 0, next_cursor: null });
        }
        if (path === `${TASK_BASE}/relations`) {
          return jsonResponse({ parent: null, subtasks: [], blocks: [], blocked_by: [] });
        }
        if (path === `${TASK_BASE}/forge`) {
          return jsonResponse({ pull_requests: [], commits: [], branches: [] });
        }
        return jsonResponse({ message: 'not found' }, 404);
      }),
    );
    const wrapper = mount(PublicTaskPage, { props: { data: taskData() } });
    await flushPromises();
    await vi.waitFor(() => expect(wrapper.text()).toContain('田中'));
    expect(wrapper.text()).toContain('@田中');
    expect(wrapper.text()).not.toContain('<@11111111');
    expect(wrapper.text()).toContain('削除されたコメント');
  });

  it('offers a sign-in link for a 401 error and distinguishes suspended accounts', async () => {
    const wrapper = mount(PublicTaskPage, {
      props: { data: { ...errorData(), status: 401, message: 'サインインが必要です。' } },
    });
    expect(wrapper.find('a').attributes('href')).toContain('/signin?redirect_after=');
    // 未認証で非公開タスクが 404 になった場合もサインインの導線を出す
    const hidden = mount(PublicTaskPage, {
      props: { data: { ...errorData(), unauthenticated: true } },
    });
    expect(hidden.text()).toContain('このタスクは閲覧できません。');
    expect(hidden.find('a').attributes('href')).toContain('/signin?redirect_after=');
    const suspended = mount(PublicTaskPage, {
      props: {
        data: { ...errorData(), status: 403, message: 'このアカウントは停止されています。' },
      },
    });
    expect(suspended.text()).toContain('このアカウントは停止されています。');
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
