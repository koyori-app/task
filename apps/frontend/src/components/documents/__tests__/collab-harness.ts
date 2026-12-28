/** 共同編集の試験の補助。2 つの DocumentEditor を、更新を溜める中継で結ぶ */
import type { Editor } from '@tiptap/core';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { afterEach } from 'vitest';
import { Awareness, applyAwarenessUpdate, encodeAwarenessUpdate } from 'y-protocols/awareness';
import * as Y from 'yjs';

import { markerOf } from '@/lib/comment-mention';
import { toInitialState } from '@/lib/documents/editor/codec';
import DocumentEditor from '../DocumentEditor.vue';

// Awareness は doc の destroy で定期のタイマーを止めるので、エディタを外した後に doc を壊す
export const createdDocs: Y.Doc[] = [];
afterEach(() => {
  for (const doc of createdDocs.splice(0)) doc.destroy();
});
enableAutoUnmount(afterEach);

type Changes = { added: number[]; updated: number[]; removed: number[] };

/**
 * 2 つのエディタを、更新を溜めてから届ける中継で結ぶ（届く前の同時編集を作る）。
 * awareness はすぐに届ける。`manual` は溜めて `deliverAwareness` で届け、本文との順を選ぶ
 */
export async function pair(
  markdown: string,
  link: 'now' | 'manual' | 'none' = 'now',
  clientIds?: [number, number],
) {
  const docs = [new Y.Doc(), new Y.Doc()] as const;
  // 同時に入れた要素の並びは client ID の大小で決まるので、試験で両方の順を選べるようにする
  clientIds?.forEach((id, i) => (docs[i]!.clientID = id));
  createdDocs.push(...docs);
  Y.applyUpdate(docs[0], toInitialState(markdown));
  Y.applyUpdate(docs[1], Y.encodeStateAsUpdate(docs[0]));
  const queues: [Uint8Array[], Uint8Array[]] = [[], []];
  docs.forEach((doc, i) =>
    doc.on('update', (update: Uint8Array, origin: unknown) => {
      if (origin !== 'relay') queues[1 - i]!.push(update);
    }),
  );
  const awarenesses = docs.map((doc) => new Awareness(doc));
  const awarenessQueues: [Uint8Array[], Uint8Array[]] = [[], []];
  const deliverAwareness = (to: 0 | 1) => {
    for (const update of awarenessQueues[to].splice(0)) {
      applyAwarenessUpdate(awarenesses[to]!, update, 'relay');
    }
  };
  if (link !== 'none') {
    awarenesses.forEach((awareness, i) =>
      awareness.on('update', ({ added, updated, removed }: Changes, origin: unknown) => {
        if (origin === 'relay') return;
        const to = i === 0 ? 1 : 0;
        awarenessQueues[to].push(
          encodeAwarenessUpdate(awareness, [...added, ...updated, ...removed]),
        );
        if (link === 'now') deliverAwareness(to);
      }),
    );
  }
  const open = (i: number) =>
    mount(DocumentEditor, {
      attachTo: document.body,
      props: {
        doc: docs[i]!,
        awareness: awarenesses[i]!,
        user: { name: i === 0 ? '上の人' : '下の人', color: '#ef4444' },
        disabled: false,
        uploadFile: undefined as never,
        tenant: 'acme',
        tasks: [],
        mentionCandidates: [{ id: '00000000-0000-4000-8000-000000000001', username: 'hanako' }],
      },
    });
  const wrappers = docs.map((_, i) => open(i));
  const editors = docs.map(
    (_, i) => () =>
      (
        (wrappers[i]!.element as HTMLElement).querySelector(
          '[data-document-editor]',
        ) as unknown as {
          editor: Editor;
        }
      ).editor,
  );
  /** エディタを、同じ Y.Doc のまま作り直す */
  const reopen = async (who: 0 | 1) => {
    wrappers[who]!.unmount();
    wrappers[who] = open(who);
    await flushPromises();
  };
  await flushPromises();
  const deliver = (to: 0 | 1, count = Infinity) => {
    for (let n = 0; n < count && queues[to].length > 0; n += 1) {
      Y.applyUpdate(docs[to], queues[to].shift()!, 'relay');
    }
  };
  /** 溜まった更新を 1 つに束ねて届ける（送信待ちが複数の更新をまとめて送る経路） */
  const deliverMerged = (to: 0 | 1) => {
    const updates = queues[to].splice(0);
    if (updates.length > 0) Y.applyUpdate(docs[to], Y.mergeUpdates(updates), 'relay');
  };
  /** 溜まった更新を逆順に届ける（欠番の間は、後の更新の削除だけが先に当たる） */
  const deliverReversed = (to: 0 | 1) => {
    for (const update of queues[to].splice(0).reverse()) Y.applyUpdate(docs[to], update, 'relay');
  };
  const relay = (merged: boolean | 'reversed' = false) => {
    const send = merged === 'reversed' ? deliverReversed : merged ? deliverMerged : deliver;
    send(0);
    send(1);
    send(0);
    // 当て直しが出す更新も届け切る
    for (let round = 0; round < 8 && queues[0].length + queues[1].length > 0; round += 1) {
      send(1);
      send(0);
    }
  };
  // 下の人のカーソルは、エディタにフォーカスがある間だけ awareness に載る
  const focusLower = async (position: 'end' | number) => {
    editors[1]!().commands.focus(position);
    await new Promise((resolve) => setTimeout(resolve, 30));
    editors[1]!().view.focus();
  };
  return {
    upper: editors[0]!,
    lower: editors[1]!,
    docs,
    awarenesses,
    deliver,
    deliverMerged,
    deliverAwareness,
    relay,
    reopen,
    focusLower,
  };
}

