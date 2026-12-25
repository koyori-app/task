import { afterEach, beforeEach, describe, expect, it, vi, beforeAll } from 'vitest';
import { LazyCreateTaskDialog, preloadLazyComponents } from '@/components/lazy-components';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import type { Editor } from '@tiptap/core';
import { shallowRef, type ShallowRef } from 'vue';
import { Awareness } from 'y-protocols/awareness';
import * as Y from 'yjs';

import type { CollabSnapshot } from '@/composables/useDocumentCollab';
import { toInitialState } from '@/lib/documents/editor/codec';

/*
 * 共同編集のセッション（fetch と EventSource の手順）は useDocumentCollab.test.ts で確かめる。
 * ここでは状態を外から与え、画面の出し分けだけを見る。
 */
const collab = vi.hoisted(() => ({
  state: null as unknown as ShallowRef<CollabSnapshot | null>,
  options: null as unknown as {
    enabled: () => boolean;
    onFlushed?: (markdown: string | null) => void;
  },
  unsaved: false,
  awaiting: false,
  flushNow: vi.fn(),
  dismissReset: vi.fn(),
}));
vi.mock('@/composables/useDocumentCollab', () => ({
  useDocumentCollab: (options: typeof collab.options) => {
    collab.options = options;
    collab.state = shallowRef(null);
    return {
      state: collab.state,
      hasUnsaved: () => collab.unsaved,
      awaitingSave: () => collab.awaiting,
      flushNow: collab.flushNow,
      dismissReset: collab.dismissReset,
    };
  },
}));

import DocumentDetail from '../DocumentDetail.vue';
import { sessionRedirectHeld } from '@/lib/api-vue-query';
import type { ProjectUuid, TenantUuid } from '@/lib/api-ids';

// window にリスナー（Cmd+S・離脱確認）を張るので、テストごとに必ず外す
enableAutoUnmount(afterEach);

const ETAG = '"sha256:old"';
const meta = {
  id: 'file-1',
  name: '仕様.md',
  size: 8,
  mime_type: 'text/markdown',
  url: '/v1/drive/files/file-1/content',
  folder_id: 'root-1',
  created_at: '2026-10-01T00:00:00Z',
  updated_at: '2026-10-02T00:00:00Z',
  etag: ETAG,
};

let patches: unknown[];
let taskFetches: number;
let meFetches: number;
let contentFetches: number;
let queryClient: QueryClient;
let content: string;
/** メタデータの GET が返す値と状態。metaReply があれば、その時点の値を持ったまま待つ */
let serverMeta: typeof meta;
let metaStatus: number;
let metaReply: Promise<void> | undefined;
/** 改名の PATCH の状態。patchReply があれば、その時点の応答を持ったまま待つ */
let patchStatus: number;
let patchReply: Promise<void> | undefined;

beforeEach(() => {
  window.history.replaceState(null, '', '/acme/projects/ENG/docs/file-1');
  patches = [];
  taskFetches = 0;
  meFetches = 0;
  contentFetches = 0;
  queryClient = new QueryClient();
  content = '旧い本文';
  serverMeta = meta;
  metaStatus = 200;
  metaReply = undefined;
  patchStatus = 200;
  patchReply = undefined;
  collab.unsaved = false;
  collab.flushNow.mockReset();
  collab.dismissReset.mockReset();
  vi.stubGlobal('fetch', async (input: Request | string, init?: RequestInit) => {
    if (typeof input === 'string') {
      // POST /internal/render-description。KEY-N は描画と同じくリンクにする
      const { description } = JSON.parse(init?.body as string) as { description: string };
      const linked = description.replace(
        /ENG-\d+/g,
        (ref) => `<a class="kfm-task-ref" href="/acme/projects/ENG/tasks/${ref}">${ref}</a>`,
      );
      return Response.json({ html: `<p>${linked}</p>` });
    }
    const url = new URL(input.url);
    const path = url.pathname;
    if (path.endsWith('/auth/me')) {
      meFetches += 1;
      return Response.json({ id: 'user-1', username: 'hanako' });
    }
    if (path.endsWith('/drive/folders')) return Response.json([{ id: 'root-1' }]);
    if (path.endsWith('/drive/files/file-1/tasks')) {
      taskFetches += 1;
      return Response.json({
        tasks: [
          {
            task_id: 't1',
            seq_key: 'ENG-1',
            title: '手で結んだタスク',
            project: { id: 'p', name: 'ENG', key: 'ENG', is_personal: false },
            status: { id: 's', name: 'Todo', color: '#336699' },
            source: 'manual',
          },
          {
            task_id: 't2',
            seq_key: 'ENG-2',
            title: '本文から結んだタスク',
            project: { id: 'p', name: 'ENG', key: 'ENG', is_personal: false },
            status: { id: 's2', name: 'Done', color: '#00aa00' },
            source: 'body',
          },
        ],
      });
    }
    if (path.endsWith('/drive/files/file-1/revisions')) {
      return Response.json({
        revisions: [
          {
            id: 'rev-1',
            created_at: '2026-10-01T00:00:00Z',
            updated_at: '2026-10-01T00:00:00Z',
            editors: [{ id: 'u1', username: 'taro' }],
            size: 20,
          },
        ],
      });
    }
    if (path.endsWith('/drive/files/file-1/revisions/rev-1')) {
      return Response.json({
        id: 'rev-1',
        created_at: '2026-10-01T00:00:00Z',
        updated_at: '2026-10-01T00:00:00Z',
        editors: [],
        body: '# 昔の版\n',
      });
    }
    if (path === '/api/v1/drive/files/file-1/content') {
      contentFetches += 1;
      return new Response(content, { headers: { ETag: ETAG } });
    }
    if (path.endsWith('/drive/files/file-1') && input.method === 'PATCH') {
      const body = (await input.json()) as { name: string };
      patches.push(body);
      if (patchStatus === 200) serverMeta = { ...serverMeta, name: body.name };
      const response = Response.json(serverMeta, { status: patchStatus });
      await patchReply;
      return response;
    }
    if (path.endsWith('/drive/files/file-1')) {
      const response = Response.json(serverMeta, { status: metaStatus });
      await metaReply;
      return response;
    }
    return Response.json({ message: 'not found' }, { status: 404 });
  });
});

afterEach(() => {
  vi.unstubAllGlobals();
  document.body.innerHTML = '';
});

