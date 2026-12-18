import { Editor, type JSONContent } from '@tiptap/core';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { documentExtensions } from '../schema';
import { filterSlashItems, slashItems } from '../slash-items';

const editors: Editor[] = [];
afterEach(() => {
  for (const editor of editors.splice(0)) editor.destroy();
});

/** 段落に `/` だけを打った状態で項目を実行し、最上位のノードを返す */
function runItem(id: string) {
  const editor = new Editor({
    element: document.createElement('div'),
    extensions: documentExtensions(),
    content: {
      type: 'doc',
      content: [{ type: 'paragraph', content: [{ type: 'text', text: '/' }] }],
    },
  });
  editors.push(editor);
  const attachFile = vi.fn();
  const item = slashItems().find((candidate) => candidate.id === id)!;
  item.run(editor, { from: 1, to: 2 }, { attachFile });
  const top: JSONContent = editor.getJSON().content![0]!;
  return { top, attachFile, text: editor.state.doc.textContent };
}

describe('filterSlashItems', () => {
  it('名前と語で絞り込み、大文字小文字を区別しない', () => {
    const items = slashItems();
    expect(filterSlashItems(items, '').length).toBe(items.length);
    expect(filterSlashItems(items, '見出し').map((item) => item.id)).toEqual([
      'heading1',
      'heading2',
      'heading3',
    ]);
    expect(filterSlashItems(items, 'H2').map((item) => item.id)).toEqual(['heading2']);
    expect(filterSlashItems(items, 'mermaid').map((item) => item.id)).toEqual(['mermaid']);
    expect(filterSlashItems(items, 'alert').length).toBe(5);
    expect(filterSlashItems(items, 'zzz')).toEqual([]);
  });
});

describe('slashItems', () => {
  it.each([
    ['heading1', { type: 'heading', attrs: { level: 1 } }],
    ['heading3', { type: 'heading', attrs: { level: 3 } }],
    ['bulletList', { type: 'bulletList' }],
    ['orderedList', { type: 'orderedList' }],
    ['taskList', { type: 'taskList' }],
    ['blockquote', { type: 'blockquote' }],
    ['codeBlock', { type: 'codeBlock', attrs: { language: null } }],
    ['mermaid', { type: 'codeBlock', attrs: { language: 'mermaid' } }],
    ['table', { type: 'table' }],
    ['alert-warning', { type: 'kfmAlert', attrs: { kind: 'warning' } }],
    ['horizontalRule', { type: 'horizontalRule' }],
  ])('%s は `/` を消して期待のノードを入れる', (id, expected) => {
    const { top, text } = runItem(id);
    expect(top).toMatchObject(expected);
    expect(text).not.toContain('/');
  });

  it('表は 3 行 3 列で、先頭の行が見出し', () => {
    const { top } = runItem('table');
    expect(top.content).toHaveLength(3);
    const header = top.content![0]!.content ?? [];
    expect(header.map((cell) => cell.type)).toEqual(['tableHeader', 'tableHeader', 'tableHeader']);
  });

  it('ファイルの添付は `/` を消して選ぶダイアログを開く', () => {
    const { top, attachFile, text } = runItem('attachFile');
    expect(attachFile).toHaveBeenCalledOnce();
    expect(top.type).toBe('paragraph');
    expect(text).toBe('');
  });
});
