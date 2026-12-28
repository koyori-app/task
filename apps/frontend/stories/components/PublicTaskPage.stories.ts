import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { expect, fn, waitFor } from 'storybook/test';

import PublicTaskPage from '@/components/tasks/PublicTaskPage.vue';
import type { PublicTaskData } from '@/pages/@tenant/projects/@projectKey/tasks/@taskId/+data';

const TENANT_UUID = '11111111-2222-3333-4444-555555555555';
const PROJECT_UUID = '66666666-7777-8888-9999-aaaaaaaaaaaa';
const TASK_UUID = 'bbbbbbbb-cccc-dddd-eeee-ffffffffffff';
const AT = '2026-07-14T05:22:26.056048Z';

// 公開では利用者・ステータスの表を引けない。表が無くても文になる種別を並べる
const activities = [
  { event_type: 'status_changed', payload: { from: '未着手', to: '完了' } },
  { event_type: 'assignee_added', payload: { user_id: '99999999-0000-0000-0000-000000000001' } },
  { event_type: 'label_added', payload: { name: 'bug' } },
  {
    event_type: 'forge_pull_request_linked',
    payload: { number: 12, title: 'PR 題', html_url: 'https://github.com/acme/app/pull/12' },
  },
].map((item, index) => ({ id: `a${index}`, user: null, created_at: AT, ...item }));

const jsonResponse = (data: unknown) =>
  new Response(JSON.stringify(data), {
    status: 200,
    headers: { 'Content-Type': 'application/json' },
  });

function mockFetch() {
  const original = globalThis.fetch;
  globalThis.fetch = fn().mockImplementation(async (req: Request | string) => {
    const url = typeof req === 'string' ? req : req.url;
    const pathname = new URL(url, 'http://localhost').pathname;
    if (pathname.endsWith('/statuses')) return jsonResponse([{ id: 's1', name: '進行中' }]);
    if (pathname.endsWith('/comments')) return jsonResponse({ comments: [], mentions: {} });
    if (pathname.endsWith('/activities'))
      return jsonResponse({ activities, total: activities.length, next_cursor: null });
    if (pathname.endsWith('/relations'))
      return jsonResponse({ parent: null, subtasks: [], blocks: [], blocked_by: [] });
    if (pathname.endsWith('/forge')) return jsonResponse({ pull_requests: [] });
    return new Response(JSON.stringify({ message: 'not found' }), { status: 404 });
  });
  return () => {
    globalThis.fetch = original;
  };
}

const data: PublicTaskData = {
  mode: 'public',
  route: { tenant: 'acme', projectKey: 'ENG', taskId: 'ENG-42' },
  // 公開の描画（linkFavicons: false）なので、外部リンクに favicon の画像は無い
  descriptionHtml: '<p>手順は <a href="https://example.com/guide">案内</a> を見る。</p>',
  descriptionSource: '手順は [案内](https://example.com/guide) を見る。',
  resolved: {
    tenantDisplayId: 'acme',
    projectKey: 'ENG',
    tenantId: TENANT_UUID,
    projectId: PROJECT_UUID,
  },
  publicAccess: { attachments: false, reviews: false },
  task: {
    id: TASK_UUID,
    project_id: PROJECT_UUID,
    seq_id: 42,
    title: '公開タスク',
    description: '手順は [案内](https://example.com/guide) を見る。',
    status_id: 's1',
    members_only: false,
  } as PublicTaskData['task'],
};

const meta = {
  title: 'Components/Tasks/PublicTaskPage',
  component: PublicTaskPage,
  tags: ['autodocs'],
  args: { data },
  parameters: {
    layout: 'padded',
    docs: {
      description: {
        component:
          '未所属の閲覧者に出す公開タスクの読み取り専用の画面。説明の外部リンクに favicon を出さず、活動は通常の画面と同じ日本語の文と日時で出す。fetch モックで検証。',
      },
    },
  },
  beforeEach: mockFetch,
} satisfies Meta<typeof PublicTaskPage>;

export default meta;
type Story = StoryObj<typeof meta>;

export const WithActivities: Story = {
  name: '活動あり',
  play: async ({ canvasElement }) => {
    await waitFor(() =>
      expect(canvasElement.querySelectorAll('[data-public-activity]')).toHaveLength(4),
    );
    const rows = [...canvasElement.querySelectorAll('[data-public-activity]')].map(
      (row) => row.textContent ?? '',
    );
    await expect(rows[0]).toContain('ステータス: 未着手 → 完了');
    await expect(rows[1]).toContain('担当者を追加');
    await expect(rows[2]).toContain('ラベルを追加: bug');
    await expect(rows[3]).toContain('#12');
    await expect(rows.join('\n')).not.toMatch(/status_changed|T05:22:26/);
    await expect(canvasElement.querySelector('img.kfm-link-favicon')).toBeNull();
  },
};