function mountDetail() {
  return mount(DocumentDetail, {
    props: {
      tenantId: 'tenant-1' as TenantUuid,
      tenantSlug: 'acme',
      projectId: 'project-1' as ProjectUuid,
      projectKey: 'ENG',
      fileId: 'file-1',
      initialHtml: null,
      initialSource: null,
    },
    global: {
      plugins: [[VueQueryPlugin, { queryClient }]],
      stubs: { CreateTaskDialog: true },
    },
    attachTo: document.body,
  });
}

const titleInput = (wrapper: ReturnType<typeof mountDetail>) =>
  wrapper.get<HTMLInputElement>('#document-title');

const collabEnabled = () => collab.options?.enabled() ?? false;

/** セッションの状態を差し替える。文書は保存済みの本文から作る */
function setCollab(patch: Partial<CollabSnapshot> = {}) {
  const current = collab.state.value;
  let doc = current?.doc;
  if (!doc) {
    doc = new Y.Doc();
    Y.applyUpdate(doc, toInitialState(content));
  }
  collab.state.value = {
    status: 'synced',
    saveState: 'saved',
    generation: 1,
    doc,
    awareness: current?.awareness ?? new Awareness(doc),
    participants: [{ clientId: doc.clientID, name: 'hanako', color: '#ef4444', self: true }],
    reset: false,
    ...current,
    ...patch,
  } as CollabSnapshot;
}

async function synced(patch: Partial<CollabSnapshot> = {}) {
  setCollab({ status: 'synced', ...patch });
  // エディタは非同期のコンポーネント（defineAsyncComponent）。読み込みの初回は 1 秒を越えうる
  // （負荷の下では vi.waitFor の既定の 1 秒に収まらなかった）ので、時間で待たず、同じ module の
  // 読み込みが済むのを待ってから描画を流す。エディタは mount で作られ、本文の要素を出す
  await import('../DocumentEditor.vue');
  await flushPromises();
  expect(document.querySelector('[data-document-editor]')).not.toBeNull();
}

const editorOf = (wrapper: ReturnType<typeof mountDetail>) =>
  (wrapper.get('[data-document-editor]').element as unknown as { editor: Editor }).editor;

// 開くまで読まない部品を先に読み、開いたその描画で出す（遅延読み込みそのものは別の試験で見る）
beforeAll(() => preloadLazyComponents(LazyCreateTaskDialog));

describe('DocumentDetail 読み込みの失敗', () => {
  function failMeta(status: number) {
    const original = globalThis.fetch;
    vi.stubGlobal('fetch', async (input: Request | string, init?: RequestInit) => {
      if (
        typeof input !== 'string' &&
        new URL(input.url).pathname.endsWith('/drive/files/file-1') &&
        input.method === 'GET'
      ) {
        return Response.json({ message: 'x' }, { status });
      }
      return original(input, init);
    });
    return original;
  }

  it('404 は「見つかりません」で、再試行は出さない', async () => {
    failMeta(404);
    const wrapper = mountDetail();
    await flushPromises();

    expect(wrapper.text()).toContain('ドキュメントが見つかりません');
    expect(wrapper.find('[data-testid="load-error"]').exists()).toBe(false);
  });

  it('5xx は失敗として出し、再試行で取り直す', async () => {
    const original = failMeta(500);
    const wrapper = mountDetail();
    await flushPromises();

    expect(wrapper.text()).not.toContain('ドキュメントが見つかりません');
    expect(wrapper.get('[data-testid="load-error"]').text()).toContain('読み込みに失敗しました');

    vi.stubGlobal('fetch', original);
    await wrapper.get('[data-testid="load-error"] button').trigger('click');
    await flushPromises();

    expect(wrapper.find('[data-testid="load-error"]').exists()).toBe(false);
    expect(wrapper.get('h1').text()).toBe('仕様');
  });
});

describe('DocumentDetail 閲覧', () => {
  it('タイトルと関連タスクを出し、手動で結んだものに印を付ける', async () => {
    const wrapper = mountDetail();
    await flushPromises();

    expect(wrapper.get('h1').text()).toBe('仕様');
    const items = wrapper.findAll('aside li');
    expect(items).toHaveLength(2);
    expect(items[0]!.text()).toContain('ENG-1');
    expect(items[0]!.text()).toContain('Todo');
    expect(items[0]!.find('[data-testid="manual-link"]').exists()).toBe(true);
    expect(items[1]!.find('[data-testid="manual-link"]').exists()).toBe(false);
    expect(items[0]!.get('a').attributes('href')).toBe('/acme/projects/ENG/tasks/ENG-1');
  });

  it('本文はサーバで描画した HTML を kfm-content の器に入れる', async () => {
    const wrapper = mountDetail();
    await flushPromises();

    expect(wrapper.get('.kfm-content').html()).toContain('<p>旧い本文</p>');
  });

  it('ルート直下でも .md 以外のファイルは見つからない扱い', async () => {
    const original = globalThis.fetch;
    vi.stubGlobal('fetch', async (input: Request | string, init?: RequestInit) => {
      if (
        typeof input !== 'string' &&
        new URL(input.url).pathname.endsWith('/drive/files/file-1')
      ) {
        return Response.json({ ...meta, name: 'notes.txt', mime_type: 'text/plain' });
      }
      return original(input, init);
    });
    const wrapper = mountDetail();
    await flushPromises();

    expect(wrapper.text()).toContain('ドキュメントが見つかりません');
    expect(wrapper.find('button').exists()).toBe(false);
  });

  it('ドキュメント置き場の直下に無いファイルは見つからない扱い', async () => {
    const original = globalThis.fetch;
    vi.stubGlobal('fetch', async (input: Request | string, init?: RequestInit) => {
      if (typeof input !== 'string' && new URL(input.url).pathname.endsWith('/drive/folders')) {
        return Response.json([{ id: 'other-root' }]);
      }
      return original(input, init);
    });
    const wrapper = mountDetail();
    await flushPromises();

    expect(wrapper.text()).toContain('ドキュメントが見つかりません');
  });

  it('ルートフォルダが無いプロジェクトでは Drive 直下の .md も見つからない扱い', async () => {
    const original = globalThis.fetch;
    vi.stubGlobal('fetch', async (input: Request | string, init?: RequestInit) => {
      if (typeof input !== 'string') {
        const path = new URL(input.url).pathname;
        if (path.endsWith('/drive/folders')) return Response.json([]);
        if (path.endsWith('/drive/files/file-1'))
          return Response.json({ ...meta, folder_id: null });
      }
      return original(input, init);
    });
    const wrapper = mountDetail();
    await flushPromises();

    expect(wrapper.text()).toContain('ドキュメントが見つかりません');
    expect(collabEnabled()).toBe(false);
  });
});

