import type { Editor } from '@tiptap/core';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { Awareness } from 'y-protocols/awareness';
import * as Y from 'yjs';

import { pendingExternal } from '@/composables/useExternalLinkGuard';
import type { MentionCandidate } from '@/lib/comment-mention';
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
  props: Partial<{
    disabled: boolean;
    uploadFile: ReturnType<typeof vi.fn>;
    mentionCandidates: MentionCandidate[];
  }> = {},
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
      mentionCandidates: props.mentionCandidates,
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

  describe('候補のメニューの Tab', () => {
    const options = () => [...document.body.querySelectorAll('[role="option"]')];
    const mentionCandidates: MentionCandidate[] = [
      { id: '11111111-1111-4111-8111-111111111111', username: 'hanako' },
      { id: '22222222-2222-4222-8222-222222222222', username: 'taro' },
    ];
    const selectedIndex = () =>
      options().findIndex((option) => option.getAttribute('aria-selected') === 'true');

    /** 文書の最後の文字の後に text を打ち、候補のメニューを開く */
    async function openMenu(
      markdown: string,
      text: string,
      props: Parameters<typeof mountEditor>[1] = {},
    ) {
      const mounted = mountEditor(docOf(markdown), props);
      await flushPromises();
      const editor = mounted.editor();
      let end = 1;
      editor.state.doc.descendants((node, pos) => {
        if (node.isText) end = pos + node.nodeSize;
      });
      editor.chain().focus().setTextSelection(end).insertContent(text).run();
      await flushPromises();
      expect(options().length).toBeGreaterThan(1);
      expect(selectedIndex()).toBe(0);
      const press = async (key: string, init: KeyboardEventInit = {}) => {
        const event = new KeyboardEvent('keydown', {
          key,
          bubbles: true,
          cancelable: true,
          ...init,
        });
        editor.view.dom.dispatchEvent(event);
        await flushPromises();
        return event.defaultPrevented;
      };
      return { ...mounted, press };
    }

    it('Tab で次、Shift+Tab で前の候補へ動き、端では反対側へ回る', async () => {
      const { press } = await openMenu('本文\n', ' /');
      expect(await press('Tab')).toBe(true);
      expect(selectedIndex()).toBe(1);
      expect(await press('Tab', { shiftKey: true })).toBe(true);
      expect(selectedIndex()).toBe(0);
      await press('Tab', { shiftKey: true });
      expect(selectedIndex()).toBe(options().length - 1);
      await press('Tab');
      expect(selectedIndex()).toBe(0);
    });

    it.each([
      ['リストの項目', '- a\n- b\n'],
      ['表の最後のセル', '| a | b |\n| - | - |\n| c | d |\n'],
    ])('%sでも候補だけが動き、文書とカーソルは変わらない', async (_, markdown) => {
      const { editor, press } = await openMenu(markdown, ' /');
      const before = editor().state;
      expect(await press('Tab')).toBe(true);
      expect(selectedIndex()).toBe(1);
      expect(await press('Tab', { shiftKey: true })).toBe(true);
      expect(selectedIndex()).toBe(0);
      expect(editor().getJSON()).toEqual(before.doc.toJSON());
      expect(editor().state.selection.toJSON()).toEqual(before.selection.toJSON());
    });

    it.each(['/', '@'])(
      '`%s` に該当する候補が無い間の Tab は、リストの字下げと表のセルの移動に渡す',
      async (char) => {
        const list = await openMenu('- a\n- b\n', ` ${char}`, { mentionCandidates });
        list.editor().commands.insertContent('該当しない語');
        await flushPromises();
        expect(options()).toHaveLength(0);
        const flat = list.editor().getJSON();
        // 矢印は今までどおり握る
        expect(await list.press('ArrowDown')).toBe(true);
        expect(await list.press('Tab')).toBe(true);
        expect(list.editor().getJSON().content![0]!.content).toHaveLength(1);
        expect(await list.press('Tab', { shiftKey: true })).toBe(true);
        expect(list.editor().getJSON()).toEqual(flat);
        list.wrapper.unmount();

        const table = await openMenu('| a | b |\n| - | - |\n| c | d |\n', ` ${char}`, {
          mentionCandidates,
        });
        table.editor().commands.insertContent('該当しない語');
        await flushPromises();
        expect(options()).toHaveLength(0);
        const cell = () => table.editor().state.selection.$from.parent.textContent;
        expect(await table.press('Tab', { shiftKey: true })).toBe(true);
        expect(cell()).toBe('c');
        expect(await table.press('Tab')).toBe(true);
        expect(cell()).toBe(`d ${char}該当しない語`);
      },
    );

    it('段落で該当する候補が無い間の Tab は、ブラウザーに渡す', async () => {
      const { editor, press } = await openMenu('本文\n', ' /');
      editor().commands.insertContent('該当しない語');
      await flushPromises();
      expect(options()).toHaveLength(0);
      expect(await press('Tab')).toBe(false);
      expect(await press('Tab', { shiftKey: true })).toBe(false);
    });

    /** 段落の末尾に埋め込める URL を貼り、貼り付けのメニューを開く */
    async function pasteUrl(url: string) {
      const mounted = mountEditor(docOf('本文\n'), { mentionCandidates });
      await flushPromises();
      const { editor } = mounted;
      const { view } = editor();
      const clipboardData = {
        files: [],
        getData: (type: string) => (type === 'text/plain' ? url : ''),
      };
      editor().commands.setTextSelection(3);
      view.someProp('handlePaste', (handle) =>
        handle(view, { clipboardData } as unknown as ClipboardEvent, view.state.doc.slice(0, 0)),
      );
      await flushPromises();
      expect(options()).toHaveLength(2);
      expect(options()[1]!.textContent).toContain('リンクのまま');
      return mounted;
    }

    it.each([
      ['該当する候補が無い', '(@ana)', false],
      ['該当する候補が無い', '(@ana)', true],
      ['候補に当たる', '(@hana', false],
      ['候補に当たる', '(@hana', true],
    ])(
      '貼った URL の中の `@` が%s（%s）とき、候補を読み上げず Tab を素通しする（Shift: %s）',
      async (_, tail, shiftKey) => {
        const { wrapper, editor } = await pasteUrl(
          `https://www.figma.com/design/demo/Mockup-${tail}`,
        );
        const live = wrapper.get('[data-menu-selection]');
        expect(live.text()).toBe('');
        const event = new KeyboardEvent('keydown', {
          key: 'Tab',
          shiftKey,
          bubbles: true,
          cancelable: true,
        });
        editor().view.dom.dispatchEvent(event);
        await flushPromises();
        expect(options()).toHaveLength(0);
        expect(live.text()).toBe('');
        expect(event.defaultPrevented).toBe(false);
      },
    );

    it.each(['@', ' @', '（@'])('貼った URL の直後に打った `%s` では候補を開く', async (typed) => {
      const { wrapper, editor } = await pasteUrl('https://www.figma.com/design/demo/Mockup');
      const { view } = editor();
      for (const char of typed) view.dispatch(view.state.tr.insertText(char));
      await flushPromises();
      expect(options()).toHaveLength(mentionCandidates.length);
      expect(wrapper.get('[data-menu-selection]').text()).toBe('hanako（1 / 2）');
    });

    it.each([
      ['[資料](https://example.com/a)', ' @'],
      ['[資料](https://example.com/a)', '（@'],
      ['[資料](https://example.com/a)', '(@'],
      ['https://example.com/a', '（@'],
      ['https://example.com/a', '(@'],
      ['https://example.com/(@hana', '（@'],
      ['[@hanako](https://example.com/@hanako)', '（@'],
    ])('本文にあるリンク %s の直後に打った `%s` では候補を開く', async (markdown, typed) => {
      const { editor } = mountEditor(docOf(`${markdown}\n`), { mentionCandidates });
      await flushPromises();
      const { view } = editor();
      editor().commands.setTextSelection(view.state.doc.child(0).nodeSize - 1);
      for (const char of typed) view.dispatch(view.state.tr.insertText(char));
      await flushPromises();
      expect(options()).toHaveLength(mentionCandidates.length);
    });

    it('URL でないリンクの文字の中の `@` では候補を開く', async () => {
      const { editor } = mountEditor(docOf('[資料 @hana](https://example.com/@hana)\n'), {
        mentionCandidates,
      });
      await flushPromises();
      editor().commands.setTextSelection(9);
      await flushPromises();
      expect(options()).toHaveLength(1);
    });

    it.each(['https://example.com/a/(@hana', 'https://example.com/資料/（@hana'])(
      '埋め込めない URL（%s）を貼ったとき、中の `@` では候補を開かず Tab を素通しする',
      async (url) => {
        const { wrapper, editor } = mountEditor(docOf('本文\n'), { mentionCandidates });
        await flushPromises();
        editor().commands.setTextSelection(3);
        editor().view.pasteText(url, {
          clipboardData: { getData: (type: string) => (type === 'text/plain' ? url : '') },
        } as unknown as ClipboardEvent);
        await flushPromises();
        expect(editor().getAttributes('link').href).toBe(url);
        expect(options()).toHaveLength(0);
        expect(wrapper.get('[data-menu-selection]').text()).toBe('');
        for (const shiftKey of [false, true]) {
          const event = new KeyboardEvent('keydown', {
            key: 'Tab',
            shiftKey,
            bubbles: true,
            cancelable: true,
          });
          editor().view.dom.dispatchEvent(event);
          expect(event.defaultPrevented).toBe(false);
        }
      },
    );

    it.each([
      ['https://example.com/資料/（@hana', 'https://example.com/%E8%B3%87%E6%96%99/%EF%BC%88@hana'],
      ['www.example.com/(@hana', 'http://www.example.com/%28@hana'],
      ['https://example.com/%zz/(@hana', 'https://example.com/%zz/(@hana'],
    ])('文字が %s、リンク先が %s でも、URL の中の `@` では候補を開かない', async (text, href) => {
      const { editor } = mountEditor(docOf(`[${text}](<${href}>)\n`), { mentionCandidates });
      await flushPromises();
      editor().commands.setTextSelection(text.length + 1);
      await flushPromises();
      expect(editor().getAttributes('link').href).toBe(href);
      expect(options()).toHaveLength(0);
    });

    it('同名の候補へ移っても読み上げの文字が変わる', async () => {
      const { wrapper, press } = await openMenu('本文\n', ' @', {
        mentionCandidates: mentionCandidates.map((user) => ({ ...user, username: 'hanako' })),
      });
      const live = wrapper.get('[data-menu-selection]');
      expect(live.text()).toBe('hanako（1 / 2）');
      await press('Tab');
      expect(live.text()).toBe('hanako（2 / 2）');
      await press('Tab', { shiftKey: true });
      expect(live.text()).toBe('hanako（1 / 2）');
    });

    it('選んでいる候補の名前と位置を読み上げに伝え、閉じると空にする', async () => {
      const { wrapper, press } = await openMenu('本文\n', ' @', { mentionCandidates });
      const live = wrapper.get('[data-menu-selection]');
      expect(live.attributes('aria-live')).toBe('polite');
      expect(live.text()).toBe('hanako（1 / 2）');
      await press('Tab');
      expect(live.text()).toBe('taro（2 / 2）');
      await press('Escape');
      expect(options()).toHaveLength(0);
      expect(live.text()).toBe('');
    });

    it('変換中と修飾キー付きの Tab では動かない', async () => {
      const { press } = await openMenu('本文\n', ' /');
      for (const init of [
        { isComposing: true },
        { ctrlKey: true },
        { metaKey: true },
        { altKey: true },
      ]) {
        await press('Tab', init);
        expect(selectedIndex()).toBe(0);
      }
      await press('Tab');
      expect(selectedIndex()).toBe(1);
    });

    it('Tab で選んだ候補が Enter で入る', async () => {
      const { exposed, press } = await openMenu('本文\n', ' /');
      await press('Tab');
      expect(options()[1]!.textContent).toContain('見出し 2');
      await press('Enter');
      expect(options()).toHaveLength(0);
      expect(exposed.getMarkdown()).toMatch(/^## 本文/);
    });

    it('`@` の候補も Tab で動く', async () => {
      const { exposed, press } = await openMenu('本文\n', ' @', {
        mentionCandidates,
      });
      expect(await press('Tab')).toBe(true);
      expect(selectedIndex()).toBe(1);
      await press('Enter');
      expect(exposed.getMarkdown()).toContain('<@22222222-2222-4222-8222-222222222222>');
    });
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
