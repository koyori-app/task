import type { Editor } from '@tiptap/core';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { Awareness } from 'y-protocols/awareness';
import * as Y from 'yjs';

import { pendingExternal } from '@/composables/useExternalLinkGuard';
import { toInitialState } from '@/lib/documents/editor/codec';
import DocumentEditor from '../DocumentEditor.vue';

enableAutoUnmount(afterEach);

type Exposed = {
  getMarkdown: () => string;
  selectionText: () => string;
  setMarkdown: (markdown: string) => void;
};

function mountEditor(
  doc: Y.Doc,
  props: Partial<{ disabled: boolean; uploadFile: ReturnType<typeof vi.fn> }> = {},
) {
  const wrapper = mount(DocumentEditor, {
    attachTo: document.body,
    props: {
      doc,
      awareness: new Awareness(doc),
      user: { name: '花子', color: '#ef4444' },
      disabled: props.disabled ?? false,
      uploadFile: props.uploadFile as never,
      tenant: 'acme',
      tasks: [],
    },
  });
  const dom = () =>
    (wrapper.element as HTMLElement).querySelector<HTMLElement>('[data-document-editor]')!;
  const editor = () => (dom() as unknown as { editor: Editor }).editor;
  return { wrapper, dom, editor, exposed: wrapper.vm as unknown as Exposed };
}

// Tiptap の Vue 版は選択の変化を 2 フレーム後に描画へ伝える
const nextFrames = () =>
  new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));

const docOf = (markdown: string) => {
  const doc = new Y.Doc();
  Y.applyUpdate(doc, toInitialState(markdown));
  return doc;
};

/** 2 つの Y.Doc を、更新を互いに当てて結ぶ（サーバーの中継の代わり） */
function link(a: Y.Doc, b: Y.Doc) {
  Y.applyUpdate(b, Y.encodeStateAsUpdate(a));
  a.on('update', (update, origin) => origin !== 'relay' && Y.applyUpdate(b, update, 'relay'));
  b.on('update', (update, origin) => origin !== 'relay' && Y.applyUpdate(a, update, 'relay'));
}