describe('DocumentDetail 共同編集', () => {
  it('synced までは保存済みの本文を描画し、その後エディタに替える', async () => {
    const wrapper = mountDetail();
    await flushPromises();
    expect(collabEnabled()).toBe(true);
    expect(wrapper.get('[data-document-body] .kfm-content').html()).toContain('<p>旧い本文</p>');
    expect(wrapper.find('[data-document-editor]').exists()).toBe(false);

    setCollab({ status: 'connecting' });
    await flushPromises();
    expect(wrapper.find('[data-document-editor]').exists()).toBe(false);

    await synced();
    expect(wrapper.get('[data-document-editor]').text()).toContain('旧い本文');
    expect(wrapper.find('h1').exists()).toBe(false);
    expect((wrapper.get('#document-title').element as HTMLInputElement).value).toBe('仕様');
  });

  it('readonly では閲覧のままで、タイトルは見出しのまま', async () => {
    const wrapper = mountDetail();
    await flushPromises();
    setCollab({ status: 'readonly' });
    await flushPromises();
    expect(wrapper.find('[data-document-editor]').exists()).toBe(false);
    expect(wrapper.get('h1').text()).toBe('仕様');
    expect(wrapper.find('#document-title').exists()).toBe(false);
    expect(wrapper.find('[data-save-state]').exists()).toBe(false);
  });

  it('エディタの選択を「タスクを作成」の題にする', async () => {
    const wrapper = mountDetail();
    await flushPromises();
    await synced();
    const editor = editorOf(wrapper);
    editor.commands.setTextSelection({ from: 1, to: 3 });

    const create = wrapper.findAll('button').find((button) => button.text() === 'タスクを作成')!;
    await create.trigger('click');
    await flushPromises();
    const dialog = wrapper.getComponent({ name: 'CreateTaskDialog' });
    expect(dialog.props('open')).toBe(true);
    expect(dialog.props('initialTitle')).toBe('旧い');
  });

  it('保存の状態を出す', async () => {
    const wrapper = mountDetail();
    await flushPromises();
    await synced({ saveState: 'saving' });
    expect(wrapper.get('[data-save-state]').text()).toBe('保存中…');
    setCollab({ saveState: 'saved' });
    await flushPromises();
    expect(wrapper.get('[data-save-state]').text()).toBe('保存済み');
    setCollab({ saveState: 'quota' });
    await flushPromises();
    expect(wrapper.get('[data-save-state]').text()).toBe('保存容量の上限を超えています');
    setCollab({ saveState: 'body-too-large' });
    await flushPromises();
    expect(wrapper.get('[data-save-state]').text()).toBe(
      'このドキュメントは大きすぎて本文に保存できません（共同編集の内容は保たれています）',
    );
  });

  it.each([
    ['offline', '接続が切れています。つながり次第保存します'],
    ['signed-out', 'セッションが切れています。サインインし直すと保存します'],
    ['forbidden', 'このドキュメントを編集できなくなりました'],
    ['outdated', '画面が古くなりました。再読み込みしてください'],
  ] as const)('%s ではエディタを残して編集を止め、知らせる', async (status, message) => {
    const wrapper = mountDetail();
    await flushPromises();
    await synced();
    setCollab({ status });
    await flushPromises();
    expect(wrapper.text()).toContain(message);
    // セッション切れを「削除された」と出さない
    if (status === 'signed-out') {
      expect(wrapper.text()).not.toContain('このドキュメントは削除されました');
    }
    expect(editorOf(wrapper).isEditable).toBe(false);
  });

  it('other-account ではエディタを残して編集を止め、知らせて /me を取り直す', async () => {
    const wrapper = mountDetail();
    await flushPromises();
    await synced();
    const before = meFetches;
    setCollab({ status: 'other-account' });
    await flushPromises();
    expect(wrapper.text()).toContain(
      '別のアカウントでサインインしています。この文書を開いたときのアカウントでサインインし直すと、未保存の変更を保存します',
    );
    expect(editorOf(wrapper).isEditable).toBe(false);
    // 401 を挟まずに利用者が替わると /me が古いままなので、取り直す
    expect(meFetches).toBe(before + 1);
    // 元のアカウントに戻った後も、取り直した /me（別のアカウント）を元に戻す
    setCollab({ status: 'synced' });
    await flushPromises();
    expect(meFetches).toBe(before + 2);
  });

  it('世代が替わったら、エディタを新しい文書で作り直す', async () => {
    const wrapper = mountDetail();
    await flushPromises();
    await synced();
    const before = editorOf(wrapper);
    const doc = new Y.Doc();
    Y.applyUpdate(doc, toInitialState('作り直した本文\n'));
    setCollab({ generation: 2, doc, awareness: new Awareness(doc) });
    await flushPromises();
    expect(editorOf(wrapper)).not.toBe(before);
    expect(editorOf(wrapper).getText()).toContain('作り直した本文');
  });

  it('保存できる未保存がある間だけ、セッション切れの /signin への移動を止める', async () => {
    const wrapper = mountDetail();
    await flushPromises();
    await synced();
    expect(sessionRedirectHeld()).toBe(false);
    collab.awaiting = true;
    expect(sessionRedirectHeld()).toBe(true);
    // 止まった後（保存できる見込みが無い）は、未保存が残っていても止めない
    collab.unsaved = true;
    collab.awaiting = false;
    expect(sessionRedirectHeld()).toBe(false);

    collab.awaiting = true;
    wrapper.unmount();
    expect(sessionRedirectHeld()).toBe(false);
    collab.unsaved = false;
    collab.awaiting = false;
  });

  it('一度つながった後の connecting では、エディタを残して編集を止め、切れたとは出さない', async () => {
    const wrapper = mountDetail();
    await flushPromises();
    await synced();
    setCollab({ status: 'connecting' });
    await flushPromises();
    expect(editorOf(wrapper).isEditable).toBe(false);
    expect(wrapper.find('[role="alert"]').exists()).toBe(false);
    expect(wrapper.text()).not.toContain('接続が切れています');
  });

  it('大きすぎる本文は閲覧の描画のまま知らせる', async () => {
    const wrapper = mountDetail();
    await flushPromises();
    setCollab({ status: 'too-large' });
    await flushPromises();
    expect(wrapper.text()).toContain('このドキュメントは大きすぎて共同編集できません');
    expect(wrapper.find('[data-document-editor]').exists()).toBe(false);
    expect(wrapper.get('[data-document-body] .kfm-content').html()).toContain('旧い本文');
  });

  it('reset を知らせ、閉じると dismissReset を呼ぶ', async () => {
    const wrapper = mountDetail();
    await flushPromises();
    await synced({ reset: true });
    expect(wrapper.text()).toContain('最新の本文を読み込みました');
    const close = wrapper.findAll('button').find((button) => button.text() === '閉じる')!;
    await close.trigger('click');
    expect(collab.dismissReset).toHaveBeenCalledOnce();
  });

  it('⌘S / Ctrl+S で flushNow を呼ぶ。修飾キーなしの s では呼ばない', async () => {
    const wrapper = mountDetail();
    await flushPromises();
    await synced();
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 's', cancelable: true }));
    expect(collab.flushNow).not.toHaveBeenCalled();
    const event = new KeyboardEvent('keydown', { key: 's', ctrlKey: true, cancelable: true });
    window.dispatchEvent(event);
    expect(collab.flushNow).toHaveBeenCalledOnce();
    expect(event.defaultPrevented).toBe(true);
    wrapper.unmount();
  });

  it('flush が本文を書いたら、本文を置き換え、関連タスクを取り直す', async () => {
    mountDetail();
    await flushPromises();
    await synced();
    const before = taskFetches;
    collab.options.onFlushed?.('新しい本文\n');
    await flushPromises();
    const cached = queryClient
      .getQueryCache()
      .findAll()
      .map((query) => query.state.data)
      .find((data) => (data as { body?: string } | undefined)?.body !== undefined);
    // 応答の ETag は、同じ seq で先に書かれた別の本文のものかもしれない
    expect(cached).toEqual({ body: '新しい本文\n', etag: null });
    expect(taskFetches).toBe(before + 1);
  });

  it.each([null, '新しい本文\n'])(
    '保存（%s）を知らされたら、編集中でもメタデータを取り直して更新日時に出す',
    async (markdown) => {
      const wrapper = mountDetail();
      await flushPromises();
      await synced();
      serverMeta = { ...meta, name: '新しい題.md', updated_at: '2026-10-05T00:00:00Z' };
      collab.options.onFlushed?.(markdown);
      await flushPromises();
      expect(wrapper.get('time').attributes('datetime')).toBe(serverMeta.updated_at);
      expect(titleInput(wrapper).element.value).toBe('新しい題');
    },
  );

  it('編集中のメタデータの取り直しに失敗しても、エディタを残す。閲覧へ替わるときに取り直す', async () => {
    const wrapper = mountDetail();
    await flushPromises();
    await synced();
    metaStatus = 500;
    collab.options.onFlushed?.(null);
    await flushPromises();
    expect(wrapper.find('[data-document-editor]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="load-error"]').exists()).toBe(false);

    metaStatus = 200;
    serverMeta = { ...meta, updated_at: '2026-10-05T00:00:00Z' };
    setCollab({ status: 'too-large' });
    await flushPromises();
    expect(wrapper.get('time').attributes('datetime')).toBe(serverMeta.updated_at);
  });

  // セッション切れの間にタブへ戻ると、本文とルートフォルダの取り直しが 401 になる
  it('編集中の本文とルートフォルダの取り直しに失敗しても、エディタを残す', async () => {
    queryClient.setDefaultOptions({ queries: { retry: false } });
    const wrapper = mountDetail();
    await flushPromises();
    await synced();
    const original = globalThis.fetch;
    vi.stubGlobal('fetch', async (input: Request | string, init?: RequestInit) => {
      const path = typeof input === 'string' ? '' : new URL(input.url).pathname;
      if (path.endsWith('/content') || path.endsWith('/drive/folders')) {
        return Response.json({ message: 'x' }, { status: 401 });
      }
      return original(input, init);
    });
    await queryClient.refetchQueries();
    await flushPromises();
    expect(wrapper.find('[data-document-editor]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="load-error"]').exists()).toBe(false);
    expect(wrapper.text()).not.toContain('ドキュメントが見つかりません');
  });

  it('編集中のメタデータの取り直しに失敗したら知らせ、その場の再試行で更新日時を直す', async () => {
    const wrapper = mountDetail();
    await flushPromises();
    await synced();
    const retry = () => wrapper.findAll('button').find((button) => button.text() === '再試行');
    expect(retry()).toBeUndefined();
    metaStatus = 503;
    collab.options.onFlushed?.(null);
    await flushPromises();
    expect(wrapper.get('[role="alert"]').text()).toContain('最新にできませんでした');

    metaStatus = 200;
    serverMeta = { ...meta, updated_at: '2026-10-05T00:00:00Z' };
    await retry()!.trigger('click');
    await flushPromises();
    expect(wrapper.get('time').attributes('datetime')).toBe(serverMeta.updated_at);
    expect(retry()).toBeUndefined();
    expect(wrapper.find('[data-document-editor]').exists()).toBe(true);
  });

  it('入力中のタイトルは、取り直しで別のタイトルが届いても残り、Enter で送られる', async () => {
    const wrapper = mountDetail();
    await flushPromises();
    await synced();
    await titleInput(wrapper).setValue('A の題');
    serverMeta = { ...meta, name: 'B の題.md', updated_at: '2026-10-05T00:00:00Z' };
    collab.options.onFlushed?.(null);
    await flushPromises();
    expect(wrapper.get('time').attributes('datetime')).toBe(serverMeta.updated_at);
    expect(titleInput(wrapper).element.value).toBe('A の題');

    await titleInput(wrapper).trigger('keydown', { key: 'Enter' });
    await flushPromises();
    expect(patches).toEqual([{ name: 'A の題.md' }]);

    // 確定した後は、また他の人の改名に追従する
    serverMeta = { ...serverMeta, name: 'C の題.md' };
    collab.options.onFlushed?.(null);
    await flushPromises();
    expect(titleInput(wrapper).element.value).toBe('C の題');
  });

  it('改名の後の取り直しが別の人の改名を返しても、次の入力を残す', async () => {
    const wrapper = mountDetail();
    await flushPromises();
    await synced();
    let release!: () => void;
    metaReply = new Promise((resolve) => (release = resolve));
    await titleInput(wrapper).setValue('A の題');
    await titleInput(wrapper).trigger('keydown', { key: 'Enter' });
    await flushPromises();
    metaReply = undefined;
    await titleInput(wrapper).setValue('A の題の続き');
    serverMeta = { ...serverMeta, name: 'B の題.md' };
    collab.options.onFlushed?.(null);
    release();
    await flushPromises();
    expect(titleInput(wrapper).element.value).toBe('A の題の続き');
  });

  it.each([' 仕様 ', ' 新しい題 '])(
    '前後に空白を付けて確定（%s）した後も、他の人の改名に追従する',
    async (input) => {
      const wrapper = mountDetail();
      await flushPromises();
      await synced();
      await titleInput(wrapper).setValue(input);
      await titleInput(wrapper).trigger('blur');
      await flushPromises();
      expect(titleInput(wrapper).element.value).toBe(input.trim());
      serverMeta = { ...serverMeta, name: 'B の題.md' };
      collab.options.onFlushed?.(null);
      await flushPromises();
      expect(titleInput(wrapper).element.value).toBe('B の題');
    },
  );

  it('保存の後の取り直しが改名をまたいで遅れても、タイトルを戻さない', async () => {
    const wrapper = mountDetail();
    await flushPromises();
    await synced();
    let release!: () => void;
    metaReply = new Promise((resolve) => (release = resolve));
    collab.options.onFlushed?.(null);
    await flushPromises();
    metaReply = undefined;
    await titleInput(wrapper).setValue('新しい題');
    await titleInput(wrapper).trigger('keydown', { key: 'Enter' });
    await flushPromises();
    release();
    await flushPromises();
    expect(titleInput(wrapper).element.value).toBe('新しい題');
  });

  it('他の人の新しい本文が書かれていたら、本文のキャッシュは置き換えずに古いものとして扱う', async () => {
    mountDetail();
    await flushPromises();
    await synced();
    collab.options.onFlushed?.(null);
    await flushPromises();
    const query = queryClient
      .getQueryCache()
      .findAll()
      .find(({ state }) => (state.data as { body?: string } | undefined)?.body !== undefined)!;
    expect((query.state.data as { body: string }).body).toBe('旧い本文');
    expect(query.state.isInvalidated).toBe(true);
  });

  it.each([
    ['他の人が新しい本文を書いていた', null],
    ['自分の flush が通った', '自分の本文'],
  ] as const)('%s後に大きすぎて閲覧へ替わったら、本文を取り直して描く', async (_name, markdown) => {
    const wrapper = mountDetail();
    await flushPromises();
    await synced();
    collab.options.onFlushed?.(markdown);
    await flushPromises();
    // エディタが出ている間は取り直さない
    expect(contentFetches).toBe(1);
    content = '他の人の本文';
    setCollab({ status: 'too-large' });
    await flushPromises();
    expect(contentFetches).toBe(2);
    expect(wrapper.get('[data-document-body] .kfm-content').text()).toBe('他の人の本文');
  });

  it.each([null, '自分の本文'])(
    '閲覧へ替わった後に flush の応答（%s）が届いたら、本文を取り直す',
    async (markdown) => {
      const wrapper = mountDetail();
      await flushPromises();
      await synced();
      setCollab({ status: 'too-large' });
      await flushPromises();
      content = '他の人の本文';
      collab.options.onFlushed?.(markdown);
      await flushPromises();
      expect(wrapper.get('[data-document-body] .kfm-content').text()).toBe('他の人の本文');
    },
  );

  it.each(['readonly', 'synced'] as const)('%s のままなら、本文を取り直さない', async (status) => {
    mountDetail();
    await flushPromises();
    if (status === 'synced') await synced();
    else setCollab({ status });
    await flushPromises();
    expect(contentFetches).toBe(1);
  });

  it('未保存の変更がある間は、離脱とリンクの移動を確認する', async () => {
    const wrapper = mountDetail();
    await flushPromises();
    await synced();
    collab.unsaved = true;
    const unload = new Event('beforeunload', { cancelable: true });
    window.dispatchEvent(unload);
    expect(unload.defaultPrevented).toBe(true);

    const confirm = vi.fn(() => false);
    vi.stubGlobal('confirm', confirm);
    const link = wrapper.get('aside a').element as HTMLAnchorElement;
    const click = new MouseEvent('click', { bubbles: true, cancelable: true });
    link.dispatchEvent(click);
    expect(confirm).toHaveBeenCalled();
    expect(click.defaultPrevented).toBe(true);

    // 本文の外部リンクと編集中の本文のリンクは新しいタブで開くので、聞かない
    confirm.mockClear();
    const body = document.createElement('div');
    body.innerHTML =
      '<div class="kfm-content"><a href="https://example.com/">外</a></div>' +
      '<div contenteditable="true"><a href="/acme">中</a></div>';
    document.body.append(body);
    // happy-dom にリンクの移動をさせない（location が変わる）
    body.addEventListener('click', (event) => event.preventDefault());
    for (const anchor of body.querySelectorAll('a')) {
      anchor.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
    }
    expect(confirm).not.toHaveBeenCalled();
    // 外部リンクでも本文の外なら聞く
    body.innerHTML = '<a href="https://example.com/">外</a>';
    body
      .querySelector('a')!
      .dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
    expect(confirm).toHaveBeenCalledOnce();
    // 新しいタブで開くリンク（セッション切れの帯のサインイン）は、このタブを離れないので聞かない
    confirm.mockClear();
    body.innerHTML = '<a href="/signin" target="_blank" rel="noopener">サインイン画面を開く</a>';
    body
      .querySelector('a')!
      .dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
    expect(confirm).not.toHaveBeenCalled();
    body.remove();

    collab.unsaved = false;
    const clean = new Event('beforeunload', { cancelable: true });
    window.dispatchEvent(clean);
    expect(clean.defaultPrevented).toBe(false);
  });
});

