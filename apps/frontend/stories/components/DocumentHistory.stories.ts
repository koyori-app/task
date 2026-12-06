import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { provide } from 'vue';
import { QueryClient, VUE_QUERY_CLIENT } from '@tanstack/vue-query';

import DocumentHistory from '@/components/documents/DocumentHistory.vue';
import type { TenantUuid } from '@/lib/api-ids';
import { driveFileRevisionQueryOptions } from '@/lib/api-vue-query';

/** ドキュメントの変更履歴。版の一覧と、1 つ前の版との文字単位の差分 */
const TENANT = '11111111-1111-4111-8111-111111111111';
const REVISIONS = [
  {
    id: 'r2',
    created_at: '2026-12-02T00:00:00Z',
    updated_at: '2026-12-02T01:00:00Z',
    editors: [{ id: 'u1', username: 'hanako' }],
    size: 40,
  },
  {
    id: 'r1',
    created_at: '2026-12-01T00:00:00Z',
    updated_at: '2026-12-01T00:00:00Z',
    editors: [{ id: 'u2', username: 'taro' }],
    size: 30,
  },
];
const BODIES: Record<string, string> = {
  r2: '# 設計\n\n今日は雨です。\n\n- 決めたこと\n',
  r1: '# 設計\n\n今日は晴れです。\n\n- 消した項目\n- 決めたこと\n',
};

function mock() {
  const original = globalThis.fetch;
  globalThis.fetch = async (request, init) => {
    const url = new URL(
      typeof request === 'string' ? request : request instanceof URL ? request.href : request.url,
      'http://localhost',
    );
    if (!url.pathname.includes(`/tenants/${TENANT}/`)) return original(request, init);
    const json = (body: unknown) =>
      new Response(JSON.stringify(body), { headers: { 'Content-Type': 'application/json' } });
    if (url.pathname.endsWith('/revisions')) return json({ revisions: REVISIONS });
    const id = url.pathname.split('/').pop()!;
    const revision = REVISIONS.find((r) => r.id === id);
    return revision ? json({ ...revision, body: BODIES[id] }) : new Response('{}', { status: 404 });
  };
  return () => {
    globalThis.fetch = original;
  };
}

const meta = {
  title: 'Documents/DocumentHistory',
  parameters: { a11y: { test: 'error' } },
  beforeEach: mock,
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
} satisfies Meta;
export default meta;
type Story = StoryObj<typeof meta>;

function render(canRestore: boolean) {
  return () => ({
    components: { DocumentHistory },
    setup: () => ({
      revisions: REVISIONS.map((r) => ({
        id: r.id,
        at: r.updated_at,
        by: r.editors.map((e) => e.username).join('、'),
      })),
      revisionOptions: (id: string) =>
        driveFileRevisionQueryOptions(TENANT as TenantUuid, 'file-1', id),
      canRestore,
      current: '# 設計\n\n今日は雨です。\n\n- 決めたこと\n- 足したこと\n',
    }),
    template: `<div class="p-4"><DocumentHistory :revisions="revisions" :list-error="false" :revision-options="revisionOptions" :current="current" :can-restore="canRestore" /></div>`,
  });
}

export const Writer: Story = {
  render: render(true),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await waitFor(() => expect(canvasElement.querySelectorAll('[data-revision]')).toHaveLength(2));
    await userEvent.click(canvasElement.querySelector<HTMLElement>('[data-revision]')!);
    await waitFor(() =>
      expect(canvasElement.querySelector('.doc-diff-added')?.textContent).toBe('雨'),
    );
    expect(canvas.getByRole('button', { name: 'この版に戻す' })).toBeVisible();
  },
};

export const ReadOnly: Story = {
  render: render(false),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await waitFor(() => expect(canvasElement.querySelectorAll('[data-revision]')).toHaveLength(2));
    await userEvent.click(canvasElement.querySelector<HTMLElement>('[data-revision]')!);
    await waitFor(() =>
      expect(canvasElement.querySelector('.doc-diff-added')?.textContent).toBe('雨'),
    );
    expect(canvas.queryByRole('button', { name: 'この版に戻す' })).toBeNull();
  },
};