describe('DocumentEditor', () => {
  it('スラッシュのメニューで選んだ項目は、他の人が上で入力しても先頭へ戻らない', async () => {
    const a = docOf('上\n\n下\n');
    const b = new Y.Doc();
    link(a, b);
    const first = mountEditor(a);
    const second = mountEditor(b);
    await flushPromises();
    const end = first.editor().state.doc.content.size - 1;
    first.editor().chain().focus().setTextSelection(end).splitBlock().insertContent('/').run();
    await flushPromises();
    const selectedLabel = () =>
      document.body.querySelector('[role="option"][aria-selected="true"]')?.textContent?.trim();
    const top = selectedLabel();
    first.editor().view.dom.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown' }));
    await flushPromises();
    const chosen = selectedLabel();
    expect(chosen).not.toBe(top);

    const counts: number[] = [];
    const observer = new MutationObserver(() =>
      counts.push(document.body.querySelectorAll('[role="option"]').length),
    );
    observer.observe(document.body, { childList: true, subtree: true });
    second.editor().chain().setTextSelection(1).insertContent('追記').run();
    await flushPromises();
    observer.disconnect();
    expect(counts).not.toContain(0);
    expect(first.exposed.getMarkdown()).toContain('追記上');
    expect(selectedLabel()).toBe(chosen);
  });

  it('同じ文書に結んだ 2 つのエディタで、片方の入力がもう片方に出る', async () => {
    const a = docOf('# 題\n\n本文\n');
    const b = new Y.Doc();
    link(a, b);
    const first = mountEditor(a);
    const second = mountEditor(b);
    await flushPromises();
    expect(second.exposed.getMarkdown()).toBe('# 題\n\n本文\n');

    first
      .editor()
      .chain()
      .setTextSelection(first.editor().state.doc.content.size - 1)
      .insertContent('追記')
      .run();
    expect(second.exposed.getMarkdown()).toBe('# 題\n\n本文追記\n');
    expect(second.dom().textContent).toContain('本文追記');
  });

  it('選択した文字を題の形で返す', async () => {
    const { editor, exposed } = mountEditor(docOf('ログイン画面の\n\nエラー表示を直す\n'));
    await flushPromises();
    expect(exposed.selectionText()).toBe('');
    editor().commands.setTextSelection({ from: 1, to: editor().state.doc.content.size - 1 });
    expect(exposed.selectionText()).toBe('ログイン画面の エラー表示を直す');
  });

  it('setMarkdown は文書を置き換え、取り消せる', async () => {
    const { editor, exposed } = mountEditor(docOf('今\n'));
    await flushPromises();
    exposed.setMarkdown('# 版\n\n戻した本文\n');
    expect(exposed.getMarkdown()).toBe('# 版\n\n戻した本文\n');
    editor().commands.undo();
    expect(exposed.getMarkdown()).toBe('今\n');
  });

  it('画像を貼り付けると uploadFile を呼び、終わったら画像を入れる', async () => {
    const uploadFile = vi.fn(async (file: File) => ({
      id: '0b6f3d4e-1c2a-4f5b-8d9e-0a1b2c3d4e5f',
      name: file.name,
      mimeType: 'image/png',
    }));
    const { wrapper, editor, exposed } = mountEditor(docOf('本文\n'), { uploadFile });
    await flushPromises();
    const file = new File(['x'], 'shot.png', { type: 'image/png' });
    const view = editor().view;
    const handled = view.someProp('handlePaste', (handler) =>
      handler(
        view,
        { clipboardData: { files: [file], getData: () => '' } } as never,
        null as never,
      ),
    );
    expect(handled).toBe(true);
    await flushPromises();
    expect(uploadFile).toHaveBeenCalledWith(file, expect.any(AbortSignal));
    expect(exposed.getMarkdown()).toContain(
      '![shot.png](/v1/drive/files/0b6f3d4e-1c2a-4f5b-8d9e-0a1b2c3d4e5f/content)',
    );
    expect(wrapper.emitted('update:uploading')).toEqual([[true], [false]]);
  });

  it('表のメニューで行と列が増減し、見出しの行は消せない', async () => {
    const { wrapper, editor, exposed } = mountEditor(docOf('| a | b |\n| - | - |\n| 1 | 2 |\n'));
    await flushPromises();
    const button = (label: string) =>
      (wrapper.element as HTMLElement).querySelector<HTMLButtonElement>(
        `[data-table-menu] [aria-label="${label}"]`,
      ) ??
      [
        ...(wrapper.element as HTMLElement).querySelectorAll<HTMLButtonElement>(
          '[data-table-menu] button',
        ),
      ].find((candidate) => candidate.textContent?.trim() === label)!;
    const rows = () => exposed.getMarkdown().trim().split('\n').length;
    const columns = () => exposed.getMarkdown().split('\n')[0]!.split('|').length - 2;

    // 見出しの行の中
    editor().commands.setTextSelection(3);
    await nextFrames();
    expect(button('行を消す').disabled).toBe(true);
    expect(button('上に行を足す').disabled).toBe(true);

    // 本文の行の中
    const bodyCell = editor().state.doc.content.size - 4;
    editor().commands.setTextSelection(bodyCell);
    await nextFrames();
    expect(button('行を消す').disabled).toBe(false);
    button('下に行を足す').click();
    expect(rows()).toBe(4);
    button('行を消す').click();
    expect(rows()).toBe(3);
    button('右に列を足す').click();
    expect(columns()).toBe(3);
    button('列を消す').click();
    expect(columns()).toBe(2);
    button('中央にそろえる').click();
    expect(exposed.getMarkdown().split('\n')[1]).toMatch(/:-+:/);
  });

  it('リンクの中にカーソルがあると、URL と開くボタンのバブルを出す', async () => {
    const { wrapper, editor } = mountEditor(docOf('前 [外部のリンク](https://example.com/x) 後\n'));
    await flushPromises();
    const menu = () => (wrapper.element as HTMLElement).querySelector('[data-link-menu]');

    editor().commands.setTextSelection(6);
    await nextFrames();
    expect(menu()?.textContent).toContain('https://example.com/x');
    const open = menu()!.querySelector<HTMLButtonElement>('[aria-label="リンクを開く"]')!;
    expect(open.disabled).toBe(false);
    open.click();
    expect(pendingExternal.value?.host).toBe('example.com');
    pendingExternal.value = null;

    // 範囲を選んでいる間は書式のバブルだけを出す
    // 選択の変化はバブルへ間を置いて（updateDelay）届く
    editor().commands.setTextSelection({ from: 5, to: 7 });
    await vi.waitFor(() => expect(menu()).toBeNull());
  });

  it('disabled ではリンクのバブルを出さない', async () => {
    const { wrapper, editor } = mountEditor(docOf('[外部のリンク](https://example.com/x)\n'), {
      disabled: true,
    });
    await flushPromises();
    editor().commands.setTextSelection(3);
    await nextFrames();
    expect(wrapper.find('[data-link-menu]').exists()).toBe(false);
  });

  it('disabled では編集できず、ツールバーを出さない', async () => {
    const { wrapper, editor } = mountEditor(docOf('本文\n'), { disabled: true });
    await flushPromises();
    expect(editor().isEditable).toBe(false);
    expect(wrapper.find('[role="toolbar"]').exists()).toBe(false);
    await wrapper.setProps({ disabled: false });
    expect(editor().isEditable).toBe(true);
  });
});
