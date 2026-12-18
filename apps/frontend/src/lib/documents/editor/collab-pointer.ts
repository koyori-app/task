/**
 * 他の人のマウスポインター。自分のマウスの下の文字の位置（Y の相対位置）と、その文字からの
 * ずれ（px）を awareness の `pointer` に入れ、他の人のものを本文に重ねた層へ矢印と名前で出す。
 * 本文の DOM には何も差し込まないので、ポインターが動いても行はずれない。文書も変えない。
 */
import { Extension } from '@tiptap/core';
import { Plugin, PluginKey, type EditorState } from '@tiptap/pm/state';
import type { EditorView } from '@tiptap/pm/view';
import {
  absolutePositionToRelativePosition,
  relativePositionToAbsolutePosition,
  ySyncPluginKey,
} from '@tiptap/y-tiptap';
import type { Awareness } from 'y-protocols/awareness';
import * as Y from 'yjs';

export const POINTER_FIELD = 'pointer';
const SEND_INTERVAL_MS = 250;
/** 相手の画面幅の違いで遠くへ飛ばないよう、文字からのずれをこの範囲に収める */
const MAX_OFFSET_PX = 400;
/** 相手が送る色。url() などを CSS に入れないよう、色の書き方だけを通す */
const SAFE_COLOR = /^(#[0-9a-f]{3,8}|(rgb|hsl|oklch)a?\([\d\s.,%/-]+\))$/i;

type RemoteUser = { name?: unknown; color?: unknown };
type PointerState = { pos: unknown; dx: number; dy: number };

const pointerKey = new PluginKey('remotePointers');
const ARROW_SVG =
  '<svg width="16" height="20" viewBox="0 0 16 20" aria-hidden="true"><path d="M1 1v15.5l4.2-4 2.9 6.6 2.6-1.1-2.9-6.5H14z" fill="currentColor" stroke="#fff" stroke-width="1.2" stroke-linejoin="round"/></svg>';

function syncState(state: EditorState) {
  const sync = ySyncPluginKey.getState(state);
  if (!sync?.doc || !sync.type || sync.binding?.mapping.size === 0) return null;
  return sync as typeof sync & { doc: Y.Doc; type: Y.XmlFragment };
}

const offset = (value: unknown) =>
  typeof value === 'number' && Number.isFinite(value)
    ? Math.max(-MAX_OFFSET_PX, Math.min(MAX_OFFSET_PX, value))
    : 0;

function pointerElement(): HTMLElement {
  const element = document.createElement('div');
  element.className = 'doc-remote-pointer';
  element.setAttribute('aria-hidden', 'true');
  element.innerHTML = ARROW_SVG;
  const label = document.createElement('span');
  label.className = 'doc-remote-pointer__name';
  element.append(label);
  return element;
}

function updateElement(element: HTMLElement, user: RemoteUser, x: number, y: number) {
  // 色でない値（url() など）は捨て、既定の色に戻す
  const color = typeof user.color === 'string' && SAFE_COLOR.test(user.color) ? user.color : '';
  if (color) element.style.setProperty('--pointer-color', color);
  else element.style.removeProperty('--pointer-color');
  element.style.transform = `translate(${x}px, ${y}px)`;
  element.querySelector('.doc-remote-pointer__name')!.textContent =
    typeof user.name === 'string' ? user.name : '';
}

/** 本文の親に重ねた層へ、他の人のポインターを置き直す */
function createLayer(view: EditorView, awareness: Awareness) {
  const host = view.dom.parentElement;
  const layer = document.createElement('div');
  layer.className = 'doc-remote-pointers';
  host?.append(layer);
  const elements = new Map<number, HTMLElement>();

  const render = () => {
    const sync = syncState(view.state);
    const seen = new Set<number>();
    if (sync && host) {
      const base = layer.getBoundingClientRect();
      const max = view.state.doc.content.size;
      awareness.getStates().forEach((remote, clientId) => {
        const pointer = remote?.[POINTER_FIELD] as PointerState | null | undefined;
        if (clientId === awareness.clientID || !pointer?.pos) return;
        const pos = relativePositionToAbsolutePosition(
          sync.doc,
          sync.type,
          Y.createRelativePositionFromJSON(pointer.pos),
          sync.binding.mapping,
        );
        if (pos === null) return;
        let coords: { left: number; top: number };
        try {
          coords = view.coordsAtPos(Math.min(pos, max));
        } catch {
          return;
        }
        let x = coords.left - base.left + offset(pointer.dx);
        const y = coords.top - base.top + offset(pointer.dy);
        if (layer.clientWidth > 0) x = Math.max(0, Math.min(x, layer.clientWidth));
        let element = elements.get(clientId);
        if (!element) {
          element = pointerElement();
          elements.set(clientId, element);
          layer.append(element);
        }
        updateElement(element, remote.user ?? {}, x, y);
        seen.add(clientId);
      });
    }
    for (const [clientId, element] of elements) {
      if (seen.has(clientId)) continue;
      element.remove();
      elements.delete(clientId);
    }
  };

  return { layer, render };
}

export const RemotePointers = Extension.create<{ awareness: Awareness | null }>({
  name: 'remotePointers',
  addOptions: () => ({ awareness: null }),
  addProseMirrorPlugins() {
    const awareness = this.options.awareness;
    if (!awareness) return [];
    return [
      new Plugin({
        key: pointerKey,
        view: (view) => {
          const { layer, render } = createLayer(view, awareness);
          const refresh = ({ added, updated, removed }: Record<string, number[]>) => {
            const others = [...added!, ...updated!, ...removed!].some(
              (id) => id !== awareness.clientID,
            );
            if (others && !view.isDestroyed) render();
          };
          let last = 0;
          let pending: ReturnType<typeof setTimeout> | undefined;
          let latest: { x: number; y: number } | null = null;
          let sent = 'null';
          const send = () => {
            pending = undefined;
            last = performance.now();
            const sync = syncState(view.state);
            const hit = latest && view.posAtCoords({ left: latest.x, top: latest.y });
            let pointer: PointerState | null = null;
            if (sync && hit && latest) {
              const coords = view.coordsAtPos(hit.pos);
              pointer = {
                pos: Y.relativePositionToJSON(
                  absolutePositionToRelativePosition(hit.pos, sync.type, sync.binding.mapping),
                ),
                dx: Math.round(latest.x - coords.left),
                dy: Math.round(latest.y - coords.top),
              };
            }
            // 同じ位置なら送らない（setLocalStateField は変わらなくても送信を起こす）
            const key = JSON.stringify(pointer);
            if (key === sent) return;
            sent = key;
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
            sent = 'null';
            awareness.setLocalStateField(POINTER_FIELD, null);
          };
          awareness.on('change', refresh);
          window.addEventListener('resize', render);
          view.dom.addEventListener('mousemove', onMove);
          view.dom.addEventListener('mouseleave', onLeave);
          render();
          return {
            // 文書や表示が変わると文字の位置も動くので、そのたびに置き直す
            update: render,
            destroy: () => {
              clearTimeout(pending);
              awareness.off('change', refresh);
              window.removeEventListener('resize', render);
              view.dom.removeEventListener('mousemove', onMove);
              view.dom.removeEventListener('mouseleave', onLeave);
              layer.remove();
            },
          };
        },
      }),
    ];
  },
});
