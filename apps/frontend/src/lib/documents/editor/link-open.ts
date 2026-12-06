/**
 * 編集中の本文のリンクを開く。普通のクリックはカーソルを置くだけにし、
 * Ctrl/⌘+クリックと中クリックで新しいタブに開く（外部のサイトは確認を挟む）
 */
import { Extension } from '@tiptap/core';
import { Plugin, PluginKey } from '@tiptap/pm/state';
import type { EditorView } from '@tiptap/pm/view';

import { openLink } from '@/composables/useExternalLinkGuard';
import { EDITOR_TASK_REF_CLASS } from '@/lib/documents/task-ref-chip';

/** 編集できる本文のリンクの href。タスク参照は TaskRefDecorations が開く */
function editableLinkHref(view: EditorView, event: MouseEvent): string | null {
  if (!view.editable || !(event.target instanceof Element)) return null;
  const anchor = event.target.closest<HTMLElement>('a[href]');
  if (
    !anchor ||
    !view.dom.contains(anchor) ||
    anchor.classList.contains(EDITOR_TASK_REF_CLASS) ||
    !anchor.isContentEditable
  ) {
    return null;
  }
  return anchor.getAttribute('href');
}

export const LinkOpen = Extension.create({
  name: 'linkOpen',
  addProseMirrorPlugins() {
    return [
      new Plugin({
        key: new PluginKey('linkOpen'),
        props: {
          // true を返して、ProseMirror の既定（Ctrl+クリックでノードの選択）を止める
          handleClick: (view, _pos, event) => {
            if (event.button !== 0 || !(event.metaKey || event.ctrlKey)) return false;
            const href = editableLinkHref(view, event);
            if (href === null) return false;
            openLink(href);
            return true;
          },
          handleDOMEvents: {
            auxclick: (view, event) => {
              if (event.button !== 1) return false;
              const href = editableLinkHref(view, event);
              if (href === null) return false;
              event.preventDefault();
              openLink(href);
              return true;
            },
          },
        },
      }),
    ];
  },
});
