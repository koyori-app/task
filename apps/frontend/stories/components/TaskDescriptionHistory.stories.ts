import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { provide } from 'vue';
import { QueryClient, VUE_QUERY_CLIENT } from '@tanstack/vue-query';

import TaskDescriptionHistory from '@/components/tasks/TaskDescriptionHistory.vue';

/** タスクの説明の変更履歴。ドキュメントと同じ表示をダイアログで出し、消せる版には削除ボタンを出す */
const TENANT = '22222222-2222-4222-8222-222222222222';
const PROJECT = '33333333-3333-4333-8333-333333333333';
const REVISIONS = [
  {
    id: 'r3',
    created_at: '2026-12-03T00:00:00Z',
    editor: { id: 'u1', username: 'hanako' },
    can_delete: false,
  },
  {
    id: 'r2',
    created_at: '2026-12-02T00:00:00Z',
    editor: { id: 'u2', username: 'taro' },
    can_delete: true,
  },
  { id: 'r1', created_at: '2026-12-01T00:00:00Z', editor: null, can_delete: false },
];
const BODIES: Record<string, string> = {
  r3: '## 手順\n\n- ログインする\n- 設定を開く\n',
  r2: '## 手順\n\n- ログインする\n',
  r1: '',
};

function mock(revisions: typeof REVISIONS) {
  return () => {
    const original = globalThis.fetch;
    globalThis.fetch = async (request, init) => {
      const url = new URL(
        typeof request === 'string' ? request : request instanceof URL ? request.href : request.url,
        'http://localhost',
      );
      if (!url.pathname.includes(`/tenants/${TENANT}/`)) return original(request, init);
      const json = (body: unknown) =>
        new Response(JSON.stringify(body), { headers: { 'Content-Type': 'application/json' } });
      if (url.pathname.endsWith('/description-revisions')) return json({ revisions });
      const id = url.pathname.split('/').pop()!;
      const revision = revisions.find((r) => r.id === id);
      return revision
        ? json({ ...revision, body: BODIES[id] })
        : new Response('{}', { status: 404 });
    };
    return () => {
      globalThis.fetch = original;
    };
  };
}

const meta = {
  title: 'Tasks/TaskDescriptionHistory',
  parameters: { a11y: { test: 'error' } },
  decorators: [
    () => ({
      setup() {
        provide(
          VUE_QUERY_CLIENT,
          new QueryClient({ defaultOptions: { queries: { retry: false } } }),
        );
      },
      template: '<story />',
    }),
  ],
  render: () => ({
    components: { TaskDescriptionHistory },
    setup: () => ({ TENANT, PROJECT, current: BODIES.r3 }),
    template: `<TaskDescriptionHistory open :tenant-id="TENANT" :project-id="PROJECT" task-id="ENG-1" :current="current" />`,
  }),
} satisfies Meta;
export default meta;
type Story = StoryObj<typeof meta>;

/** 版が複数。消せる行（taro の版）にだけ削除ボタンが出る */
export const Revisions: Story = {
  beforeEach: mock(REVISIONS),
  play: async () => {
    const body = within(document.body);
    await waitFor(() => expect(document.querySelectorAll('[data-revision]')).toHaveLength(3));
    expect(body.getAllByRole('button', { name: 'この版を削除' })).toHaveLength(1);
  },
};

/** 版がまだ無い（説明を一度も書き換えていない） */
export const Empty: Story = {
  beforeEach: mock([]),
  play: async () => {
    const body = within(document.body);
    await waitFor(() => expect(body.getByRole('button', { name: '現在' })).toBeVisible());
    expect(document.querySelectorAll('[data-revision]')).toHaveLength(0);
  },
};

/** 削除ボタンを押して確認ダイアログを開いた状態 */
export const ConfirmDelete: Story = {
  beforeEach: mock(REVISIONS),
  play: async () => {
    const body = within(document.body);
    const button = await body.findByRole('button', { name: 'この版を削除' });
    await userEvent.click(button);
    await waitFor(() => expect(body.getByText('この版を履歴から削除しますか？')).toBeVisible());
    expect(body.getByRole('button', { name: '削除する' })).toBeVisible();
  },
};
