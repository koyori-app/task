import type { Editor } from '@tiptap/core';
import { TextSelection } from '@tiptap/pm/state';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { afterEach, describe, expect, it } from 'vitest';
import { Awareness, applyAwarenessUpdate, encodeAwarenessUpdate } from 'y-protocols/awareness';
import * as Y from 'yjs';

import { markerOf } from '@/lib/comment-mention';
import { COLLAB_FIELD, toInitialState } from '@/lib/documents/editor/codec';
import DocumentEditor from '../DocumentEditor.vue';

// Awareness は doc の destroy で定期のタイマーを止めるので、エディタを外した後に doc を壊す
const createdDocs: Y.Doc[] = [];
afterEach(() => {
  for (const doc of createdDocs.splice(0)) doc.destroy();
});
enableAutoUnmount(afterEach);

type Changes = { added: number[]; updated: number[]; removed: number[] };

/**
 * 2 つのエディタを、更新を溜めてから届ける中継で結ぶ（届く前の同時編集を作る）。
 * awareness はすぐに届ける。`manual` は溜めて `deliverAwareness` で届け、本文との順を選ぶ
 */
async function pair(markdown: string, link: 'now' | 'manual' | 'none' = 'now') {
  const docs = [new Y.Doc(), new Y.Doc()] as const;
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
  const editors = docs.map((doc, i) => {
    const wrapper = mount(DocumentEditor, {
      attachTo: document.body,
      props: {
        doc,
        awareness: awarenesses[i]!,
        user: { name: i === 0 ? '上の人' : '下の人', color: '#ef4444' },
        disabled: false,
        uploadFile: undefined as never,
        tenant: 'acme',
        tasks: [],
        mentionCandidates: [{ id: '00000000-0000-4000-8000-000000000001', username: 'hanako' }],
      },
    });
    return () =>
      (
        (wrapper.element as HTMLElement).querySelector('[data-document-editor]') as unknown as {
          editor: Editor;
        }
      ).editor;
  });
  await flushPromises();
  const deliver = (to: 0 | 1, count = Infinity) => {
    for (let n = 0; n < count && queues[to].length > 0; n += 1) {
      Y.applyUpdate(docs[to], queues[to].shift()!, 'relay');
    }
  };
  const relay = () => {
    deliver(0);
    deliver(1);
    deliver(0);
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
    deliverAwareness,
    relay,
    focusLower,
  };
}

const texts = (editor: Editor) => {
  const blocks: string[] = [];
  editor.state.doc.forEach((node) => blocks.push(node.textContent));
  return blocks;
};

const MENTION = markerOf('00000000-0000-4000-8000-000000000001');
const IMAGE = '![図](https://example.com/a.png)';

const SIGNS: Record<string, string> = { image: '画', hardBreak: '改' };