describe('DocumentDetail タイトル', () => {
  it('フォーカスが外れたときと Enter で改名を送り、変えていなければ送らない', async () => {
    const wrapper = mountDetail();
    await flushPromises();
    await synced();
    const input = wrapper.get('#document-title');

    await input.trigger('blur');
    await flushPromises();
    expect(patches).toEqual([]);

    await input.setValue('新しい仕様');
    await input.trigger('blur');
    await flushPromises();
    expect(patches).toEqual([{ name: '新しい仕様.md' }]);

    await input.setValue('もっと新しい仕様');
    await input.trigger('keydown', { key: 'Enter' });
    await flushPromises();
    expect(patches).toEqual([{ name: '新しい仕様.md' }, { name: 'もっと新しい仕様.md' }]);
  });

  it('空のタイトルは送らずに知らせる', async () => {
    const wrapper = mountDetail();
    await flushPromises();
    await synced();
    const input = wrapper.get('#document-title');
    await input.setValue('  ');
    await input.trigger('blur');
    await flushPromises();
    expect(patches).toEqual([]);
    expect(wrapper.get('[role="alert"]').text()).toBe('タイトルを入力してください');
  });

  async function openTitle() {
    const wrapper = mountDetail();
    await flushPromises();
    await synced();
    const input = titleInput(wrapper);
    return {
      wrapper,
      input,
      enter: async () => {
        await input.trigger('keydown', { key: 'Enter' });
        await flushPromises();
      },
      blur: async () => {
        await input.trigger('blur');
        await flushPromises();
      },
    };
  }

  /** 他の人が改名した後に、メタデータを取り直す */
  async function renamedByOther(title: string) {
    serverMeta = { ...serverMeta, name: `${title}.md` };
    collab.options.onFlushed?.(null);
    await flushPromises();
  }

  /** 改名の応答を止める。返す関数で流す */
  function holdPatch() {
    let release!: () => void;
    patchReply = new Promise((resolve) => (release = resolve));
    return async () => {
      patchReply = undefined;
      release();
      await flushPromises();
    };
  }

  it('入力と同じタイトルが届いた後に別のタイトルが届いても、入力を残す', async () => {
    const { input, enter } = await openTitle();
    await input.setValue('仕様案');
    await renamedByOther('仕様案');
    await renamedByOther('仕様案 v2');
    expect(input.element.value).toBe('仕様案');
    await enter();
    expect(patches).toEqual([{ name: '仕様案.md' }]);
  });

  it('改名の応答を待つ間に元のタイトルへ打ち直したら、残して次の確定で送る', async () => {
    const { input, enter, blur } = await openTitle();
    const release = holdPatch();
    await input.setValue('仕様案');
    await enter();
    await input.setValue('仕様');
    await release();
    expect(input.element.value).toBe('仕様');
    await blur();
    expect(patches).toEqual([{ name: '仕様案.md' }, { name: '仕様.md' }]);
  });

  it.each([false, true])(
    '元のタイトルへの打ち直しを応答の前に確定しても送る（画面を離れる: %s）',
    async (leave) => {
      const { wrapper, input, enter, blur } = await openTitle();
      const release = holdPatch();
      await input.setValue('仕様案');
      await enter();
      await input.setValue('仕様');
      await blur();
      if (leave) wrapper.unmount();
      await release();
      expect(patches).toEqual([{ name: '仕様案.md' }, { name: '仕様.md' }]);
    },
  );

  it('改名の応答を待つ間に打った末尾の空白を残す', async () => {
    const { input, enter } = await openTitle();
    const release = holdPatch();
    await input.setValue('仕様案');
    await enter();
    await input.setValue('仕様案 ');
    await release();
    expect(input.element.value).toBe('仕様案 ');
  });

  it('改名は 1 つずつ送り、後の改名が残る', async () => {
    const { wrapper, input, enter } = await openTitle();
    const release = holdPatch();
    await input.setValue('A');
    await enter();
    await input.setValue('B');
    await enter();
    expect(patches).toEqual([{ name: 'A.md' }]);
    await release();
    expect(patches).toEqual([{ name: 'A.md' }, { name: 'B.md' }]);
    expect(input.element.value).toBe('B');
    setCollab({ status: 'too-large' });
    await flushPromises();
    expect(wrapper.get('h1').text()).toBe('B');
  });

  it.each([200, 500])(
    '応答を待つ間に確定した後で打ち足しても、確定した入力を送り、打ち足した分を残す（1 つ目の応答: %s）',
    async (status) => {
      const { input, enter, blur } = await openTitle();
      const release = holdPatch();
      patchStatus = status;
      await input.setValue('A');
      await enter();
      await input.setValue('B');
      await blur();
      await input.setValue('C');
      await release();
      expect(patches).toEqual([{ name: 'A.md' }, { name: 'B.md' }]);
      expect(input.element.value).toBe('C');
      patchStatus = 200;
      await enter();
      expect(patches.at(-1)).toEqual({ name: 'C.md' });
      expect(patches).toHaveLength(3);
    },
  );

  it('元のタイトルへの打ち直しを確定した後で打ち足しても、打ち直しを送る', async () => {
    const { input, enter } = await openTitle();
    const release = holdPatch();
    await input.setValue('仕様案');
    await enter();
    await input.setValue('仕様');
    await enter();
    await input.setValue('仕様案');
    await release();
    expect(patches).toEqual([{ name: '仕様案.md' }, { name: '仕様.md' }]);
    expect(input.element.value).toBe('仕様案');
    await enter();
    expect(patches.at(-1)).toEqual({ name: '仕様案.md' });
  });

  it('Enter の直後に欄から移っても、同じ改名を 2 度送らない', async () => {
    const { input, enter, blur } = await openTitle();
    const release = holdPatch();
    await input.setValue('A');
    await enter();
    await blur();
    await release();
    expect(patches).toEqual([{ name: 'A.md' }]);
  });

  it('打って消しただけの入力は送らず、その間の他の人の改名を巻き戻さない', async () => {
    const { input, blur } = await openTitle();
    await input.setValue('仕様x');
    await input.setValue('仕様');
    await renamedByOther('B の題');
    await blur();
    expect(patches).toEqual([]);
    expect(input.element.value).toBe('B の題');
  });

  it('末尾に空白のあるタイトルでも、打って消しただけなら送らず、空白を消したら送る', async () => {
    serverMeta = { ...serverMeta, name: '仕様 .md' };
    const { input, blur } = await openTitle();
    await input.setValue('仕様 x');
    await input.setValue('仕様 ');
    await renamedByOther('確定版 ');
    await blur();
    expect(patches).toEqual([]);
    expect(input.element.value).toBe('確定版 ');

    await input.setValue('確定版');
    await blur();
    expect(patches).toEqual([{ name: '確定版.md' }]);
  });

  it('改名に失敗したら知らせて入力を残し、次の確定で送り直す', async () => {
    const { wrapper, input, enter } = await openTitle();
    patchStatus = 500;
    await input.setValue('A');
    await enter();
    expect(wrapper.get('[role="alert"]').text()).toBe('タイトルを変更できませんでした');
    expect(input.element.value).toBe('A');
    patchStatus = 200;
    await enter();
    expect(patches).toEqual([{ name: 'A.md' }, { name: 'A.md' }]);
    expect(wrapper.find('[role="alert"]').exists()).toBe(false);
  });

  it.each([200, 500])(
    '同じ文書を開き直しても、前の画面で確定した改名の後に送る（1 つ目の応答: %s）',
    async (status) => {
      const before = await openTitle();
      const release = holdPatch();
      patchStatus = status;
      await before.input.setValue('A');
      await before.enter();
      await before.input.setValue('B');
      await before.enter();
      before.wrapper.unmount();

      const { wrapper, input, enter } = await openTitle();
      await input.setValue('C');
      await enter();
      expect(patches).toEqual([{ name: 'A.md' }]);
      patchStatus = 200;
      await release();
      expect(patches).toEqual([{ name: 'A.md' }, { name: 'B.md' }, { name: 'C.md' }]);
      expect(serverMeta.name).toBe('C.md');
      expect(input.element.value).toBe('C');
      expect(wrapper.find('[role="alert"]').exists()).toBe(false);
      setCollab({ status: 'too-large' });
      await flushPromises();
      expect(wrapper.get('h1').text()).toBe('C');
    },
  );

  it('前の画面の改名が済んでいれば、開き直した画面の確定はすぐに送る', async () => {
    const before = await openTitle();
    await before.input.setValue('A');
    await before.enter();
    before.wrapper.unmount();

    const { input, enter } = await openTitle();
    holdPatch();
    await input.setValue('C');
    await enter();
    expect(patches).toEqual([{ name: 'A.md' }, { name: 'C.md' }]);
  });

  it('開き直した画面で入力していなければ、前の画面の改名が済むと欄が追従する', async () => {
    const before = await openTitle();
    const release = holdPatch();
    await before.input.setValue('A');
    await before.enter();
    before.wrapper.unmount();

    // 開き直したときの取り直しは返さず、改名の応答だけで欄が変わることを見る
    metaReply = new Promise(() => {});
    const { input } = await openTitle();
    expect(input.element.value).toBe('仕様');
    await release();
    expect(input.element.value).toBe('A');
  });
});

