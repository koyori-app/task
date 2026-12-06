import { Editor } from '@tiptap/core';
import { afterEach, describe, expect, it } from 'vitest';

import { docToMarkdown, markdownToDoc } from '../markdown';
import { editorExtensions } from '../node-views';

const editors: Editor[] = [];
afterEach(() => {
  for (const editor of editors.splice(0)) editor.destroy();
});

/** `|` をカーソル、`[` `]` を選択の両端としてコードブロックを作る */
function codeEditor(source: string) {
  const text = source.replace(/[|[\]]/g, '');
  const editor = new Editor({
    element: document.createElement('div'),
    extensions: editorExtensions({}),
    content: markdownToDoc(`\`\`\`js\n${text}\n\`\`\`\n`),
  });
  editors.push(editor);
  const caret = source.indexOf('|');
  // コードブロックの本文は位置 1 から始まる
  if (caret >= 0) editor.commands.setTextSelection(1 + caret);
  else editor.commands.setTextSelection({ from: 1 + source.indexOf('['), to: source.indexOf(']') });
  return editor;
}

function press(editor: Editor, key: string, shiftKey = false) {
  editor.view.dom.dispatchEvent(
    new KeyboardEvent('keydown', { key, shiftKey, bubbles: true, cancelable: true }),
  );
}

/** 本文の中にカーソルを `|` で書き戻す */
function show(editor: Editor) {
  const { from, to } = editor.state.selection;
  const code = editor.state.doc.firstChild!.textContent;
  return from === to
    ? `${code.slice(0, from - 1)}|${code.slice(from - 1)}`
    : `${code.slice(0, from - 1)}[${code.slice(from - 1, to - 1)}]${code.slice(to - 1)}`;
}

describe('コードブロックのインデント', () => {
  it('Tab は次の 2 文字の位置まで空白を入れ、コードブロックから抜けない', () => {
    const editor = codeEditor('a|b');
    press(editor, 'Tab');
    expect(show(editor)).toBe('a |b');
    press(editor, 'Tab');
    expect(show(editor)).toBe('a   |b');
    expect(editor.state.doc.firstChild!.type.name).toBe('codeBlock');
  });

  it('複数行を選んで Tab / Shift+Tab すると、選択にかかる行をまとめて動かす', () => {
    const editor = codeEditor('x[a\n  b\nc]\nd');
    press(editor, 'Tab');
    expect(editor.state.doc.firstChild!.textContent).toBe('  xa\n    b\n  c\nd');
    press(editor, 'Tab', true);
    press(editor, 'Tab', true);
    expect(editor.state.doc.firstChild!.textContent).toBe('xa\nb\nc\nd');
  });

  it('選択が次の行の頭で終わるなら、その行は動かさない', () => {
    const editor = codeEditor('[a\n]b');
    press(editor, 'Tab');
    expect(editor.state.doc.firstChild!.textContent).toBe('  a\nb');
  });

  it('Shift+Tab は空白が 1 文字でも消し、空白が無い行はそのまま', () => {
    const editor = codeEditor(' a|');
    press(editor, 'Tab', true);
    expect(show(editor)).toBe('a|');
    press(editor, 'Tab', true);
    expect(show(editor)).toBe('a|');
  });

  it('Enter は今の行のインデントを引き継ぐ', () => {
    const editor = codeEditor('    foo();|');
    press(editor, 'Enter');
    expect(show(editor)).toBe('    foo();\n    |');
  });

  it('開き括弧や : の後の Enter は 1 段深くする', () => {
    const editor = codeEditor('  if (x) {|');
    press(editor, 'Enter');
    expect(show(editor)).toBe('  if (x) {\n    |');
    const python = codeEditor('def f():|');
    press(python, 'Enter');
    expect(show(python)).toBe('def f():\n  |');
  });

  it('{|} の間の Enter は閉じ括弧を次の行へ送る', () => {
    const editor = codeEditor('  f({|})');
    press(editor, 'Enter');
    expect(show(editor)).toBe('  f({\n    |\n  })');
  });

  it('Backspace は行頭の空白の中なら 1 段分消し、文字の後なら 1 文字だけ消す', () => {
    const editor = codeEditor('    |a');
    press(editor, 'Backspace');
    expect(show(editor)).toBe('  |a');
    const odd = codeEditor('   |a');
    press(odd, 'Backspace');
    expect(show(odd)).toBe('  |a');
    const word = codeEditor('  ab|');
    press(word, 'Backspace');
    // 自前の処理は動かない（既定の 1 文字削除に任せる）
    expect(word.state.doc.firstChild!.textContent).toBe('  ab');
  });

  it('コードブロックの外では Tab を横取りしない', () => {
    const editor = new Editor({
      element: document.createElement('div'),
      extensions: editorExtensions({}),
      content: markdownToDoc('本文\n'),
    });
    editors.push(editor);
    editor.commands.setTextSelection(2);
    press(editor, 'Tab');
    expect(docToMarkdown(editor.getJSON())).toBe('本文\n');
  });
});
