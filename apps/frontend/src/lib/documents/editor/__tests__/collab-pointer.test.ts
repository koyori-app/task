import { Editor } from '@tiptap/core';
import { Collaboration } from '@tiptap/extension-collaboration';
import { absolutePositionToRelativePosition, ySyncPluginKey } from '@tiptap/y-tiptap';
import { afterEach, describe, expect, it } from 'vitest';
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
  const editor = new Editor({
    element: document.createElement('div'),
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
  const pointerAt = (pos: number) => {
    const sync = ySyncPluginKey.getState(editor.state)!;
    return Y.relativePositionToJSON(
      absolutePositionToRelativePosition(pos, sync.type, sync.binding.mapping),
    );
  };
  return { editor, awareness, remote, relay, pointerAt };
}

const pointers = (editor: Editor) => [...editor.view.dom.querySelectorAll('.doc-remote-pointer')];

describe('RemotePointers', () => {
  it('他の人の pointer で矢印と名前が出て、null で消える', () => {
    const { editor, remote, relay, pointerAt } = setup();
    remote.setLocalState({
      user: { name: '<b>花子</b>', color: '#ef4444' },
      [POINTER_FIELD]: pointerAt(3),
    });
    relay();

    const [pointer] = pointers(editor);
    expect(pointer).toBeDefined();
    expect(pointer!.getAttribute('aria-hidden')).toBe('true');
    expect(pointer!.textContent).toBe('<b>花子</b>');
    expect(pointer!.querySelector('b')).toBeNull();
    // 一行目の段落の 2 文字目の後に出る
    expect(pointer!.previousSibling?.textContent).toBe('一行');

    remote.setLocalStateField(POINTER_FIELD, null);
    relay();
    expect(pointers(editor)).toHaveLength(0);
  });

  it('自分の pointer は出さない', () => {
    const { editor, awareness, pointerAt } = setup();
    awareness.setLocalStateField('user', { name: '自分', color: '#000000' });
    awareness.setLocalStateField(POINTER_FIELD, pointerAt(3));
    editor.view.dispatch(editor.state.tr);
    expect(pointers(editor)).toHaveLength(0);
  });

  it('マウスが出たら自分の pointer を null にする', () => {
    const { editor, awareness, pointerAt } = setup();
    awareness.setLocalStateField(POINTER_FIELD, pointerAt(3));
    editor.view.dom.dispatchEvent(new MouseEvent('mouseleave'));
    expect(awareness.getLocalState()?.[POINTER_FIELD]).toBeNull();
  });
});
