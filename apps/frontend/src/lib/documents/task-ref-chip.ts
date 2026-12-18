/**
 * ドキュメントのタスク参照（`TASK-58`）に、関連タスクの状態の色と題の札を付ける。
 * 閲覧は描画済みの `a.kfm-task-ref` へ、エディタは装飾で付ける（文書の文字は変えない）。
 */
import { Extension } from '@tiptap/core';
import type { Node as PMNode } from '@tiptap/pm/model';
import { Plugin, PluginKey } from '@tiptap/pm/state';
import { Decoration, DecorationSet, type EditorView } from '@tiptap/pm/view';
import { navigate } from 'vike/client/router';
import type { components } from '@/generated/api';
import { TASK_REF_RE } from '@/lib/remark-kfm-task-ref';

export type DriveFileTaskLink = components['schemas']['DriveFileTaskLink'];

const CHIP_CLASS = 'doc-task-chip';
/**
 * エディタの参照のリンク。ホバーカードの `a.kfm-task-ref` とは別の class にする。
 * カードは開くときに引き金へ `aria-details` を付けるが、本文の中の要素を書き換えると
 * ProseMirror が段落を描き直して引き金が外れ、カードが開かない。カードには本文に重ねた
 * 代わりのリンク（`TaskRefHoverProxy`）を渡す
 */
export const EDITOR_TASK_REF_CLASS = 'doc-task-ref';
const SKIP_NODES = new Set(['codeBlock', 'rawBlock']);
const SKIP_MARKS = new Set(['code', 'link']);

export function taskChipElement(task: DriveFileTaskLink): HTMLElement {
  const chip = document.createElement('span');
  chip.className = CHIP_CLASS;
  const dot = document.createElement('span');
  dot.className = `${CHIP_CLASS}__dot`;
  dot.setAttribute('aria-hidden', 'true');
  dot.style.backgroundColor = task.status.color;
  const title = document.createElement('span');
  title.className = `${CHIP_CLASS}__title`;
  title.textContent = task.title;
  chip.append(dot, title);
  return chip;
}

function bySeqKey(tasks: readonly DriveFileTaskLink[]): Map<string, DriveFileTaskLink> {
  return new Map(tasks.map((task) => [task.seq_key, task]));
}

/** 閲覧用。呼ぶたびに前回の札を外してから付け直す */
export function decorateTaskRefs(root: Element, tasks: readonly DriveFileTaskLink[]): void {
  for (const chip of root.querySelectorAll(`.${CHIP_CLASS}`)) chip.remove();
  const tasksByKey = bySeqKey(tasks);
  for (const link of root.querySelectorAll('a.kfm-task-ref')) {
    const task = tasksByKey.get(link.textContent?.trim() ?? '');
    if (task) link.after(taskChipElement(task));
  }
}

export type TaskRefOptions = {
  tenant: string;
  /** 関連タスク。変わったら `refreshTaskRefs` で装飾を作り直す */
  tasks: () => readonly DriveFileTaskLink[];
};

const taskRefKey = new PluginKey<DecorationSet>('taskRefDecorations');

function buildDecorations(doc: PMNode, options: TaskRefOptions): DecorationSet {
  const tasksByKey = bySeqKey(options.tasks());
  const decorations: Decoration[] = [];
  doc.descendants((node, pos) => {
    if (SKIP_NODES.has(node.type.name)) return false;
    if (!node.isText || node.marks.some((mark) => SKIP_MARKS.has(mark.type.name))) return true;
    for (const match of (node.text ?? '').matchAll(TASK_REF_RE)) {
      const [ref, key] = match;
      const from = pos + match.index;
      const to = from + ref.length;
      decorations.push(
        Decoration.inline(from, to, {
          nodeName: 'a',
          class: EDITOR_TASK_REF_CLASS,
          href: `/${options.tenant}/projects/${key}/tasks/${ref}`,
        }),
      );
      const task = tasksByKey.get(ref);
      if (task) {
        decorations.push(
          Decoration.widget(to, () => taskChipElement(task), {
            side: 1,
            ignoreSelection: true,
            key: `task-chip:${ref}:${task.title}:${task.status.color}`,
          }),
        );
      }
    }
    return false;
  });
  return DecorationSet.create(doc, decorations);
}

