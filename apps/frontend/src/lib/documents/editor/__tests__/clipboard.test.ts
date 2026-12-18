import { Editor, type JSONContent } from '@tiptap/core';
import { AllSelection, NodeSelection, TextSelection } from '@tiptap/pm/state';
import { CellSelection } from '@tiptap/pm/tables';
import { afterEach, describe, expect, it } from 'vitest';

import { docToMarkdown, markdownToDoc } from '../markdown';
import { createMentionSource } from '../mention';
import { editorExtensions, type EditorContext } from '../node-views';

const editors: Editor[] = [];
afterEach(() => {
  for (const editor of editors.splice(0)) editor.destroy();
});

function editorOf(content: string | JSONContent, context: EditorContext = {}) {
  const editor = new Editor({
    element: document.createElement('div'),
    extensions: editorExtensions(context),
    content: typeof content === 'string' ? markdownToDoc(content) : content,
  });
  editors.push(editor);
  return editor;
}

/** 文書の中で `text` が始まる位置 */
function posOf(editor: Editor, text: string): number {
  let found = -1;
  editor.state.doc.descendants((node, pos) => {
    if (found >= 0) return false;
    const index = node.isText ? node.text!.indexOf(text) : -1;
    if (index >= 0) found = pos + index;
    return true;
  });
  if (found < 0) throw new Error(`not found: ${text}`);
  return found;
}

/** `from` の頭から `to` の末尾までを選ぶ */
function selectText(editor: Editor, from: string, to = from) {
  editor.commands.setTextSelection({
    from: posOf(editor, from),
    to: posOf(editor, to) + to.length,
  });
}

/** `text` を含むセルの位置 */
const cellOf = (editor: Editor, text: string) => {
  const $pos = editor.state.doc.resolve(posOf(editor, text));
  return $pos.before($pos.depth - 1);
};

function selectCells(editor: Editor, anchor: string, head: string) {
  editor.commands.setCellSelection({
    anchorCell: cellOf(editor, anchor),
    headCell: cellOf(editor, head),
  });
}

function pressSelectAll(editor: Editor) {
  editor.view.dom.dispatchEvent(
    new KeyboardEvent('keydown', { key: 'a', ctrlKey: true, bubbles: true, cancelable: true }),
  );
}

function press(editor: Editor, key: string) {
  editor.view.dom.dispatchEvent(
    new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }),
  );
}

const copied = (editor: Editor) =>
  editor.view.serializeForClipboard(editor.state.selection.content());
const copiedText = (editor: Editor) => copied(editor).text;

const isWholeTable = (editor: Editor) => {
  const { selection } = editor.state;
  return (
    selection instanceof CellSelection && selection.isColSelection() && selection.isRowSelection()
  );
};

const TABLE = '| a | b |\n| - | - |\n| c | d |\n| e | f |\n';
const markdownOf = (markdown: string) => docToMarkdown(markdownToDoc(markdown)).replace(/\n+$/, '');

describe('Ctrl+A / ⌘+A', () => {
  it('表のセルにカーソルがあれば表の全セルを選び、もう 1 度で文書の全体を選ぶ', () => {
    const editor = editorOf(`前\n\n${TABLE}\n後\n`);
    editor.commands.setTextSelection(posOf(editor, 'c'));
    pressSelectAll(editor);
    expect(isWholeTable(editor)).toBe(true);
    expect(editor.state.selection.from).toBeGreaterThan(posOf(editor, '前'));
    expect(editor.state.selection.to).toBeLessThan(posOf(editor, '後'));

    pressSelectAll(editor);
    expect(editor.state.selection).toBeInstanceOf(AllSelection);
  });

  it('一部のセルを選んでいれば、表の全セルに広げる', () => {
    const editor = editorOf(TABLE);
    selectCells(editor, 'c', 'd');
    expect(isWholeTable(editor)).toBe(false);
    pressSelectAll(editor);
    expect(isWholeTable(editor)).toBe(true);
  });

  it.each([
    ['表の外の段落', '段落'],
    ['コードブロックの中', 'code'],
  ])('%s では文書の全体を選ぶ', (_name, at) => {
    const editor = editorOf(`段落\n\n\`\`\`js\ncode\n\`\`\`\n\n${TABLE}`);
    editor.commands.setTextSelection(posOf(editor, at) + 1);
    pressSelectAll(editor);
    expect(editor.state.selection).toBeInstanceOf(AllSelection);
  });

  it('表の全体を選んで Backspace を押すと表を消し、前後の段落は残す', () => {
    const editor = editorOf(`前\n\n${TABLE}\n後\n`);
    editor.commands.setTextSelection(posOf(editor, 'a'));
    pressSelectAll(editor);
    press(editor, 'Backspace');
    expect(docToMarkdown(editor.getJSON())).toBe('前\n\n後\n');
  });
});

