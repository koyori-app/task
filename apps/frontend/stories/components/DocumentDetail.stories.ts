import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { expect, userEvent, waitFor } from 'storybook/test';
import { provide } from 'vue';
import { QueryClient, VUE_QUERY_CLIENT } from '@tanstack/vue-query';

import DocumentDetail from '@/components/documents/DocumentDetail.vue';
import type { ProjectUuid, TenantUuid } from '@/lib/api-ids';

/** ドキュメントの詳細画面。共同編集で入力した後の、保存の状態の出し分け */
const TENANT = '11111111-1111-4111-8111-111111111111';
const PROJECT = '22222222-2222-4222-8222-222222222222';
const FILE = {
  id: 'file-1',
  name: '設計メモ.md',
  size: 20,
  mime_type: 'text/markdown',
  url: '/v1/drive/files/file-1/content',
  folder_id: 'root-1',
  created_at: '2026-07-01T00:00:00Z',
  updated_at: '2026-07-02T00:00:00Z',
  etag: '"e0"',
};

/** つながったままの SSE */
class OpenEventSource extends EventTarget {
  readyState = 1;
  constructor() {
    super();
    setTimeout(() => this.dispatchEvent(new Event('open')));
  }
  close() {
    this.readyState = 2;
  }
}

/**
 * 共同編集のサーバーの代わり。flush だけは `flushError` の 413 を返す。
 * `updates` が `signed-out` なら更新を 401 にする（本文の message は、共通の「セッションが切れました」と
 * /signin への移動を動かさないよう、`unauthorized` にしない）。`other-account` なら 403 の
 * `collab-user-mismatch` にする
 */
function mock(flushError: string, updates?: 'signed-out' | 'other-account') {
  return () => {
    const originalFetch = globalThis.fetch;
    const originalEventSource = globalThis.EventSource;
    let collab: Record<string, unknown> | null = null;
    let seq = 0;
    globalThis.EventSource = OpenEventSource as unknown as typeof EventSource;
    globalThis.fetch = async (input, init) => {
      const request = new Request(input, init);
      const path = new URL(request.url).pathname;
      if (path.endsWith('/internal/render-description')) {
        return Response.json({ html: '<p>共同編集の本文</p>' });
      }
      if (path.endsWith('/auth/me')) return Response.json({ id: 'user-1', username: 'hanako' });
      if (path.endsWith('/assignable-users')) return Response.json([]);
      if (path.endsWith('/drive/folders')) return Response.json([{ id: 'root-1' }]);
      if (path.endsWith('/file-1/tasks')) return Response.json({ tasks: [] });
      if (path.endsWith('/file-1/revisions')) return Response.json({ revisions: [] });
      if (path.endsWith('/file-1/content')) {
        return new Response('共同編集の本文\n', { headers: { ETag: FILE.etag } });
      }
      if (path.endsWith('/collab/flush')) {
        return Response.json({ message: flushError }, { status: 413 });
      }
      if (path.endsWith('/collab/updates')) {
        if (updates === 'signed-out') {
          return Response.json({ message: 'story-signed-out' }, { status: 401 });
        }
        if (updates === 'other-account') {
          return Response.json({ message: 'collab-user-mismatch' }, { status: 403 });
        }
        return Response.json({ seq: ++seq });
      }
      if (path.endsWith('/collab/awareness')) return new Response(null, { status: 204 });
      if (path.endsWith('/collab')) {
        if (request.method === 'GET') return Response.json({ collab, file: FILE });
        const { state, schema } = (await request.json()) as { state: string; schema: number };
        collab = { epoch: 'epoch-1', schema, state, seq: 0, flushed_seq: 0 };
        return Response.json(collab);
      }
      if (path.endsWith('/drive/files/file-1')) return Response.json(FILE);
      return originalFetch(input, init);
    };
    return () => {
      globalThis.fetch = originalFetch;
      globalThis.EventSource = originalEventSource;
    };
  };
}

const meta = {
  title: 'Documents/DocumentDetail',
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
    components: { DocumentDetail },
    setup: () => ({ tenant: TENANT as TenantUuid, project: PROJECT as ProjectUuid }),
    template: `<div class="p-4"><DocumentDetail :tenant-id="tenant" tenant-slug="acme" :project-id="project" project-key="TASK" file-id="file-1" :initial-html="null" :initial-source="null" /></div>`,
  }),
} satisfies Meta;
export default meta;
type Story = StoryObj<typeof meta>;

/** 入力して flush を 413 にし、保存の状態の文言を確かめる */
function typeAndExpect(label: string): Story['play'] {
  return async ({ canvasElement }) => {
    const editor = await waitFor(() => {
      const element = canvasElement.querySelector<HTMLElement>('[contenteditable="true"]');
      expect(element).not.toBeNull();
      return element!;
    });
    await userEvent.click(editor);
    await userEvent.keyboard('a');
    await waitFor(() =>
      expect(canvasElement.querySelector('[data-save-state]')?.textContent).toBe(label),
    );
  };
}

export const BodyTooLarge: Story = {
  beforeEach: mock('document-too-large'),
  play: typeAndExpect(
    'このドキュメントは大きすぎて本文に保存できません（共同編集の内容は保たれています）',
  ),
};

export const QuotaExceeded: Story = {
  beforeEach: mock('content-too-large'),
  play: typeAndExpect('保存容量の上限を超えています'),
};

/** 入力した後にセッションが切れた。削除されたとは出さず、送信待ちを残して送り直す */
export const SignedOut: Story = {
  beforeEach: mock('content-too-large', 'signed-out'),
  play: async (context) => {
    await typeAndExpect('未保存の変更があります')!(context);
    await expect(context.canvasElement).toHaveTextContent(
      'セッションが切れています。サインインし直すと保存します',
    );
    await expect(context.canvasElement).not.toHaveTextContent('このドキュメントは削除されました');
  },
};

/** 入力した後に別のアカウントでサインインし直した。送信待ちを残し、元のアカウントを待つ */
export const OtherAccount: Story = {
  beforeEach: mock('content-too-large', 'other-account'),
  play: async (context) => {
    await typeAndExpect('未保存の変更があります')!(context);
    await expect(context.canvasElement).toHaveTextContent(
      '別のアカウントでサインインしています。この文書を開いたときのアカウントでサインインし直すと、未保存の変更を保存します',
    );
  },
};
