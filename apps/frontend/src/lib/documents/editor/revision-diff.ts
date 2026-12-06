/**
 * 変更履歴の差分。2 つの版の文書を文字の単位で比べ（prosemirror-changeset）、新しい版の
 * 上に足した字を緑、消した字を赤の挿し込みで出す。文書は変えない。
 */
import { Extension } from '@tiptap/core';
import { DOMSerializer, type Node as PMNode, type Slice } from '@tiptap/pm/model';
import { Plugin, PluginKey } from '@tiptap/pm/state';
import { ReplaceStep } from '@tiptap/pm/transform';
import { Decoration, DecorationSet } from '@tiptap/pm/view';
import { ChangeSet } from 'prosemirror-changeset';

export type DocDiff = {
  /** 新しい版で足した範囲 */
  added: { from: number; to: number }[];
  /** 消した中身と、新しい版のどこにあったか */
  removed: { pos: number; slice: Slice }[];
};

export function diffDocs(prev: PMNode, next: PMNode): DocDiff {
  const step = new ReplaceStep(0, prev.content.size, next.slice(0));
  // 文書全体を置き換える 1 手を足すと、changeset が中身を比べて最小の変化に分ける。
  // simplifyChanges は語の単位に広げるが、空白で語を区切らない日本語では文ごと広がるので使わない
  const { changes } = ChangeSet.create(prev).addSteps(next, [step.getMap()], null);
  return {
    added: changes.filter((c) => c.toB > c.fromB).map((c) => ({ from: c.fromB, to: c.toB })),
    removed: changes
      .filter((c) => c.toA > c.fromA)
      .map((c) => ({ pos: c.fromB, slice: prev.slice(c.fromA, c.toA) })),
  };
}

function removedElement(slice: Slice, serializer: DOMSerializer): HTMLElement {
  const inline = slice.content.firstChild?.isInline ?? true;
  // ブロックの途中で切れた範囲は、空の見出しや段落にならないよう字だけを出す
  const whole = !inline && slice.openStart === 0 && slice.openEnd === 0;
  const element = document.createElement(whole ? 'div' : 'span');
  element.className = 'doc-diff-removed';
  element.contentEditable = 'false';
  if (whole) {
    element.append(serializer.serializeFragment(slice.content));
    for (const empty of element.querySelectorAll('h1, h2, h3, h4, h5, h6')) {
      if (!empty.textContent?.trim()) empty.remove();
    }
  } else {
    element.textContent = slice.content.textBetween(0, slice.content.size, ' ');
  }
  return element;
}

const diffKey = new PluginKey<DecorationSet>('revisionDiff');

function diffDecorations(prev: PMNode | null, next: PMNode): DecorationSet {
  if (!prev) return DecorationSet.empty;
  const diff = diffDocs(prev, next);
  const serializer = DOMSerializer.fromSchema(next.type.schema);
  const decorations: Decoration[] = [];
  for (const { from, to } of diff.added) {
    decorations.push(Decoration.inline(from, to, { class: 'doc-diff-added' }));
    // 中身の無いブロック（区切り線・空の段落）は inline の装飾が掛からないのでノードにも付ける
    next.nodesBetween(from, to, (node, pos) => {
      if (pos >= from && pos + node.nodeSize <= to && node.isBlock) {
        decorations.push(Decoration.node(pos, pos + node.nodeSize, { class: 'doc-diff-added' }));
        return false;
      }
      return true;
    });
  }
  for (const [index, { pos, slice }] of diff.removed.entries()) {
    decorations.push(
      Decoration.widget(pos, () => removedElement(slice, serializer), {
        side: -1,
        key: `removed:${index}:${pos}`,
        ignoreSelection: true,
      }),
    );
  }
  return DecorationSet.create(next, decorations);
}

/** 編集できないエディタに重ねる差分。`previous` が無ければ何も出さない（最初の版） */
export const RevisionDiff = Extension.create<{ previous: PMNode | null }>({
  name: 'revisionDiff',
  addOptions: () => ({ previous: null }),
  addProseMirrorPlugins() {
    const previous = this.options.previous;
    return [
      new Plugin<DecorationSet>({
        key: diffKey,
        state: {
          init: (_, state) => diffDecorations(previous, state.doc),
          apply: (tr, set) => (tr.docChanged ? diffDecorations(previous, tr.doc) : set),
        },
        props: { decorations: (state) => diffKey.getState(state) },
      }),
    ];
  },
});
