import { Editor } from '@tiptap/core';
import { Collaboration } from '@tiptap/extension-collaboration';
import { absolutePositionToRelativePosition, ySyncPluginKey } from '@tiptap/y-tiptap';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { applyAwarenessUpdate, Awareness, encodeAwarenessUpdate } from 'y-protocols/awareness';
import * as Y from 'yjs';

import { COLLAB_FIELD, toInitialState } from '../codec';
import { POINTER_FIELD, RemotePointers } from '../collab-pointer';
import { documentExtensions } from '../schema';

const editors: Editor[] = [];
afterEach(() => {
  for (const editor of editors.splice(0)) editor.destroy();
});

function setup() {
  const doc = new Y.Doc();
  Y.applyUpdate(doc, toInitialState('一行目の段落\n\n二行目\n'));
  const awareness = new Awareness(doc);
  const host = document.createElement('div');
  const editor = new Editor({
    element: host,
    extensions: [
      ...documentExtensions(),
      Collaboration.configure({ document: doc, field: COLLAB_FIELD }),
      RemotePointers.configure({ awareness }),
    ],
  });
  editors.push(editor);
  const remote = new Awareness(new Y.Doc());
  const relay = () =>
    applyAwarenessUpdate(awareness, encodeAwarenessUpdate(remote, [remote.clientID]), 'remote');
  const pointerAt = (pos: number, dx = 0, dy = 0) => {
    const sync = ySyncPluginKey.getState(editor.state)!;
    return {
      pos: Y.relativePositionToJSON(
        absolutePositionToRelativePosition(pos, sync.type, sync.binding.mapping),
      ),
      dx,
      dy,
    };
  };
  return { editor, host, awareness, remote, relay, pointerAt };
}

const pointers = (host: HTMLElement) => [...host.querySelectorAll('.doc-remote-pointer')];

describe('RemotePointers', () => {
  it('他の人の pointer で矢印と名前が本文の外の層に出て、null で消える', () => {
    const { editor, host, remote, relay, pointerAt } = setup();
    const before = editor.view.dom.innerHTML;
    remote.setLocalState({
      user: { name: '<b>花子</b>', color: '#ef4444' },
      [POINTER_FIELD]: pointerAt(3, 5, 2),
    });
    relay();

    const [pointer] = pointers(host);
    expect(pointer).toBeDefined();
    expect(pointer!.getAttribute('aria-hidden')).toBe('true');
    expect(pointer!.textContent).toBe('<b>花子</b>');
    expect(pointer!.querySelector('b')).toBeNull();
    expect((pointer as HTMLElement).style.transform).toMatch(/^translate\(/);
    // 本文の DOM には何も差し込まない（行がずれない）
    expect(editor.view.dom.contains(pointer!)).toBe(false);
    expect(editor.view.dom.innerHTML).toBe(before);

    remote.setLocalStateField(POINTER_FIELD, null);
    relay();
    expect(pointers(host)).toHaveLength(0);
  });

  it('色でない値は使わず既定の色にする', () => {
    const { host, remote, relay, pointerAt } = setup();
    remote.setLocalState({
      user: { name: 'x', color: 'url(https://example.com/a.png)' },
      [POINTER_FIELD]: pointerAt(3),
    });
    relay();
    const [pointer] = pointers(host) as HTMLElement[];
    expect(pointer!.style.getPropertyValue('--pointer-color')).toBe('');
  });

  it('エディターを破棄すると層も消える', () => {
    const { editor, host } = setup();
    expect(host.querySelector('.doc-remote-pointers')).not.toBeNull();
    editor.destroy();
    expect(host.querySelector('.doc-remote-pointers')).toBeNull();
  });

  it('自分の pointer は出さない', () => {
    const { editor, host, awareness, pointerAt } = setup();
    awareness.setLocalStateField('user', { name: '自分', color: '#000000' });
    awareness.setLocalStateField(POINTER_FIELD, pointerAt(3));
    editor.view.dispatch(editor.state.tr);
    expect(pointers(host)).toHaveLength(0);
  });

  it('マウスの位置は間隔を空けて送り、同じ位置なら送り直さない', () => {
    vi.useFakeTimers();
    try {
      const { editor, awareness } = setup();
      vi.spyOn(editor.view, 'posAtCoords').mockReturnValue({ pos: 3, inside: 2, affinity: 1 });
      vi.spyOn(editor.view, 'coordsAtPos').mockReturnValue({
        left: 10,
        right: 10,
        top: 20,
        bottom: 30,
      });
      let sent = 0;
      awareness.on('update', (_: unknown, origin: unknown) => {
        if (origin === 'local') sent += 1;
      });
      const move = (x: number) =>
        editor.view.dom.dispatchEvent(new MouseEvent('mousemove', { clientX: x, clientY: 25 }));

      // 間隔の中で何度動いても、送るのは 1 回
      for (let x = 11; x < 20; x += 1) move(x);
      vi.advanceTimersByTime(300);
      expect(sent).toBe(1);

      move(19);
      vi.advanceTimersByTime(300);
      expect(sent).toBe(1);

      move(30);
      vi.advanceTimersByTime(300);
      expect(sent).toBe(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it('マウスが出たら自分の pointer を null にする', () => {
    const { editor, awareness, pointerAt } = setup();
    awareness.setLocalStateField(POINTER_FIELD, pointerAt(3));
    editor.view.dom.dispatchEvent(new MouseEvent('mouseleave'));
    expect(awareness.getLocalState()?.[POINTER_FIELD]).toBeNull();
  });
});