export const TaskRefDecorations = Extension.create<TaskRefOptions>({
  name: 'taskRefDecorations',
  addOptions: () => ({ tenant: '', tasks: () => [] }),
  addProseMirrorPlugins() {
    const options = this.options;
    return [
      new Plugin<DecorationSet>({
        key: taskRefKey,
        state: {
          init: (_, state) => buildDecorations(state.doc, options),
          apply: (tr, set) =>
            tr.docChanged || tr.getMeta(taskRefKey) ? buildDecorations(tr.doc, options) : set,
        },
        props: {
          decorations: (state) => taskRefKey.getState(state),
          // 参照はリンクとして開く。修飾キーつきは新しいタブ（ブラウザのリンクと同じ）
          handleClick: (_view, _pos, event) => {
            const href = linkOf(event.target)?.getAttribute('href');
            if (!href || event.button !== 0) return false;
            if (event.metaKey || event.ctrlKey || event.shiftKey) {
              window.open(href, '_blank', 'noopener');
            } else {
              void navigate(href);
            }
            return true;
          },
        },
        view: hoverProxy,
      }),
    ];
  },
});

const linkOf = (target: EventTarget | null) =>
  target instanceof Element ? target.closest(`a.${EDITOR_TASK_REF_CLASS}`) : null;

/**
 * 本文の参照にマウスが乗ったら、本文に重ねた層の同じ位置へ `a.kfm-task-ref` を置き、
 * そこへ pointerover / pointerout を送り直す。ホバーカードはこの代わりの要素を引き金にする。
 * 代わりの要素はクリックを通す（pointer-events: none）ので、本文の編集は妨げない
 */
function hoverProxy(view: EditorView) {
  const host = view.dom.parentElement;
  const proxy = document.createElement('a');
  proxy.className = 'kfm-task-ref doc-task-ref-proxy';
  proxy.tabIndex = -1;
  proxy.setAttribute('aria-hidden', 'true');
  host?.append(proxy);
  let current: Element | null = null;

  const send = (type: 'pointerover' | 'pointerout', event: PointerEvent) =>
    proxy.dispatchEvent(
      new PointerEvent(type, {
        bubbles: true,
        pointerType: event.pointerType,
        relatedTarget: event.relatedTarget,
      }),
    );
  const onOver = (event: PointerEvent) => {
    const link = linkOf(event.target);
    if (!link || link === current || !host) return;
    current = link;
    const base = host.getBoundingClientRect();
    const rect = link.getClientRects()[0] ?? link.getBoundingClientRect();
    Object.assign(proxy.style, {
      left: `${rect.left - base.left}px`,
      top: `${rect.top - base.top}px`,
      width: `${rect.width}px`,
      height: `${rect.height}px`,
    });
    proxy.setAttribute('href', link.getAttribute('href') ?? '');
    send('pointerover', event);
  };
  const onOut = (event: PointerEvent) => {
    const link = linkOf(event.target);
    if (!link || link !== current) return;
    if (event.relatedTarget instanceof Node && link.contains(event.relatedTarget)) return;
    current = null;
    send('pointerout', event);
  };
  view.dom.addEventListener('pointerover', onOver);
  view.dom.addEventListener('pointerout', onOut);
  return {
    destroy() {
      view.dom.removeEventListener('pointerover', onOver);
      view.dom.removeEventListener('pointerout', onOut);
      proxy.remove();
    },
  };
}

export function refreshTaskRefs(view: EditorView): void {
  view.dispatch(view.state.tr.setMeta(taskRefKey, true).setMeta('addToHistory', false));
}
