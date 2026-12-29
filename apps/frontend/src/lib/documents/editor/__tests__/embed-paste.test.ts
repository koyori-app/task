import { Editor } from '@tiptap/core';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { applyEmbedChoice, EmbedPaste, embedPasteKey, type EmbedPasteState } from '../embed-paste';
import { docToMarkdown, markdownToDoc } from '../markdown';
import { editorExtensions } from '../node-views';

const URL = 'https://youtu.be/dQw4w9WgXcQ';

const editors: Editor[] = [];
afterEach(() => {
  for (const editor of editors.splice(0)) editor.destroy();
});

function setup(markdown: string, caret: number) {
  const onChange = vi.fn<(state: EmbedPasteState | null) => void>();
  const editor = new Editor({
    element: document.createElement('div'),
    extensions: [...editorExtensions(), EmbedPaste.configure({ onChange })],
    content: markdownToDoc(markdown),
  });
  editors.push(editor);
  editor.commands.setTextSelection(caret);
  const paste = (text: string) =>
    editor.view.someProp('handlePaste', (f) =>
      f(
        editor.view,
        {
          clipboardData: { getData: (type: string) => (type === 'text/plain' ? text : '') },
        } as unknown as ClipboardEvent,
        editor.state.doc.slice(0, 0),
      ),
    );
  const key = (k: string, init: KeyboardEventInit = {}) =>
    editor.view.someProp('handleKeyDown', (f) =>
      f(editor.view, new KeyboardEvent('keydown', { key: k, ...init })),
    );
  const menu = () => embedPasteKey.getState(editor.state);
  return { editor, onChange, paste, key, menu };
}

describe('EmbedPaste', () => {
  it('埋め込める URL はリンクとして入れてメニューを開き、Enter で埋め込みにする', () => {
    const { editor, onChange, paste, key, menu } = setup('\n', 1);
    expect(paste(URL)).toBe(true);
    expect(menu()).toMatchObject({ url: URL, label: 'YouTube', selected: 0 });
    expect(onChange.mock.lastCall?.[0]).toMatchObject({ url: URL });
    expect(docToMarkdown(editor.getJSON())).toBe(`[${URL}](${URL})\n`);

    expect(key('Enter')).toBe(true);
    expect(editor.state.doc.firstChild!.type.name).toBe('embed');
    expect(docToMarkdown(editor.getJSON())).toBe(`<${URL}>\n`);
    expect(menu()).toBeNull();
    expect(onChange.mock.lastCall?.[0]).toBeNull();
  });

  it('↓ で「リンクのまま」を選んで Enter ならリンクのまま閉じる', () => {
    const { editor, paste, key, menu } = setup('\n', 1);
    paste(URL);
    expect(key('ArrowDown')).toBe(true);
    expect(menu()?.selected).toBe(1);
    key('Enter');
    expect(menu()).toBeNull();
    expect(docToMarkdown(editor.getJSON())).toBe(`[${URL}](${URL})\n`);
  });

  it('Shift だけでは閉じず、Shift と一緒に押したキーで閉じてそのまま渡す', () => {
    const { editor, paste, key, menu } = setup('\n', 1);
    for (const next of ['Tab', 'Enter', 'ArrowDown']) {
      paste(URL);
      const before = editor.getJSON();
      expect(key('Shift', { shiftKey: true })).toBeFalsy();
      expect(menu()).not.toBeNull();
      const plugin = embedPasteKey.get(editor.state)!;
      const event = new KeyboardEvent('keydown', { key: next, shiftKey: true });
      expect(plugin.props.handleKeyDown!.call(plugin, editor.view, event)).toBe(false);
      expect(menu()).toBeNull();
      expect(editor.getJSON()).toEqual(before);
    }
  });

  it('Esc はリンクのまま閉じ、他のキーは閉じてそのまま入力に渡す', () => {
    const { paste, key, menu } = setup('\n', 1);
    paste(URL);
    expect(key('Escape')).toBe(true);
    expect(menu()).toBeNull();
    paste(URL);
    expect(key('a')).toBeFalsy();
    expect(menu()).toBeNull();
  });

  it('文の途中に貼って埋め込むと、段落を分けて間に置く', () => {
    const { editor, paste, menu } = setup('前後\n', 2);
    paste(URL);
    applyEmbedChoice(editor.view, 'embed');
    expect(menu()).toBeNull();
    expect(editor.state.doc.content.content.map((node) => node.type.name)).toEqual([
      'paragraph',
      'embed',
      'paragraph',
    ]);
    expect(docToMarkdown(editor.getJSON())).toBe(`前\n\n<${URL}>\n\n後\n`);
  });

  it('自分の編集やカーソルの移動で閉じる', () => {
    const { editor, paste, menu } = setup('本文\n', 3);
    paste(URL);
    editor.commands.insertContent('x');
    expect(menu()).toBeNull();
    paste(URL);
    editor.commands.setTextSelection(1);
    expect(menu()).toBeNull();
  });

  it.each([
    ['埋め込めない URL', 'https://example.com/'],
    ['URL 以外を含む文字', `見て ${URL}`],
  ])('%s は横取りしない', (_name, text) => {
    const { paste, menu } = setup('\n', 1);
    expect(paste(text)).toBeFalsy();
    expect(menu()).toBeNull();
  });

  it('コードブロックの中では横取りしない', () => {
    const { paste, menu } = setup('```\nx\n```\n', 2);
    expect(paste(URL)).toBeFalsy();
    expect(menu()).toBeNull();
  });
});