describe('DocumentDetail タスクの札', () => {
  it('閲覧の本文の参照に、関連タスクの札とホバーのカードを付ける', async () => {
    content = 'ENG-1 と ENG-9 を参照';
    const wrapper = mountDetail();
    await flushPromises();
    setCollab({ status: 'readonly' });
    await flushPromises();
    const chips = wrapper.findAll('[data-document-body] .doc-task-chip');
    expect(chips.map((chip) => chip.text())).toEqual(['手で結んだタスク']);
    expect(wrapper.findComponent({ name: 'TaskRefHoverCard' }).exists()).toBe(true);
  });

  it('エディタの参照にも札を付ける', async () => {
    content = 'ENG-2 を参照';
    const wrapper = mountDetail();
    await flushPromises();
    await synced();
    await flushPromises();
    expect(wrapper.get('[data-document-editor] .doc-task-chip').text()).toBe(
      '本文から結んだタスク',
    );
  });
});

describe('DocumentDetail 変更履歴', () => {
  it('「履歴」で履歴を出し、版に戻すとエディタの本文が変わる', async () => {
    const wrapper = mountDetail();
    await flushPromises();
    await synced();
    const history = wrapper.findAll('button').find((button) => button.text() === '履歴')!;
    await history.trigger('click');
    // 履歴の表示は遅延読み込み（defineAsyncComponent）。読み込みの初回は 1 秒を越えうるので、
    // 時間で待たず、同じ module の読み込みが済むのを待ってから描画を流す
    await import('@/components/documents/DocumentHistory.vue');
    await flushPromises();
    expect(wrapper.find('[data-revision]').exists()).toBe(true);
    // 行に版の時刻（updated_at）と編集者が出る
    const row = wrapper.get('[data-revision]');
    expect(row.get('time').attributes('datetime')).toBe('2026-10-01T00:00:00Z');
    expect(row.text()).toContain('taro');
    // エディタは隠すだけで残す
    expect(wrapper.find('[data-document-editor]').exists()).toBe(true);
    await wrapper.get('[data-revision]').trigger('click');
    await flushPromises();
    await vi.waitFor(() => {
      const restore = wrapper.findAll('button').find((button) => button.text() === 'この版に戻す');
      if (!restore || restore.attributes('disabled') !== undefined) throw new Error('not ready');
    });
    await wrapper
      .findAll('button')
      .find((button) => button.text() === 'この版に戻す')!
      .trigger('click');
    await flushPromises();
    expect(wrapper.find('[data-revision]').exists()).toBe(false);
    expect(editorOf(wrapper).getText().trim()).toBe('昔の版');
  });

  it('読むだけの人は履歴を見られるが、戻す操作は無い', async () => {
    const wrapper = mountDetail();
    await flushPromises();
    setCollab({ status: 'readonly' });
    await flushPromises();
    await wrapper
      .findAll('button')
      .find((button) => button.text() === '履歴')!
      .trigger('click');
    // 上と同じく、遅延読み込みの module が済むのを待ってから描画を流す
    await import('@/components/documents/DocumentHistory.vue');
    await flushPromises();
    expect(wrapper.find('[data-revision]').exists()).toBe(true);
    await wrapper.get('[data-revision]').trigger('click');
    await flushPromises();
    expect(wrapper.text()).not.toContain('この版に戻す');
  });
});

