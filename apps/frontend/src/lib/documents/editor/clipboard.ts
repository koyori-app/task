/**
 * 表の全体の選択（Ctrl+A / ⌘+A）と、コピー・切り取りの文字（text/plain）を Markdown にする拡張。
 * text/html は ProseMirror の既定のまま（エディタの中へ貼ると書式つきで入る）。
 */
import { type Editor, Extension } from '@tiptap/core';
import { Fragment, type Node as PMNode, type Slice } from '@tiptap/pm/model';
import { Plugin, PluginKey } from '@tiptap/pm/state';
import { CellSelection, TableMap, findTable } from '@tiptap/pm/tables';
import { docToMarkdown } from './markdown';

/** 表の中なら、その表の全セルを選ぶ。既に全セルを選んでいれば false（文書の全体の選択に任せる） */
export function selectTable(editor: Editor): boolean {
  const { selection } = editor.state;
  const table = findTable(selection.$from);
  if (!table) return false;
  if (
    selection instanceof CellSelection &&
    selection.isColSelection() &&
    selection.isRowSelection()
  )
    return false;
  const { map } = TableMap.get(table.node);
  return editor.commands.setCellSelection({
    anchorCell: table.start + map[0]!,
    headCell: table.start + map[map.length - 1]!,
  });
}

/** メンションを `@今の名`（NodeView の renderText）の文字にする */
function mentionsToText(fragment: Fragment): Fragment {
  const nodes: PMNode[] = [];
  fragment.forEach((node, _offset, index) => {
    if (node.type.name === 'mention') {
      const text: unknown = node.type.spec.toText?.({ node, pos: 0, parent: null, index });
      if (typeof text === 'string' && text) {
        nodes.push(node.type.schema.text(text, node.marks));
        return;
      }
    }
    nodes.push(node.childCount ? node.copy(mentionsToText(node.content)) : node);
  });
  return Fragment.from(nodes);
}

/**
 * 選んだ範囲の Markdown。1 つのブロックの中だけを選んだときは行頭の記号を付けず、
 * コードの中だけなら生の文字にする。変換できない形は空文字（既定の文字の取り出しに任せる）
 */
export function sliceToMarkdown(slice: Slice): string {
  let content = mentionsToText(slice.content);
  let { openStart, openEnd } = slice;
  let parent: PMNode | null = null;
  // 両端が開いた入れ物 1 つなら中へ降りる（表・リスト・段落の中だけの選択）
  while (openStart > 0 && openEnd > 0 && content.childCount === 1) {
    parent = content.firstChild!;
    content = parent.content;
    openStart -= 1;
    openEnd -= 1;
  }
  const first = content.firstChild;
  if (!first) return '';
  if (parent?.type.spec.code) return content.textBetween(0, content.size);

  const { nodes } = first.type.schema;
  const name = first.type.name;
  let blocks: Fragment;
  if (first.isInline) blocks = Fragment.from(nodes.paragraph!.create(null, content));
  else if (name === 'listItem' || name === 'taskItem') {
    if (!parent) return '';
    blocks = Fragment.from(parent.copy(content));
  } else if (name === 'tableCell' || name === 'tableHeader') {
    blocks =
      content.childCount === 1
        ? first.content
        : Fragment.from(nodes.table!.create(null, nodes.tableRow!.create(null, content)));
  } else if (name === 'tableRow') blocks = Fragment.from(nodes.table!.create(null, content));
  else if (first.isBlock) blocks = content;
  else return '';

  return docToMarkdown({ type: 'doc', content: blocks.toJSON() }).replace(/\n+$/, '');
}

/** 表の中の Ctrl+A / ⌘+A は、まずその表を選ぶ。2 回目は core の selectAll（文書の全体）へ */
export const TableSelectAll = Extension.create({
  name: 'tableSelectAll',
  addKeyboardShortcuts: () => ({ 'Mod-a': ({ editor }) => selectTable(editor) }),
});

/** コピー・切り取りの text/plain を Markdown にする */
export const MarkdownClipboard = Extension.create({
  name: 'markdownClipboard',
  addProseMirrorPlugins: () => [
    new Plugin({
      key: new PluginKey('markdownClipboard'),
      props: { clipboardTextSerializer: (slice) => sliceToMarkdown(slice) },
    }),
  ],
});