export const texts = (editor: Editor) => {
  const blocks: string[] = [];
  editor.state.doc.forEach((node) => blocks.push(node.textContent));
  return blocks;
};

export const MENTION = markerOf('00000000-0000-4000-8000-000000000001');
export const IMAGE = '![図](https://example.com/a.png)';

const SIGNS: Record<string, string> = { image: '画', hardBreak: '改' };

/** 段落ごとの中身。画像は「画」、改行は「改」、メンションは「@」で表す */
export const inlines = (editor: Editor) => {
  const blocks: string[] = [];
  editor.state.doc.forEach((block) => {
    let text = '';
    block.forEach((node) => {
      text += node.isText ? node.text : (SIGNS[node.type.name] ?? '@');
    });
    blocks.push(text);
  });
  return blocks;
};

/** 実際の打鍵と同じく、候補の一覧とキーマップを ProseMirror の順で通す */
export const press = (editor: Editor, key: string) =>
  editor.view.dom.dispatchEvent(new KeyboardEvent('keydown', { key, cancelable: true }));

/** 文字列の先頭の位置 */
export const positionOf = (editor: Editor, text: string) => {
  let found = -1;
  editor.state.doc.descendants((node, pos) => {
    const index = node.isText ? node.text!.indexOf(text) : -1;
    if (found < 0 && index >= 0) found = pos + index;
  });
  return found;
};

export const backspace = (editor: Editor) => {
  const { from } = editor.state.selection;
  editor.commands.deleteRange({ from: from - 1, to: from });
};

/** 次に打つ字に付く装飾 */
export const markNames = ({ state }: Editor) =>
  (state.storedMarks ?? state.selection.$from.marks()).map((mark) => mark.type.name);

/** 3 人目以降のカーソルを、エディタなしで awareness にだけ載せる */
export function addRemoteCursor(awareness: Awareness, text: Y.XmlText, index: number) {
  const remote = new Awareness(new Y.Doc());
  const head = Y.relativePositionToJSON(Y.createRelativePositionFromTypeIndex(text, index, -1));
  remote.setLocalState({ cursor: { anchor: head, head } });
  applyAwarenessUpdate(awareness, encodeAwarenessUpdate(remote, [remote.clientID]), 'relay');
  remote.doc.destroy();
}

export function rng(seed: number) {
  let state = seed >>> 0;
  return () => {
    state = (state * 1664525 + 1013904223) >>> 0;
    return state / 2 ** 32;
  };
}