describe('コピーの text/plain（Markdown）', () => {
  it('表の全体は Markdown の表になり、text/html には表が残る', () => {
    const editor = editorOf(`前\n\n${TABLE}\n後\n`);
    editor.commands.setTextSelection(posOf(editor, 'a'));
    pressSelectAll(editor);
    expect(copiedText(editor)).toBe(markdownOf(TABLE));
    expect(copied(editor).dom.querySelector('table')).not.toBeNull();
  });

  it('2 行目のセル 2 つは、その行を見出し行にした表になる', () => {
    const editor = editorOf(TABLE);
    selectCells(editor, 'c', 'd');
    expect(copiedText(editor)).toBe(markdownOf('| c | d |\n| - | - |\n'));
  });

  it('セル 1 つは中の文字だけになる', () => {
    const editor = editorOf(TABLE);
    selectCells(editor, 'e', 'e');
    expect(copiedText(editor)).toBe('e');
  });

  it('段落の中の部分は書式を Markdown で残す', () => {
    const editor = editorOf('前 **太字** と [x](https://example.com) 後\n');
    selectText(editor, '太字', 'x');
    expect(copiedText(editor)).toBe('**太字** と [x](https://example.com)');
  });

  it('見出しの中の文字だけなら `#` を付けず、次の段落までなら見出しごと載せる', () => {
    const editor = editorOf('# 題\n\n本文\n');
    selectText(editor, '題');
    expect(copiedText(editor)).toBe('題');
    selectText(editor, '題', '本文');
    expect(copiedText(editor)).toBe('# 題\n\n本文');
  });

  it.each([
    ['番号つきリスト', '1. 一\n2. 二\n', '1. 一\n2. 二'],
    ['タスクリスト', '- [ ] 一\n- [x] 二\n', '- [ ] 一\n- [x] 二'],
  ])('%s の 2 項目は記号つき、1 項目の中だけなら記号なし', (_name, markdown, expected) => {
    const editor = editorOf(markdown);
    selectText(editor, '一', '二');
    expect(copiedText(editor)).toBe(expected);
    selectText(editor, '二');
    expect(copiedText(editor)).toBe('二');
  });

  it('コードブロックの中の部分は生の文字で、段落とまたげばフェンスつきになる', () => {
    const editor = editorOf('前\n\n```js\nconst *a* = b_c;\n```\n');
    selectText(editor, '*a*', 'b_c');
    expect(copiedText(editor)).toBe('*a* = b_c');
    selectText(editor, '前', 'b_c;');
    expect(copiedText(editor)).toBe('前\n\n```js\nconst *a* = b_c;\n```');
  });

  it('ソースのブロックの中の部分は生の文字になる', () => {
    const editor = editorOf({
      type: 'doc',
      content: [{ type: 'rawBlock', content: [{ type: 'text', text: '<div>*x* _y_</div>' }] }],
    });
    selectText(editor, '*x*', '_y_');
    expect(copiedText(editor)).toBe('*x* _y_');
  });

  describe('メンション', () => {
    const ID = '01234567-89ab-cdef-0123-456789abcdef';

    it('名前の表があれば `@今の名` にする', () => {
      const mentions = createMentionSource();
      mentions.set({ [ID]: { status: 'member', name: 'yupix' } }, ID);
      const editor = editorOf(`前 <@${ID}> さん\n`, { mentions });
      editor.commands.selectAll();
      expect(copiedText(editor)).toBe('前 @yupix さん');
    });

    it('名前が引けなければ「不明な利用者」にし、ID は出さない', () => {
      const editor = editorOf(`<@${ID}> さん\n`);
      editor.commands.selectAll();
      expect(copiedText(editor)).toBe('@（不明な利用者） さん');
      expect(copiedText(editor)).not.toContain('<@');
    });
  });

  it('埋め込みを選ぶと `<URL>` になる', () => {
    const editor = editorOf('<https://youtu.be/dQw4w9WgXcQ>\n');
    editor.view.dispatch(editor.state.tr.setSelection(NodeSelection.create(editor.state.doc, 0)));
    expect(copiedText(editor)).toBe('<https://youtu.be/dQw4w9WgXcQ>');
  });

  it('タスクの参照（TASK-58）はそのまま載せる', () => {
    const editor = editorOf('TASK-58 を見る\n');
    selectText(editor, 'TASK-58', 'を見る');
    expect(copiedText(editor)).toBe('TASK-58 を見る');
  });

  it('文書の全体は文書の Markdown と同じになる', () => {
    const markdown =
      '# 題\n\n- 一\n- 二\n\n> 引用\n\n```ts\nx\n```\n\n| a | b |\n| - | - |\n| c | d |\n';
    const editor = editorOf(markdown);
    pressSelectAll(editor);
    expect(editor.state.selection).toBeInstanceOf(AllSelection);
    expect(copiedText(editor)).toBe(docToMarkdown(editor.getJSON()).replace(/\n+$/, ''));
  });

  it('空の段落だけでも例外を出さず空になる', () => {
    const editor = editorOf('');
    editor.commands.selectAll();
    expect(copiedText(editor)).toBe('');
    editor.view.dispatch(editor.state.tr.setSelection(TextSelection.create(editor.state.doc, 1)));
    expect(copiedText(editor)).toBe('');
  });
});