describe('DocumentDetail 通信の失敗', () => {
  /** 指定したメソッドとパスの要求だけ、オフライン時の fetch と同じく reject させる */
  function failRequest(method: string, pathSuffix: string) {
    const original = globalThis.fetch;
    vi.stubGlobal('fetch', async (input: Request | string, init?: RequestInit) => {
      if (
        typeof input !== 'string' &&
        input.method === method &&
        new URL(input.url).pathname.endsWith(pathSuffix)
      ) {
        throw new TypeError('Failed to fetch');
      }
      return original(input, init);
    });
  }

  it('担当者候補は 1 度だけ取得し、作成ダイアログでも使う', async () => {
    const member = { id: 'user-1', username: 'yupix', avatar_url: null };
    const originalFetch = globalThis.fetch;
    const assignableUsers = vi.fn(() => Response.json([member]));
    vi.stubGlobal('fetch', (input: RequestInfo | URL, init?: RequestInit) =>
      input instanceof Request && new URL(input.url).pathname.endsWith('/assignable-users')
        ? Promise.resolve(assignableUsers())
        : originalFetch(input, init),
    );
    const wrapper = mountDetail();
    await flushPromises();

    const create = wrapper.findAll('button').find((button) => button.text() === 'タスクを作成')!;
    await create.trigger('click');
    await vi.waitFor(() => {
      expect(assignableUsers).toHaveBeenCalledTimes(1);
      expect(wrapper.getComponent({ name: 'CreateTaskDialog' }).props('members')).toEqual([member]);
    });
  });

  it('タスク作成後の結び付けで通信が切れたら、タスクは作成済みと分かるエラーを出す', async () => {
    failRequest('POST', '/tasks/task-9/attachments');
    const wrapper = mountDetail();
    await flushPromises();
    await wrapper
      .findAll('button')
      .find((button) => button.text() === 'タスクを作成')!
      .trigger('click');
    await flushPromises();

    wrapper
      .findComponent({ name: 'CreateTaskDialog' })
      .vm.$emit('created', { id: 'task-9' }, { keepOpen: false });
    await flushPromises();

    expect(wrapper.get('[role="alert"]').text()).toBe(
      'タスクは作成しましたが、このドキュメントに結び付けられませんでした',
    );
  });
});

