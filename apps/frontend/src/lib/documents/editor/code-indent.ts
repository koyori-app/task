/**
 * コードブロックの中のインデント操作（Tab / Shift+Tab / Enter / Backspace）。
 * インデントは空白 2 文字を 1 段とする。どれもコードブロックの中でだけ働き、外では何もしない。
 */
import type { Editor } from '@tiptap/core';
import { TextSelection, type EditorState, type Transaction } from '@tiptap/pm/state';

export const INDENT = '  ';
const OPENERS: Record<string, string> = { '{': '}', '[': ']', '(': ')' };

type Block = { start: number; text: string; from: number; to: number };

/** 選択がひとつのコードブロックに収まっていれば、その本文と選択の位置（本文の中の文字の位置）を返す */
function codeBlockAt(state: EditorState, name: string): Block | null {
  const { $from, $to } = state.selection;
  if ($from.parent.type.name !== name || !$from.sameParent($to)) return null;
  const start = $from.start();
  return { start, text: $from.parent.textContent, from: $from.pos - start, to: $to.pos - start };
}

const lineStartOf = (text: string, offset: number) => text.lastIndexOf('\n', offset - 1) + 1;

/** 選択にかかる行の頭。選択が次の行の頭で終わるなら、その行は含めない */
function lineStarts({ text, from, to }: Block): number[] {
  const end = to > from && text[to - 1] === '\n' ? to - 1 : to;
  const starts = [lineStartOf(text, from)];
  for (let i = text.indexOf('\n', from); i !== -1 && i < end; i = text.indexOf('\n', i + 1)) {
    starts.push(i + 1);
  }
  return starts;
}

const leadingSpaces = (text: string, lineStart: number) =>
  /^ */.exec(text.slice(lineStart))![0].length;

function run(editor: Editor, name: string, edit: (tr: Transaction, block: Block) => boolean) {
  const block = codeBlockAt(editor.state, name);
  if (!block) return false;
  return editor.commands.command(({ tr }) => edit(tr, block));
}

export function indent(editor: Editor, name: string): boolean {
  return run(editor, name, (tr, block) => {
    if (block.from === block.to) {
      const column = block.from - lineStartOf(block.text, block.from);
      tr.insertText(' '.repeat(INDENT.length - (column % INDENT.length)));
      return true;
    }
    for (const lineStart of lineStarts(block).reverse()) {
      tr.insert(block.start + lineStart, tr.doc.type.schema.text(INDENT));
    }
    return true;
  });
}

export function outdent(editor: Editor, name: string): boolean {
  return run(editor, name, (tr, block) => {
    for (const lineStart of lineStarts(block).reverse()) {
      const remove = Math.min(leadingSpaces(block.text, lineStart), INDENT.length);
      if (remove > 0) tr.delete(block.start + lineStart, block.start + lineStart + remove);
    }
    return true;
  });
}

/** 改行して今の行のインデントを引き継ぐ。開き括弧や `:` の後は 1 段深くする */
export function newlineAndIndent(editor: Editor, name: string): boolean {
  return run(editor, name, (tr, block) => {
    const lineStart = lineStartOf(block.text, block.from);
    const base = ' '.repeat(Math.min(leadingSpaces(block.text, lineStart), block.from - lineStart));
    const before = block.text.slice(lineStart, block.from).trimEnd().at(-1) ?? '';
    const after = block.text[block.to] ?? '';
    const deeper = before in OPENERS || before === ':' ? base + INDENT : base;
    tr.insertText(`\n${deeper}`);
    // `{|}` の間なら閉じ括弧を次の行へ送り、カーソルは中の行に残す
    if (before in OPENERS && OPENERS[before] === after) {
      const caret = tr.selection.from;
      tr.insertText(`\n${base}`);
      tr.setSelection(TextSelection.create(tr.doc, caret));
    }
    return true;
  });
}

/** 行頭の空白の中なら、1 段分まとめて消す */
export function deleteIndent(editor: Editor, name: string): boolean {
  const block = codeBlockAt(editor.state, name);
  if (!block || block.from !== block.to) return false;
  const lineStart = lineStartOf(block.text, block.from);
  const column = block.from - lineStart;
  if (column === 0 || leadingSpaces(block.text, lineStart) < column) return false;
  const remove = column % INDENT.length || INDENT.length;
  return editor.commands.deleteRange({
    from: block.start + block.from - remove,
    to: block.start + block.from,
  });
}
