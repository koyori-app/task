/**
 * 他の人のマウスポインター。自分のマウスの下の文字の位置を Y の相対位置で awareness の
 * `pointer` に入れ、他の人のものを矢印と名前のウィジェットで出す。文書は変えない。
 */
import { Extension } from '@tiptap/core';
import { Plugin, PluginKey, type EditorState } from '@tiptap/pm/state';
import { Decoration, DecorationSet } from '@tiptap/pm/view';
import {
  absolutePositionToRelativePosition,
  relativePositionToAbsolutePosition,
  ySyncPluginKey,
} from '@tiptap/y-tiptap';
import type { Awareness } from 'y-protocols/awareness';
import * as Y from 'yjs';

export const POINTER_FIELD = 'pointer';
const SEND_INTERVAL_MS = 100;

type RemoteUser = { name?: unknown; color?: unknown };

const pointerKey = new PluginKey<DecorationSet>('remotePointers');

function syncState(state: EditorState) {
  const sync = ySyncPluginKey.getState(state);
  if (!sync?.doc || !sync.type || sync.binding?.mapping.size === 0) return null;
  return sync as typeof sync & { doc: Y.Doc; type: Y.XmlFragment };
}

function pointerElement(user: RemoteUser): HTMLElement {
  const element = document.createElement('span');
  element.className = 'doc-remote-pointer';
  element.setAttribute('aria-hidden', 'true');
  element.style.pointerEvents = 'none';
  if (typeof user.color === 'string') element.style.setProperty('--pointer-color', user.color);
  const label = document.createElement('span');
  label.className = 'doc-remote-pointer__name';
  label.textContent = typeof user.name === 'string' ? user.name : '';
  element.append(label);
  return element;
}

function buildDecorations(state: EditorState, awareness: Awareness): DecorationSet {
  const sync = syncState(state);
  if (!sync) return DecorationSet.empty;
  const decorations: Decoration[] = [];
  const max = state.doc.content.size;
  awareness.getStates().forEach((remote, clientId) => {
    if (clientId === awareness.clientID || !remote?.[POINTER_FIELD]) return;
    const pos = relativePositionToAbsolutePosition(
      sync.doc,
      sync.type,
      Y.createRelativePositionFromJSON(remote[POINTER_FIELD]),
      sync.binding.mapping,
    );
    if (pos === null) return;
    const user: RemoteUser = remote.user ?? {};
    decorations.push(
      Decoration.widget(Math.min(pos, max), () => pointerElement(user), {
        key: `pointer:${clientId}:${String(user.name)}:${String(user.color)}`,
        side: 20,
        ignoreSelection: true,
      }),
    );
  });
  return DecorationSet.create(state.doc, decorations);
}

export const RemotePointers = Extension.create<{ awareness: Awareness | null }>({
  name: 'remotePointers',
  addOptions: () => ({ awareness: null }),
  addProseMirrorPlugins() {
    const awareness = this.options.awareness;
    if (!awareness) return [];
    return [
      new Plugin<DecorationSet>({
        key: pointerKey,
        state: {
          init: (_, state) => buildDecorations(state, awareness),
          apply: (tr, set, _old, state) =>
            tr.docChanged || tr.getMeta(pointerKey) || tr.getMeta(ySyncPluginKey)
              ? buildDecorations(state, awareness)
              : set.map(tr.mapping, tr.doc),
        },
        props: { decorations: (state) => pointerKey.getState(state) },
        view: (view) => {
          const refresh = ({ added, updated, removed }: Record<string, number[]>) => {
            const others = [...added!, ...updated!, ...removed!].some(
              (id) => id !== awareness.clientID,
            );
            if (others && !view.isDestroyed) view.dispatch(view.state.tr.setMeta(pointerKey, true));
          };
          let last = 0;
          let pending: ReturnType<typeof setTimeout> | undefined;
          let latest: { x: number; y: number } | null = null;
          const send = () => {
            pending = undefined;
            last = performance.now();
            const sync = syncState(view.state);
            const hit = latest && view.posAtCoords({ left: latest.x, top: latest.y });
            const pointer =
              sync && hit
                ? Y.relativePositionToJSON(
                    absolutePositionToRelativePosition(hit.pos, sync.type, sync.binding.mapping),
                  )
                : null;
            awareness.setLocalStateField(POINTER_FIELD, pointer);
          };
          const onMove = (event: MouseEvent) => {
            latest = { x: event.clientX, y: event.clientY };
            if (pending) return;
            pending = setTimeout(send, Math.max(0, last + SEND_INTERVAL_MS - performance.now()));
          };
          const onLeave = () => {
            clearTimeout(pending);
            pending = undefined;
            latest = null;
            awareness.setLocalStateField(POINTER_FIELD, null);
          };
          awareness.on('change', refresh);
          view.dom.addEventListener('mousemove', onMove);
          view.dom.addEventListener('mouseleave', onLeave);
          return {
            destroy: () => {
              clearTimeout(pending);
              awareness.off('change', refresh);
              view.dom.removeEventListener('mousemove', onMove);
              view.dom.removeEventListener('mouseleave', onLeave);
            },
          };
        },
      }),
    ];
  },
});