describe('DocumentDetail のタスク作成', () => {
  /** 本文の文字を選んで T で開く。作成ダイアログの initialTitle に選択範囲が入る */
  async function openWithSelection(wrapper: ReturnType<typeof mountDetail>) {
    await flushPromises();
    const body = wrapper.get('[data-document-body]').element;
    window.getSelection()!.selectAllChildren(body);
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 't', cancelable: true }));
    await flushPromises();
    return wrapper.getComponent({ name: 'CreateTaskDialog' });
  }
  let attachments: string[];
  beforeEach(() => {
    attachments = [];
    const original = globalThis.fetch;
    vi.stubGlobal('fetch', async (input: Request | string, init?: RequestInit) => {
      if (typeof input !== 'string' && input.method === 'POST') {
        const path = new URL(input.url).pathname;
        if (path.endsWith('/attachments')) {
          attachments.push(path);
          return Response.json({}, { status: 201 });
        }
      }
      return original(input, init);
    });
  });

  it('続けて作成するときは開いたまま結び付け、2 件目のタイトルを空にする', async () => {
    const wrapper = mountDetail();
    const dialog = await openWithSelection(wrapper);
    expect(dialog.props('open')).toBe(true);
    expect(dialog.props('initialTitle')).not.toBe('');

    dialog.vm.$emit('created', { id: 'task-9' }, { keepOpen: true });
    await flushPromises();

    expect(dialog.props('open')).toBe(true);
    expect(dialog.props('initialTitle')).toBe('');
    expect(attachments).toEqual([
      '/api/v1/tenants/tenant-1/projects/project-1/tasks/task-9/attachments',
    ]);
  });

  it('続けて作成で結び付けに失敗したら、どのタスクかをキーで示す', async () => {
    const original = globalThis.fetch;
    vi.stubGlobal('fetch', async (input: Request | string, init?: RequestInit) => {
      if (typeof input !== 'string' && new URL(input.url).pathname.endsWith('/attachments')) {
        throw new TypeError('Failed to fetch');
      }
      return original(input, init);
    });
    const wrapper = mountDetail();
    const dialog = await openWithSelection(wrapper);

    dialog.vm.$emit('created', { id: 'task-9', seq_id: 9 }, { keepOpen: true });
    await flushPromises();

    expect(wrapper.get('[role="alert"]').text()).toBe(
      'タスク ENG-9 は作成しましたが、このドキュメントに結び付けられませんでした',
    );
  });

  it('続けて作成しないときは閉じて結び付ける', async () => {
    const wrapper = mountDetail();
    const dialog = await openWithSelection(wrapper);

    dialog.vm.$emit('created', { id: 'task-9' }, { keepOpen: false });
    await flushPromises();

    expect(dialog.props('open')).toBe(false);
    expect(attachments).toHaveLength(1);
  });
});