/** 段落ごとの中身。画像は「画」、改行は「改」、メンションは「@」で表す */
const inlines = (editor: Editor) => {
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
const press = (editor: Editor, key: string) =>
  editor.view.dom.dispatchEvent(new KeyboardEvent('keydown', { key, cancelable: true }));

/** 文字列の先頭の位置 */
const positionOf = (editor: Editor, text: string) => {
  let found = -1;
  editor.state.doc.descendants((node, pos) => {
    const index = node.isText ? node.text!.indexOf(text) : -1;
    if (found < 0 && index >= 0) found = pos + index;
  });
  return found;
};

const backspace = (editor: Editor) => {
  const { from } = editor.state.selection;
  editor.commands.deleteRange({ from: from - 1, to: from });
};

/** 次に打つ字に付く装飾 */
const markNames = ({ state }: Editor) =>
  (state.storedMarks ?? state.selection.$from.marks()).map((mark) => mark.type.name);

/** 3 人目以降のカーソルを、エディタなしで awareness にだけ載せる */
function addRemoteCursor(awareness: Awareness, text: Y.XmlText, index: number) {
  const remote = new Awareness(new Y.Doc());
  const head = Y.relativePositionToJSON(Y.createRelativePositionFromTypeIndex(text, index, -1));
  remote.setLocalState({ cursor: { anchor: head, head } });
  applyAwarenessUpdate(awareness, encodeAwarenessUpdate(remote, [remote.clientID]), 'relay');
  remote.doc.destroy();
}

function rng(seed: number) {
  let state = seed >>> 0;
  return () => {
    state = (state * 1664525 + 1013904223) >>> 0;
    return state / 2 ** 32;
  };
}

describe('DocumentEditor: 他の人が入力している段落の途中で改行する', () => {
  it('下の人が同時に消した字は、上の人が改行しても戻らない', async () => {
    const { upper, lower, docs, relay, focusLower } = await pair('あいうえお\n');
    await focusLower('end');
    lower().commands.insertContent('x');
    relay();
    await flushPromises();
    const block = docs[0].getXmlFragment(COLLAB_FIELD).get(0);
    backspace(lower());
    upper().commands.setTextSelection(3);
    press(upper(), 'Enter');
    relay();
    await flushPromises();
    expect(texts(upper())).toEqual(['あい', 'うえお']);
    expect(texts(lower())).toEqual(['あい', 'うえお']);
    // 後半が元の要素のまま残る
    expect(docs[0].getXmlFragment(COLLAB_FIELD).get(1)).toBe(block);
    // 下の人のカーソルは後半に残り、続きの入力もそこへ入る
    lower().commands.insertContent('z');
    relay();
    await flushPromises();
    expect(texts(upper())).toEqual(['あい', 'うえおz']);
    expect(texts(lower())).toEqual(['あい', 'うえおz']);
  });

  it('下の人が同時に打った字は、後半の段落に入る', async () => {
    const { upper, lower, relay, focusLower } = await pair('あいうえお\n');
    await focusLower('end');
    lower().commands.insertContent('x');
    relay();
    await flushPromises();
    lower().commands.insertContent('y');
    upper().commands.setTextSelection(3);
    press(upper(), 'Enter');
    relay();
    await flushPromises();
    lower().commands.insertContent('z');
    relay();
    await flushPromises();
    expect(texts(upper())).toEqual(['あい', 'うえおxyz']);
    expect(texts(lower())).toEqual(['あい', 'うえおxyz']);
  });

  it('下の人の字がまだ 1 つも届いていなくても、後半を残す', async () => {
    const { upper, lower, relay, focusLower } = await pair('あいうえお\n');
    await focusLower('end');
    lower().commands.insertContent('y');
    upper().commands.setTextSelection(3);
    press(upper(), 'Enter');
    relay();
    await flushPromises();
    expect(texts(upper())).toEqual(['あい', 'うえおy']);
    expect(texts(lower())).toEqual(['あい', 'うえおy']);
  });

  it('他の人のカーソルが無い・前にあるときは、これまでどおり前半の要素を残す', async () => {
    for (const where of ['none', 'before'] as const) {
      const { upper, docs, relay, focusLower } = await pair(
        'あいうえお\n',
        where === 'before' ? 'now' : 'none',
      );
      if (where === 'before') await focusLower(2);
      const block = docs[0].getXmlFragment(COLLAB_FIELD).get(0);
      upper().commands.setTextSelection(4);
      press(upper(), 'Enter');
      relay();
      await flushPromises();
      expect(texts(upper())).toEqual(['あいう', 'えお']);
      expect(docs[0].getXmlFragment(COLLAB_FIELD).get(0)).toBe(block);
      document.body.innerHTML = '';
    }
  });

  it('リストの項目とコードブロックの Enter は変えない', async () => {
    const list = await pair('- あいうえお\n');
    await list.focusLower('end');
    list.upper().commands.setTextSelection(5);
    press(list.upper(), 'Enter');
    list.relay();
    await flushPromises();
    expect(list.upper().getJSON().content?.[0]?.content).toHaveLength(2);
    expect(list.lower().getJSON()).toEqual(list.upper().getJSON());
    document.body.innerHTML = '';

    const code = await pair('```\nあいうえお\n```\n');
    await code.focusLower('end');
    code.upper().commands.setTextSelection(3);
    press(code.upper(), 'Enter');
    code.relay();
    await flushPromises();
    expect(code.upper().getJSON().content).toHaveLength(1);
    expect(code.upper().state.doc.textContent).toContain('\n');
  });

  it.each(['かきく', 'さしす'])('表のセルの途中の Enter は、セルを消さない: %s', async (text) => {
    const { upper, lower, docs, relay, focusLower } = await pair(
      '| かきく | b |\n| --- | --- |\n| さしす | d |\n',
    );
    const start = positionOf(lower(), text);
    await focusLower(start + 3);
    const before = upper().getJSON();
    const table = docs[0].getXmlFragment(COLLAB_FIELD).get(0) as Y.XmlElement;
    const cell = (table.get(text === 'かきく' ? 0 : 1) as Y.XmlElement).get(0) as Y.XmlElement;
    upper().commands.setTextSelection(start + 1);
    press(upper(), 'Enter');
    relay();
    await flushPromises();
    expect(upper().getJSON()).toEqual(before);
    expect(lower().getJSON()).toEqual(before);
    expect(cell._item?.deleted).toBe(false);
    expect(cell).toHaveLength(1);
  });

  it.each([
    ['```', 'codeBlock', { language: null }],
    ['```ts', 'codeBlock', { language: 'ts' }],
    ['~~~', 'codeBlock', { language: null }],
    ['~~~ts', 'codeBlock', { language: 'ts' }],
    ['##', 'heading', { level: 2 }],
    ['-', 'bulletList', {}],
  ])('入力規則が受ける Enter は、変換に使う: %s', async (prefix, type, attrs) => {
    const { upper, lower, relay, focusLower } = await pair('あいう\n');
    await focusLower('end');
    upper().chain().setTextSelection(1).insertContent(prefix).run();
    relay();
    await flushPromises();
    await focusLower('end');
    press(upper(), 'Enter');
    relay();
    await flushPromises();
    expect(texts(upper())).toEqual(['あいう']);
    const block = upper().state.doc.firstChild!;
    expect(block.type.name).toBe(type);
    expect(block.attrs).toMatchObject(attrs);
    expect(lower().getJSON()).toEqual(upper().getJSON());
  });

  it.each([
    ['awareness だけが届いている', false],
    ['本文が先に届き、awareness も届いている', true],
  ])('別の段落で打った人が移ってきて打っても、後半を残す: %s', async (_name, bodyFirst) => {
    const { upper, lower, docs, deliver, deliverAwareness, relay, focusLower } = await pair(
      '上\n\nあいうえお\n',
      'manual',
    );
    await focusLower(2);
    lower().commands.insertContent('x');
    relay();
    deliverAwareness(0);
    await flushPromises();
    const block = docs[0].getXmlFragment(COLLAB_FIELD).get(1);
    await focusLower('end');
    lower().commands.insertContent('y');
    if (bodyFirst) deliver(0);
    deliverAwareness(0);
    upper().commands.setTextSelection(positionOf(upper(), 'うえお'));
    press(upper(), 'Enter');
    relay();
    await flushPromises();
    expect(docs[0].getXmlFragment(COLLAB_FIELD).get(2)).toBe(block);
    expect(texts(upper())).toEqual(['上x', 'あい', 'うえおy']);
    expect(lower().getJSON()).toEqual(upper().getJSON());
  });

  it('届いた後に消えて解決できない位置は、数えない', async () => {
    const { upper, docs, awarenesses } = await pair('あいうえお\n', 'none');
    const block = docs[0].getXmlFragment(COLLAB_FIELD).get(0) as Y.XmlElement;
    // 他の人が作って消した段落の字（中身は回収済み）を指すカーソル
    const other = new Y.Doc();
    createdDocs.push(other);
    Y.applyUpdate(other, Y.encodeStateAsUpdate(docs[0]));
    const gone = new Y.XmlElement('paragraph');
    const text = new Y.XmlText('消');
    gone.insert(0, [text]);
    other.getXmlFragment(COLLAB_FIELD).insert(1, [gone]);
    const { item } = Y.createRelativePositionFromTypeIndex(text, 1, -1);
    other.getXmlFragment(COLLAB_FIELD).delete(1, 1);
    // その人が最後に作った字は、この段落の末尾にある
    const tail = other.getXmlFragment(COLLAB_FIELD).get(0) as Y.XmlElement;
    (tail.get(0) as Y.XmlText).insert(5, 'x');
    Y.applyUpdate(docs[0], Y.encodeStateAsUpdate(other), 'relay');
    await flushPromises();
    const remote = new Awareness(new Y.Doc());
    createdDocs.push(remote.doc);
    const type = (block.get(0) as Y.XmlText)._item!.id;
    const head = { type, tname: null, item, assoc: -1 };
    remote.setLocalState({ cursor: { anchor: head, head } });
    applyAwarenessUpdate(
      awarenesses[0]!,
      encodeAwarenessUpdate(remote, [remote.clientID]),
      'relay',
    );
    upper().commands.setTextSelection(3);
    press(upper(), 'Enter');
    expect(texts(upper())).toEqual(['あい', 'うえおx']);
    expect(docs[0].getXmlFragment(COLLAB_FIELD).get(0)).toBe(block);
  });

  it.each([
    ['先頭', '1'],
    ['末尾', 'end'],
    ['範囲の選択', 'range'],
    ['変換中', 'composing'],
    ['編集できない', 'readonly'],
    ['前と後ろが同数', 'tie'],
  ])('対象外の Enter は元の要素を後半へ回さない: %s', async (_name, kind) => {
    const { upper, lower, docs, awarenesses, relay, focusLower } = await pair('あいうえお\n');
    await focusLower('end');
    const fragment = docs[0].getXmlFragment(COLLAB_FIELD);
    const block = fragment.get(0) as Y.XmlElement;
    const chars = (block.get(0) as Y.XmlText)._start;
    const view = upper().view;
    let selection: number | { from: number; to: number } = 3;
    if (kind === '1') selection = 1;
    if (kind === 'end') selection = 6;
    if (kind === 'range') selection = { from: 2, to: 4 };
    if (kind === 'tie') {
      addRemoteCursor(awarenesses[0]!, block.get(0) as Y.XmlText, 0);
    }
    upper().commands.setTextSelection(selection);
    if (kind === 'composing') {
      Object.defineProperty(view, 'composing', { value: true, configurable: true });
    }
    if (kind === 'readonly') upper().setEditable(false);
    // 編集できないときの打鍵は ProseMirror が手前で止めるので、キーマップを直に通す
    const event = new KeyboardEvent('keydown', { key: 'Enter' });
    view.someProp('handleKeyDown', (handle) => handle(view, event));
    relay();
    await flushPromises();
    // 前半（先頭の Enter では字を持つ後半）の字の項目が、元のまま残る
    expect(chars?.deleted).toBe(false);
    if (kind !== '1') expect(fragment.get(0)).toBe(block);
    expect(lower().getJSON()).toEqual(upper().getJSON());
  });

  it('引用の中の見出しも、属性を保って後半を残し、上の人のカーソルは後半の先頭に来る', async () => {
    const { upper, lower, docs, relay, focusLower } = await pair('> ## あいうえお\n');
    await focusLower('end');
    const quote = docs[0].getXmlFragment(COLLAB_FIELD).get(0) as Y.XmlElement;
    const block = quote.get(0);
    upper().commands.setTextSelection(4);
    press(upper(), 'Enter');
    relay();
    await flushPromises();
    expect(quote.get(1)).toBe(block);
    const heading = (text: string) =>
      expect.objectContaining({
        type: 'heading',
        attrs: expect.objectContaining({ level: 2 }),
        content: [{ type: 'text', text }],
      });
    expect(upper().getJSON().content?.[0]?.content).toEqual([heading('あい'), heading('うえお')]);
    expect(lower().getJSON()).toEqual(upper().getJSON());
    const { $from, empty } = upper().state.selection;
    expect([empty, $from.parent.textContent, $from.parentOffset]).toEqual([true, 'うえお', 0]);
  });

  it('上の人が改行と入力を続けると、改行した先の行へ入る', async () => {
    const { upper, lower, relay, focusLower } = await pair('あいうえお\n');
    await focusLower('end');
    upper().commands.setTextSelection(3);
    press(upper(), 'Enter');
    press(upper(), 'Enter');
    upper().commands.insertContent('a');
    press(upper(), 'Enter');
    upper().commands.insertContent('b');
    lower().commands.insertContent('x');
    relay();
    await flushPromises();
    expect(texts(upper())).toEqual(['あい', '', 'a', 'bうえおx']);
    expect(lower().getJSON()).toEqual(upper().getJSON());
  });

  it('前半に居る人のカーソルは、後半が残って前半が写しになっても、前半に留まる', async () => {
    const { upper, lower, docs, awarenesses, relay, focusLower } = await pair('あいうえお\n');
    await focusLower(2);
    const text = (docs[0].getXmlFragment(COLLAB_FIELD).get(0) as Y.XmlElement).get(0) as Y.XmlText;
    addRemoteCursor(awarenesses[0]!, text, 5);
    addRemoteCursor(awarenesses[0]!, text, 5);
    upper().commands.setTextSelection(4);
    press(upper(), 'Enter');
    relay();
    await flushPromises();
    expect(docs[0].getXmlFragment(COLLAB_FIELD).get(1)).toBe(text.parent);
    expect(texts(lower())).toEqual(['あいう', 'えお']);
    expect(lower().state.selection.$from.parent.textContent).toBe('あいう');
  });

  it('段落の先頭に居る人のカーソルは、前半の段落に留まる', async () => {
    const { upper, lower, docs, awarenesses, relay, focusLower } = await pair('あいうえお\n');
    await focusLower(1);
    const text = (docs[0].getXmlFragment(COLLAB_FIELD).get(0) as Y.XmlElement).get(0) as Y.XmlText;
    addRemoteCursor(awarenesses[0]!, text, 5);
    addRemoteCursor(awarenesses[0]!, text, 5);
    upper().commands.setTextSelection(3);
    press(upper(), 'Enter');
    relay();
    await flushPromises();
    expect(docs[0].getXmlFragment(COLLAB_FIELD).get(1)).toBe(text.parent);
    lower().commands.insertContent('z');
    expect(texts(lower())).toEqual(['zあい', 'うえお']);
  });

  // 段落の中の位置は 1 から数える
  it.each([
    ['メンションの直後（後ろに字）', `あいう${MENTION}えお\n`, 5, 2, ['あ', 'いう@zえお']],
    ['メンションの直後（後ろに字）', `あいう${MENTION}えお\n`, 5, 6, ['あいう@zえ', 'お']],
    ['メンションの直後（段落の末尾）', `あいう${MENTION}\n`, 5, 2, ['あ', 'いう@z']],
    ['画像の直後（後ろに字）', `あいう${IMAGE}えお\n`, 5, 2, ['あ', 'いう画zえお']],
    ['画像の直後（後ろに字）', `あいう${IMAGE}えお\n`, 5, 6, ['あいう画zえ', 'お']],
    ['画像の直後（段落の末尾）', `あいう${IMAGE}\n`, 5, 2, ['あ', 'いう画z']],
    ['行内の要素の直前で分割', `あいう${IMAGE}えお\n`, 5, 4, ['あいう', '画zえお']],
    ['行内の要素 2 つの間', `あいう${IMAGE}${MENTION}えお\n`, 5, 2, ['あ', 'いう画z@えお']],
    ['行内の要素 2 つの間', `あいう${IMAGE}${MENTION}えお\n`, 5, 7, ['あいう画z@え', 'お']],
  ])(
    '行内の要素の直後に居る人の続きの入力は、その要素の直後に入る: %s %s %i %i',
    async (_name, markdown, caret, split, expected) => {
      const { upper, lower, relay, focusLower } = await pair(markdown);
      await focusLower(caret);
      upper().commands.setTextSelection(split);
      press(upper(), 'Enter');
      relay();
      await flushPromises();
      lower().commands.insertContent('z');
      relay();
      await flushPromises();
      expect(inlines(lower())).toEqual(expected);
      expect(inlines(upper())).toEqual(expected);
    },
  );

  it.each([
    ['画像の直後', `あいう${IMAGE}\n`, 'end', ['あ', 'いう画zx']],
    ['メンションの直後', `あいう${MENTION}\n`, 'end', ['あ', 'いう@zx']],
    ['改行の直後', 'あいう\n', 'end', ['あ', 'いう改zx']],
    ['行内の要素 2 つの間', `あいう${IMAGE}${MENTION}\n`, 5, ['あ', 'いう画zx@']],
    ['前半と後半が同じ字', `ああ${IMAGE}\n`, 'end', ['あ', 'あ画zx']],
  ] as const)(
    '分割と左の要素の直後への挿入がまとめて届いても、続きの入力はその要素の直後に入る: %s',
    async (name, markdown, caret, expected) => {
      const { upper, lower, docs, relay, focusLower } = await pair(markdown);
      if (name === '改行の直後') {
        upper().commands.insertContentAt(4, { type: 'hardBreak' });
        relay();
        await flushPromises();
      }
      await focusLower(caret);
      const updates: Uint8Array[] = [];
      docs[0].on('update', (update: Uint8Array) => updates.push(update));
      upper().commands.setTextSelection(2);
      press(upper(), 'Enter');
      // 2 つの間は、前半「あ」の段落が 3 で終わり、後半が 4 から始まるので、「いう」と画像の直後の 7
      const at = caret === 'end' ? upper().state.doc.content.size - 1 : 7;
      upper().commands.insertContentAt(at, 'x');
      Y.applyUpdate(docs[1], Y.mergeUpdates(updates), 'relay');
      await flushPromises();
      lower().commands.insertContent('z');
      relay();
      await flushPromises();
      expect(inlines(lower())).toEqual(expected);
      expect(inlines(upper())).toEqual(expected);
    },
  );

  it.each([
    ['末尾への追記', 5, 'あいう画zx'],
    ['先頭への挿入', 1, 'xあいう画z'],
  ])(
    '分割の無い変更では、画像の直後のカーソルは画像の直後に残る: %s',
    async (_name, at, expected) => {
      const { upper, lower, relay, focusLower } = await pair(`あいう${IMAGE}\n`);
      await focusLower('end');
      upper().commands.insertContentAt(at, 'x');
      relay();
      await flushPromises();
      lower().commands.insertContent('z');
      relay();
      await flushPromises();
      expect(inlines(lower())).toEqual([expected]);
      expect(inlines(upper())).toEqual([expected]);
    },
  );

  it('同じノードを共有する複製が別の段落にあっても、カーソルは元の段落に残る', async () => {
    const { upper, lower, relay, focusLower } = await pair(`かき\n\nあいう${IMAGE}\n`);
    const image = lower().state.doc.child(1).lastChild!;
    lower().view.dispatch(lower().state.tr.insert(3, image));
    relay();
    await flushPromises();
    await focusLower('end');
    expect(lower().state.doc.child(0).lastChild).toBe(lower().state.doc.child(1).lastChild);
    upper().commands.insertContentAt(upper().state.doc.content.size - 1, 'x');
    relay();
    await flushPromises();
    lower().commands.insertContent('z');
    expect(inlines(lower())).toEqual(['かき画', 'あいう画zx']);
  });

  it('左の画像が消されて別の段落の複製だけが残っても、カーソルは元の段落に残る', async () => {
    const { upper, lower, relay, focusLower } = await pair(`かき\n\nあいう${IMAGE}\n`);
    lower().view.dispatch(lower().state.tr.insert(3, lower().state.doc.child(1).lastChild!));
    relay();
    await flushPromises();
    await focusLower('end');
    expect(lower().state.doc.child(0).lastChild).toBe(lower().state.doc.child(1).lastChild);
    const end = upper().state.doc.content.size - 1;
    upper().commands.deleteRange({ from: end - 1, to: end });
    relay();
    await flushPromises();
    lower().commands.insertContent('z');
    expect(inlines(lower())).toEqual(['かき画', 'あいうz']);
  });

  it.each([
    ['順方向', 4, 6],
    ['逆方向', 6, 4],
  ])(
    '行内の要素 2 つの間への挿入は、右の要素から選んでいる範囲に入らない: %s',
    async (_name, anchor, head) => {
      // 4 は画像 2 つの間、6 は「う」の直後
      const { upper, lower, relay, focusLower } = await pair(`あい${IMAGE}${IMAGE}う\n`);
      await focusLower('end');
      const { state, view } = lower();
      view.dispatch(state.tr.setSelection(TextSelection.create(state.doc, anchor, head)));
      upper().commands.insertContentAt(4, 'x');
      relay();
      await flushPromises();
      lower().commands.insertContent('z');
      relay();
      await flushPromises();
      expect(inlines(lower())).toEqual(['あい画xz']);
      expect(inlines(upper())).toEqual(['あい画xz']);
    },
  );

  it.each([
    ['複製が残る', false, ['かき画', 'あ', 'いう画zx']],
    ['複製を消す', true, ['かき', 'あ', 'いう画zx']],
  ])(
    '同じノードを共有する複製があっても、分割と追記の後の続きの入力は元の画像の直後に入る: %s',
    async (_name, removeCopy, expected) => {
      const { upper, lower, docs, relay, focusLower } = await pair(`かき\n\nあいう${IMAGE}\n`);
      lower().view.dispatch(lower().state.tr.insert(3, lower().state.doc.child(1).lastChild!));
      relay();
      await flushPromises();
      await focusLower('end');
      expect(lower().state.doc.child(0).lastChild).toBe(lower().state.doc.child(1).lastChild);
      const updates: Uint8Array[] = [];
      docs[0].on('update', (update: Uint8Array) => updates.push(update));
      if (removeCopy) upper().commands.deleteRange({ from: 3, to: 4 });
      upper().commands.setTextSelection(positionOf(upper(), 'いう'));
      press(upper(), 'Enter');
      upper().commands.insertContentAt(upper().state.doc.content.size - 1, 'x');
      Y.applyUpdate(docs[1], Y.mergeUpdates(updates), 'relay');
      await flushPromises();
      lower().commands.insertContent('z');
      relay();
      await flushPromises();
      expect(inlines(lower())).toEqual(expected);
      expect(inlines(upper())).toEqual(expected);
    },
  );

  it('引用の中でも、分割と追記の後の続きの入力は左の画像の直後に入る', async () => {
    const { upper, lower, docs, relay, focusLower } = await pair(`かき\n\n> あいう${IMAGE}\n`);
    await focusLower('end');
    const updates: Uint8Array[] = [];
    docs[0].on('update', (update: Uint8Array) => updates.push(update));
    upper().commands.setTextSelection(positionOf(upper(), 'いう'));
    press(upper(), 'Enter');
    upper().commands.insertContentAt(upper().state.doc.content.size - 2, 'x');
    Y.applyUpdate(docs[1], Y.mergeUpdates(updates), 'relay');
    await flushPromises();
    lower().commands.insertContent('z');
    relay();
    await flushPromises();
    const blocks = lower()
      .state.doc.child(1)
      .content.content.map((block) => block.textContent);
    expect(blocks).toEqual(['あ', 'いうzx']);
    expect(upper().getJSON()).toEqual(lower().getJSON());
  });

  it('選択の片方の端が段落の先頭でも、もう片方の端は左の画像の直後に残る', async () => {
    const { upper, lower, relay, focusLower } = await pair(`あいう${IMAGE}\n`);
    await focusLower('end');
    const { state, view } = lower();
    view.dispatch(state.tr.setSelection(TextSelection.create(state.doc, 1, 5)));
    upper().commands.setTextSelection(2);
    press(upper(), 'Enter');
    // happy-dom は、フォーカスのある段落をまたぐ選択の描画で無限に再帰する
    (lower().view.dom as HTMLElement).blur();
    relay();
    await flushPromises();
    const { anchor, $head } = lower().state.selection;
    expect(inlines(lower())).toEqual(['あ', 'いう画']);
    expect(anchor).toBe(1);
    expect($head.parent.textContent).toBe('いう');
    expect($head.nodeBefore?.type.name).toBe('image');
  });

  it('段落の前の方に画像や改行が入っても、カーソルは左の要素の前へずれない', async () => {
    const { upper, lower, relay, focusLower } = await pair(`あ${MENTION}い\n`);
    await focusLower(3);
    upper().commands.insertContentAt(1, { type: 'hardBreak' });
    relay();
    await flushPromises();
    lower().commands.insertContent('z');
    expect(inlines(lower())).toEqual(['改あ@zい']);
  });

  it('打ち込んだ直後のメンションでも、続きの入力はその直後に入る', async () => {
    const { upper, lower, relay, focusLower } = await pair('あいう\n');
    await focusLower('end');
    lower().commands.insertContent('x');
    lower().commands.insertContent({
      type: 'mention',
      attrs: { id: '00000000-0000-4000-8000-000000000001' },
    });
    relay();
    await flushPromises();
    lower().view.focus();
    upper().commands.setTextSelection(2);
    press(upper(), 'Enter');
    relay();
    await flushPromises();
    lower().commands.insertContent('z');
    relay();
    await flushPromises();
    expect(inlines(lower())).toEqual(['あ', 'いうx@z']);
    expect(inlines(upper())).toEqual(['あ', 'いうx@z']);
  });

  it('前半が残って左の要素が写されたときは、前半の同じ見た目の要素へカーソルを移さない', async () => {
    // awareness が無いので、前半が元の要素のまま残る
    const { upper, lower, docs, relay, focusLower } = await pair(
      `${MENTION.repeat(3)}あ${MENTION}\n`,
      'none',
    );
    await focusLower('end');
    const block = docs[0].getXmlFragment(COLLAB_FIELD).get(0);
    upper().commands.setTextSelection(4);
    press(upper(), 'Enter');
    relay();
    await flushPromises();
    expect(docs[0].getXmlFragment(COLLAB_FIELD).get(0)).toBe(block);
    lower().commands.insertContent('z');
    expect(inlines(lower())).toEqual(['@@@', 'あ@z']);
  });

  it('取り消しで戻るカーソルの位置は変えない', async () => {
    const { upper } = await pair('あいうえお\n');
    upper().commands.setTextSelection(4);
    upper().commands.insertContent('x');
    upper().commands.setTextSelection(1);
    upper().commands.undo();
    expect(texts(upper())).toEqual(['あいうえお']);
    expect(upper().state.selection.head).toBe(4);
  });

  it.each(['/', '@'])('%s の候補が開いているときの Enter は、候補の確定に使う', async (char) => {
    const { upper, lower, docs, relay, focusLower } = await pair('あ いうえお\n');
    await focusLower('end');
    upper().chain().focus().setTextSelection(3).insertContent(char).run();
    relay();
    await flushPromises();
    await focusLower('end');
    expect(document.body.querySelectorAll('[role="option"]').length).toBeGreaterThan(0);
    press(upper(), 'Enter');
    relay();
    await flushPromises();
    // 段落は分かれず、打った記号は候補に置き換わる
    expect(docs[0].getXmlFragment(COLLAB_FIELD)).toHaveLength(1);
    expect(document.body.querySelectorAll('[role="option"]')).toHaveLength(0);
    expect(upper().state.doc.textContent).not.toContain(char === '/' ? '/' : '@いうえお');
    expect(JSON.stringify(upper().getJSON()).includes('"mention"')).toBe(char === '@');
    expect(lower().getJSON()).toEqual(upper().getJSON());
    // 候補が閉じた後の Enter は、後半を残して分割する
    await focusLower('end');
    const block = docs[0].getXmlFragment(COLLAB_FIELD).get(0);
    upper().commands.setTextSelection(2);
    press(upper(), 'Enter');
    expect(docs[0].getXmlFragment(COLLAB_FIELD).get(1)).toBe(block);
  });

  it('分割は 1 回の取り消しで戻る', async () => {
    const { upper, lower, relay, focusLower } = await pair('あいうえお\n');
    await focusLower('end');
    upper().commands.setTextSelection(3);
    press(upper(), 'Enter');
    relay();
    await flushPromises();
    expect(texts(lower())).toEqual(['あい', 'うえお']);
    upper().commands.undo();
    relay();
    await flushPromises();
    expect(texts(upper())).toEqual(['あいうえお']);
    expect(texts(lower())).toEqual(['あいうえお']);
  });

  it('後半を残す分割の結果は、通常の分割と同じ文書になる（装飾と行内の要素を含む）', async () => {
    const pieces = [
      'あいう',
      '**かきく**',
      '*さしす*',
      '`たちつ`',
      'x',
      '[なに](https://example.com)',
    ];
    const rand = rng(7);
    for (let round = 0; round < 25; round += 1) {
      const markdown = `${Array.from({ length: 2 + Math.floor(rand() * 4) }, () => pieces[Math.floor(rand() * pieces.length)]).join('')}\n`;
      const solo = await pair(markdown, 'none');
      const size = solo.upper().state.doc.firstChild!.content.size;
      const position = 2 + Math.floor(rand() * (size - 1));
      solo.upper().commands.setTextSelection(position);
      press(solo.upper(), 'Enter');
      const expected = solo.upper().getJSON();
      const caret = solo.upper().state.selection.toJSON();
      const marks = markNames(solo.upper());
      document.body.innerHTML = '';

      const both = await pair(markdown);
      await both.focusLower('end');
      const block = both.docs[0].getXmlFragment(COLLAB_FIELD).get(0);
      both.upper().commands.setTextSelection(position);
      press(both.upper(), 'Enter');
      expect(both.upper().state.selection.toJSON(), `${markdown} @${position}`).toEqual(caret);
      expect(markNames(both.upper()), `${markdown} @${position}`).toEqual(marks);
      both.relay();
      await flushPromises();
      expect(both.docs[0].getXmlFragment(COLLAB_FIELD).get(1), markdown).toBe(block);
      expect(both.upper().getJSON(), `${markdown} @${position}`).toEqual(expected);
      expect(both.lower().getJSON(), `${markdown} @${position}`).toEqual(expected);
      document.body.innerHTML = '';
    }
  }, 60_000);

  it('上の人が改行を続け、下の人が打つ・消すを繰り返しても、下の人の字は増えず、末尾に並ぶ', async () => {
    const failures: string[] = [];
    for (let seed = 1; seed <= 40; seed += 1) {
      const rand = rng(seed);
      const { upper, lower, deliver, relay, focusLower } = await pair(
        '上\n\nあいうえおかきくけこ\n',
      );
      await focusLower('end');
      let typed = 0;
      for (let step = 0; step < 60; step += 1) {
        const pick = rand();
        if (pick < 0.3) {
          // 上の人は、手元で見えている最後の段落の、下の人の字より前で改行する
          const doc = upper().state.doc;
          const last = doc.lastChild!;
          const prefix = last.textContent.replace(/x+$/, '').length;
          if (prefix >= 2) {
            const start = doc.content.size - last.nodeSize + 1;
            upper().commands.setTextSelection(start + 1 + Math.floor(rand() * (prefix - 1)));
            press(upper(), 'Enter');
          }
        } else if (pick < 0.5) {
          lower().commands.insertContent('x');
          typed += 1;
        } else if (pick < 0.65) {
          const { from } = lower().state.selection;
          if (lower().state.doc.textBetween(Math.max(0, from - 1), from) === 'x') {
            backspace(lower());
            typed -= 1;
          }
        } else if (pick < 0.85) deliver(1, 1);
        else deliver(0, 1);
        if (rand() < 0.3) await flushPromises();
      }
      relay();
      await flushPromises();
      const a = upper().state.doc.textContent;
      const b = lower().state.doc.textContent;
      const tail = lower().state.doc.lastChild!.textContent;
      if (
        a !== b ||
        (a.match(/x/g) ?? []).length !== typed ||
        !tail.endsWith('x'.repeat(typed)) ||
        JSON.stringify(upper().getJSON()) !== JSON.stringify(lower().getJSON())
      ) {
        failures.push(`seed ${seed}: ${a} / ${b} / 期待 x=${typed}`);
      }
      document.body.innerHTML = '';
    }
    expect(failures).toEqual([]);
  }, 120_000);
});