describe('DocumentDetail の T ショートカット', () => {
  const pressT = () =>
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 't', cancelable: true }));
  // 作成ダイアログは初めて開くまで mount しない（まだ無ければ閉じている）
  const createOpen = (wrapper: ReturnType<typeof mountDetail>) => {
    const dialog = wrapper.findComponent({ name: 'CreateTaskDialog' });
    return dialog.exists() && dialog.props('open');
  };

  it('閲覧中は T で作成ダイアログを開く', async () => {
    const wrapper = mountDetail();
    await flushPromises();
    pressT();
    await flushPromises();
    expect(createOpen(wrapper)).toBe(true);
  });

  it('焦点がエディタにあるときは T で開かない', async () => {
    const wrapper = mountDetail();
    await flushPromises();
    await synced();
    const editor = wrapper.get('[data-document-editor]').element;
    editor.dispatchEvent(
      new KeyboardEvent('keydown', { key: 't', bubbles: true, cancelable: true }),
    );
    await flushPromises();
    expect(createOpen(wrapper)).toBe(false);
  });

  it('読み込み中は T で開かず、読み込み後も勝手に開かない', async () => {
    const original = globalThis.fetch;
    let finish!: () => void;
    const gate = new Promise<void>((resolve) => {
      finish = resolve;
    });
    vi.stubGlobal('fetch', async (input: Request | string, init?: RequestInit) => {
      if (typeof input !== 'string' && new URL(input.url).pathname.endsWith('/drive/folders')) {
        await gate;
      }
      return original(input, init);
    });
    const wrapper = mountDetail();
    await flushPromises();
    expect(wrapper.find('[aria-label="読み込み中"]').exists()).toBe(true);
    pressT();
    finish();
    await flushPromises();
    expect(wrapper.get('h1').text()).toBe('仕様');
    expect(createOpen(wrapper)).toBe(false);
  });

  it('取得に失敗したら T で開かない', async () => {
    const original = globalThis.fetch;
    vi.stubGlobal('fetch', async (input: Request | string, init?: RequestInit) => {
      if (
        typeof input !== 'string' &&
        new URL(input.url).pathname.endsWith('/drive/files/file-1')
      ) {
        return Response.json({ message: 'x' }, { status: 500 });
      }
      return original(input, init);
    });
    const wrapper = mountDetail();
    await flushPromises();
    expect(wrapper.text()).toContain('ドキュメントの読み込みに失敗しました');
    pressT();
    await flushPromises();
    expect(createOpen(wrapper)).toBe(false);
  });

  it('対象外のファイルでは T で開かない', async () => {
    const original = globalThis.fetch;
    vi.stubGlobal('fetch', async (input: Request | string, init?: RequestInit) => {
      if (typeof input !== 'string' && new URL(input.url).pathname.endsWith('/drive/folders')) {
        return Response.json([{ id: 'other-root' }]);
      }
      return original(input, init);
    });
    const wrapper = mountDetail();
    await flushPromises();
    expect(wrapper.text()).toContain('ドキュメントが見つかりません');
    pressT();
    await flushPromises();
    expect(createOpen(wrapper)).toBe(false);
  });
});
