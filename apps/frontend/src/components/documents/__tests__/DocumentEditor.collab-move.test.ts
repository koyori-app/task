import type { Editor } from '@tiptap/core';
import { Fragment, Slice } from '@tiptap/pm/model';
import { TextSelection } from '@tiptap/pm/state';
import { flushPromises } from '@vue/test-utils';
import { describe, expect, it, vi } from 'vitest';
import { yUndoPluginKey } from '@tiptap/y-tiptap';
import * as Y from 'yjs';

import { COLLAB_FIELD } from '@/lib/documents/editor/codec';
import {
  MOVES_FIELD,
  MOVE_TTL_MS,
  OTHERS_GRACE_MS,
  follow,
  followPair,
  liveLeaves,
  pushRecord,
} from '@/lib/documents/editor/collab-move';
import {
  IMAGE,
  addRemoteCursor,
  backspace,
  createdDocs,
  inlines,
  pair,
  positionOf,
  press,
  rng,
  texts,
} from './collab-harness';

type Pair = Awaited<ReturnType<typeof pair>>;

/** 段落ごとの文字列。リストの中の段落も数える */
const blocks = (editor: Editor) => {
  const out: string[] = [];
  editor.state.doc.descendants((node) => {
    if (node.isTextblock) out.push(node.textContent);
  });
  return out;
};
const both = (p: Pair) => [blocks(p.upper()), blocks(p.lower())];

const firstText = (doc: Y.Doc) => {
  let found: Y.XmlText | null = null;
  const walk = (type: Y.XmlFragment) => {
    for (const child of type.toArray()) {
      if (child instanceof Y.XmlText) found ??= child;
      else if (child instanceof Y.XmlElement) walk(child);
    }
  };
  walk(doc.getXmlFragment(COLLAB_FIELD));
  return found!;
};

/** 段落の末尾に別の人のカーソルを置き、途中の Enter が後半の要素を残すようにする */
const keepTail = (p: Pair, who: 0 | 1) =>
  addRemoteCursor(p.awarenesses[who]!, firstText(p.docs[who]), firstText(p.docs[who]).length);

/** 段落の最後のテキストの末尾に置く。行内の要素より前で分けても、後半の要素が残る */
const keepLastText = (p: Pair, who: 0 | 1) => {
  const block = p.docs[who].getXmlFragment(COLLAB_FIELD).get(0) as Y.XmlElement;
  const last = block.toArray().at(-1) as Y.XmlText;
  addRemoteCursor(p.awarenesses[who]!, last, last.length);
};

const enterAt = (editor: Editor, position: number) => {
  editor.commands.setTextSelection(position);
  press(editor, 'Enter');
};

// 更新を 1 つずつ届ける経路と、送信待ちが 1 つに束ねて届ける経路の両方で確かめる
describe.each([false, true])(
  'DocumentEditor: 段落の分割と同時の変更（束ねて届ける = %s）',
  (merged) => {
    const settle = async (p: Pair) => {
      p.relay(merged);
      await flushPromises();
    };

    it('リストの項目の途中の Enter と同時に、後半で消して打った字は後半の項目に入る', async () => {
      const p = await pair('- あいうえお\n', 'none');
      p.lower().commands.setTextSelection(8);
      backspace(p.lower());
      p.lower().commands.insertContent('y');
      enterAt(p.upper(), 5);
      await settle(p);
      expect(both(p)).toEqual([
        ['あい', 'うえy'],
        ['あい', 'うえy'],
      ]);
      // 続きの入力も後半へ入る
      p.lower().commands.insertContent('z');
      await settle(p);
      expect(both(p)).toEqual([
        ['あい', 'うえyz'],
        ['あい', 'うえyz'],
      ]);
    });

    it('貼り付けで段落が分かれても、後半で消して打った字は後半の段落に入る', async () => {
      const p = await pair('あいうえお\n', 'none');
      p.lower().commands.setTextSelection(6);
      backspace(p.lower());
      p.lower().commands.insertContent('y');
      const { schema } = p.upper().state;
      const paragraph = (text: string) => schema.nodes.paragraph!.create(null, schema.text(text));
      p.upper().commands.setTextSelection(3);
      p.upper().view.dispatch(
        p
          .upper()
          .state.tr.replaceSelection(
            new Slice(Fragment.from([paragraph('P'), paragraph('Q')]), 1, 1),
          ),
      );
      await settle(p);
      expect(both(p)).toEqual([
        ['あいP', 'Qうえy'],
        ['あいP', 'Qうえy'],
      ]);
    });

    it('前半が残る分割で、後ろの人が消して打つ', async () => {
      const p = await pair('あいうえお\n', 'none');
      p.lower().commands.setTextSelection(6);
      backspace(p.lower());
      p.lower().commands.insertContent('y');
      enterAt(p.upper(), 3);
      await settle(p);
      expect(both(p)).toEqual([
        ['あい', 'うえy'],
        ['あい', 'うえy'],
      ]);
    });

    it('後半が残る分割で、前の人が消して打つ', async () => {
      const p = await pair('あいうえお\n', 'none');
      keepTail(p, 0);
      p.lower().commands.deleteRange({ from: 1, to: 2 });
      p.lower().commands.insertContentAt(1, 'y');
      const block = p.docs[0].getXmlFragment(COLLAB_FIELD).get(0);
      enterAt(p.upper(), 4);
      expect(p.docs[0].getXmlFragment(COLLAB_FIELD).get(1)).toBe(block);
      await settle(p);
      expect(both(p)).toEqual([
        ['yいう', 'えお'],
        ['yいう', 'えお'],
      ]);
    });

    it.each([false, true])(
      '両側に人が居る分割（後半を残す = %s）で、両側の変更が残る',
      async (tail) => {
        const p = await pair('あいうえお\n', 'none');
        if (tail) keepTail(p, 0);
        // 下の人は、分ける位置の前でも後ろでも消して打つ
        p.lower().commands.deleteRange({ from: 5, to: 6 });
        p.lower().commands.insertContentAt(5, 'y');
        p.lower().commands.deleteRange({ from: 1, to: 2 });
        p.lower().commands.insertContentAt(1, 'x');
        enterAt(p.upper(), 4);
        await settle(p);
        expect(both(p)).toEqual([
          ['xいう', 'えy'],
          ['xいう', 'えy'],
        ]);
      },
    );

    it('後ろの人が分ける位置をまたいで消すと、両方の段落から消える', async () => {
      const p = await pair('あいうえお\n', 'none');
      p.lower().commands.deleteRange({ from: 2, to: 5 });
      enterAt(p.upper(), 3);
      await settle(p);
      expect(both(p)).toEqual([
        ['あ', 'お'],
        ['あ', 'お'],
      ]);
    });

    // 新しい要素の並びは client ID の大小で決まるので、両方の順で確かめる
    describe.each([
      [1, 2],
      [2, 1],
    ] as const)('2 人が同じ段落を同時に分ける（client ID = %i, %i）', (...ids) => {
      it.each([
        ['どちらも前半を残す', false, false],
        ['どちらも後半を残す', true, true],
        ['上の人だけ後半を残す', true, false],
        ['下の人だけ後半を残す', false, true],
      ] as const)(
        '%s。字は増えも減りもせず、順も変わらない',
        async (_name, upperTail, lowerTail) => {
          for (const [upperAt, lowerAt] of [
            [2, 4],
            [4, 2],
            [3, 3],
          ] as const) {
            const p = await pair('あいうえお\n', 'none', [...ids]);
            if (upperTail) keepTail(p, 0);
            if (lowerTail) keepTail(p, 1);
            enterAt(p.upper(), upperAt);
            enterAt(p.lower(), lowerAt);
            await settle(p);
            const got = texts(p.upper());
            expect(texts(p.lower())).toEqual(got);
            expect(got.join('')).toBe('あいうえお');
            // 違う位置で分けたら 3 つの段落になる（1 つが空のことはある）
            if (upperAt !== lowerAt) expect(got).toHaveLength(3);
            document.body.innerHTML = '';
          }
        },
      );

      it('どちらも後半を残し、片方が先頭の字を消してから分けても、順は変わらない', async () => {
        const p = await pair('あいうえお\n', 'none', [...ids]);
        keepTail(p, 0);
        keepTail(p, 1);
        enterAt(p.upper(), 4);
        // 下の人の写しは「い」から始まり、上の人の写しの先頭の「あ」を含まない
        p.lower().commands.deleteRange({ from: 1, to: 2 });
        enterAt(p.lower(), 4);
        await settle(p);
        expect(texts(p.lower())).toEqual(texts(p.upper()));
        expect(texts(p.upper()).join('')).toBe('いうえお');
      });

      it('片方が自分の写しの字をすぐ消すと、その字はどちらの写しにも残らない', async () => {
        const p = await pair('あいうえお\n', 'none', [...ids]);
        enterAt(p.upper(), 3);
        enterAt(p.lower(), 3);
        // 上の人が、自分の写した後半の「お」を消す
        p.upper().commands.deleteRange({ from: 7, to: 8 });
        expect(texts(p.upper())).toEqual(['あい', 'うえ']);
        await settle(p);
        expect(texts(p.lower())).toEqual(texts(p.upper()));
        expect(texts(p.upper()).join('')).toBe('あいうえ');
      });
    });

    it('続けて 2 回分けた段落へ同時に打った字は、1 回だけ移る', async () => {
      const p = await pair('あいうえおか\n', 'none');
      p.lower().commands.insertContentAt(6, 'x');
      enterAt(p.upper(), 5);
      enterAt(p.upper(), 3);
      await settle(p);
      expect(both(p)).toEqual([
        ['あい', 'うえ', 'おxか'],
        ['あい', 'うえ', 'おxか'],
      ]);

      // 後半を残す分割を続けたとき（前半の写しが 2 つ）
      const q = await pair('あいうえおか\n', 'none');
      keepTail(q, 0);
      q.lower().commands.insertContentAt(2, 'x');
      enterAt(q.upper(), 3);
      enterAt(q.upper(), 7);
      await settle(q);
      expect(both(q)).toEqual([
        ['あxい', 'うえ', 'おか'],
        ['あxい', 'うえ', 'おか'],
      ]);
    });

    it('画像の後ろの字が要素ごと写されても、そこへ同時に打った字は写しに残る', async () => {
      const p = await pair(`あい${IMAGE}うえ\n`, 'none');
      p.lower().commands.insertContentAt(positionOf(p.lower(), 'え'), 'x');
      enterAt(p.upper(), 2);
      await settle(p);
      expect([inlines(p.upper()), inlines(p.lower())]).toEqual([
        ['あ', 'い画うxえ'],
        ['あ', 'い画うxえ'],
      ]);

      // 後半を残す分割で、前半が要素ごと写されるとき
      const q = await pair(`あい${IMAGE}うえ\n`, 'none');
      keepLastText(q, 0);
      q.lower().commands.insertContentAt(2, 'x');
      enterAt(q.upper(), positionOf(q.upper(), 'う'));
      await settle(q);
      expect([inlines(q.upper()), inlines(q.lower())]).toEqual([
        ['あxい画', 'うえ'],
        ['あxい画', 'うえ'],
      ]);
    });

    it('要素ごと写された字の隣が、打った本人の字や消えた字でも、同時に打った字は元の位置に残る', async () => {
      // 画像の後ろの字を打った本人が、続けて末尾へ打つ
      const p = await pair(`あい${IMAGE}\n`, 'none');
      p.lower().commands.insertContentAt(4, 'うえ');
      await settle(p);
      p.lower().commands.insertContentAt(6, 'x');
      enterAt(p.upper(), 2);
      await settle(p);
      expect([inlines(p.upper()), inlines(p.lower())]).toEqual([
        ['あ', 'い画うえx'],
        ['あ', 'い画うえx'],
      ]);

      // 末尾に消えた字が残っている
      const t = await pair(`あい${IMAGE}うえ\n`, 'none');
      t.upper().commands.insertContentAt(6, 'q');
      t.upper().commands.deleteRange({ from: 6, to: 7 });
      await settle(t);
      t.lower().commands.insertContentAt(6, 'x');
      enterAt(t.upper(), 2);
      await settle(t);
      expect([inlines(t.upper()), inlines(t.lower())]).toEqual([
        ['あ', 'い画うえx'],
        ['あ', 'い画うえx'],
      ]);

      // 後半を残す分割で、両隣が打った本人の字
      const q = await pair(`${IMAGE}うえ\n`, 'none');
      q.lower().commands.insertContentAt(1, 'あい');
      await settle(q);
      keepLastText(q, 0);
      q.lower().commands.insertContentAt(2, 'x');
      enterAt(q.upper(), positionOf(q.upper(), 'う'));
      await settle(q);
      expect([inlines(q.upper()), inlines(q.lower())]).toEqual([
        ['あxい画', 'うえ'],
        ['あxい画', 'うえ'],
      ]);
    });

    it('後半へカーソルを置いただけの人が、分割を受けた後に打つ字は後半に入る', async () => {
      // awareness は結ばない。本文の更新がカーソルの位置より先に届く場合に当たる
      const p = await pair('あいうえお\n', 'none');
      p.lower().commands.setTextSelection(6);
      enterAt(p.upper(), 3);
      await settle(p);
      p.lower().commands.insertContent('z');
      await settle(p);
      expect(both(p)).toEqual([
        ['あい', 'うえおz'],
        ['あい', 'うえおz'],
      ]);
    });

    it('移した字は 1 回の取り消しで消える。消す当て直しは、行った人の取り消しで戻らない', async () => {
      const p = await pair('あいうえお\n', 'none');
      p.lower().commands.insertContentAt(6, 'y');
      enterAt(p.upper(), 3);
      await settle(p);
      expect(both(p)).toEqual([
        ['あい', 'うえおy'],
        ['あい', 'うえおy'],
      ]);
      // 移した字は、打った取り消しの単位に入る。1 回で消え、やり直すと写した先へ戻る
      p.lower().commands.undo();
      await settle(p);
      expect(both(p)).toEqual([
        ['あい', 'うえお'],
        ['あい', 'うえお'],
      ]);
      p.lower().commands.redo();
      await settle(p);
      expect(both(p)).toEqual([
        ['あい', 'うえおy'],
        ['あい', 'うえおy'],
      ]);

      const q = await pair('あいうえお\n', 'none');
      q.lower().commands.insertContentAt(1, 'q');
      // 取り消しに載らない削除（下の人の手元の、エディタを通らない変更）
      q.docs[1].transact(() => firstText(q.docs[1]).delete(5, 1), 'elsewhere');
      enterAt(q.upper(), 3);
      await settle(q);
      expect(both(q)).toEqual([
        ['qあい', 'うえ'],
        ['qあい', 'うえ'],
      ]);
      q.lower().commands.undo();
      await settle(q);
      expect(both(q)).toEqual([
        ['あい', 'うえ'],
        ['あい', 'うえ'],
      ]);
    });

    it('エディタで消した字は、写しが消された後に取り消すと写しの段落へ戻る', async () => {
      const p = await pair('abcd\n', 'none');
      p.lower().commands.setTextSelection(5);
      backspace(p.lower());
      enterAt(p.upper(), 3);
      await settle(p);
      expect(both(p)).toEqual([
        ['ab', 'c'],
        ['ab', 'c'],
      ]);
      p.lower().commands.undo();
      await settle(p);
      expect(both(p)).toEqual([
        ['ab', 'cd'],
        ['ab', 'cd'],
      ]);
      p.lower().commands.redo();
      await settle(p);
      expect(both(p)).toEqual([
        ['ab', 'c'],
        ['ab', 'c'],
      ]);
    });

    it('エディタで消した字は、分割が続けて届いても、取り消すと最後の写しの段落へ戻る', async () => {
      const p = await pair('abcde\n', 'none');
      p.lower().commands.setTextSelection(6);
      backspace(p.lower());
      enterAt(p.upper(), 3);
      enterAt(p.upper(), 6);
      await settle(p);
      const cut = ['ab', 'c', 'd'];
      expect(both(p)).toEqual([cut, cut]);
      p.lower().commands.undo();
      await settle(p);
      const whole = ['ab', 'c', 'de'];
      expect(both(p)).toEqual([whole, whole]);
      p.lower().commands.redo();
      await settle(p);
      expect(both(p)).toEqual([cut, cut]);
    });

    it('写しへ移した字を消した取り消しの後に分割が届いても、打った分の取り消しで字は増えない', async () => {
      const p = await pair('abcd\n', 'none');
      // 取り消しの単位をまとめる時間（500 ms）を越えさせ、打つ・消すを別の単位にする
      let now = new Date().getTime();
      const wait = () => vi.setSystemTime((now += 5_000));
      vi.useFakeTimers({ toFake: ['Date'] });
      try {
        p.lower().commands.insertContentAt(5, 'x');
        wait();
        enterAt(p.upper(), 3);
        await settle(p);
        expect(both(p)).toEqual([
          ['ab', 'cdx'],
          ['ab', 'cdx'],
        ]);
        p.lower().commands.setTextSelection(8);
        backspace(p.lower());
        wait();
        p.lower().commands.undo();
        enterAt(p.upper(), 6);
        await settle(p);
        p.lower().commands.undo();
        await settle(p);
        const after = ['ab', 'c', 'dx'];
        expect(both(p)).toEqual([after, after]);
      } finally {
        vi.useRealTimers();
      }
    });

    it('範囲を消した後に分割が届いても、取り消しの単位の削除を組み直すのは単位ごとに 1 回', async () => {
      const p = await pair(`${'あ'.repeat(2_000)}\n`, 'none');
      p.lower().commands.deleteRange({ from: 1_001, to: 2_001 });
      // 字ごとに組み直すと、消した字数（1,000）の回数だけ書き換わり、全体で字数の 2 乗になる
      const unit = yUndoPluginKey.getState(p.lower().state)!.undoManager.undoStack.at(-1)!;
      let deletions = unit.deletions;
      let writes = 0;
      Object.defineProperty(unit, 'deletions', {
        get: () => deletions,
        set: (value: typeof deletions) => {
          writes += 1;
          deletions = value;
        },
      });
      enterAt(p.upper(), 501);
      await settle(p);
      const cut = ['あ'.repeat(500), 'あ'.repeat(500)];
      expect(both(p)).toEqual([cut, cut]);
      expect(writes).toBe(1);
      p.lower().commands.undo();
      await settle(p);
      const whole = ['あ'.repeat(500), 'あ'.repeat(1_500)];
      expect(both(p)).toEqual([whole, whole]);
    });

    it('分けた後に前半の段落を消すと、前半へ打った字は写しへ移らずに一緒に消える', async () => {
      const p = await pair('abcd\n', 'none');
      p.lower().commands.insertContentAt(2, 'X');
      enterAt(p.upper(), 3);
      p.upper().commands.deleteRange({ from: 0, to: 4 });
      expect(blocks(p.upper())).toEqual(['cd']);
      await settle(p);
      expect(both(p)).toEqual([['cd'], ['cd']]);
    });
  },
);

/**
 * 字を、文書の先頭の新しい段落へ写す（後半を残す分割の形）。whole は元のテキストごと消す。
 * tail は、写した範囲の後ろに元の段落へ残る葉が無いこと（真なら、段落を丸ごと写した形）
 */
const copyToFront = (doc: Y.Doc, from: Y.ID, whole: boolean, tail = false) => {
  let to = from;
  doc.transact(() => {
    const item = Y.getItem(doc.store, from) as Y.Item;
    const source = item.parent as Y.XmlText;
    const block = new Y.XmlElement('paragraph');
    const text = new Y.XmlText();
    doc.getXmlFragment(COLLAB_FIELD).insert(0, [block]);
    block.insert(0, [text]);
    text.insert(0, 'あ');
    to = liveLeaves(block)[0]!;
    if (whole) (source.parent as Y.XmlElement).delete(0, 1);
    else source.delete(0, 1);
    pushRecord(doc, [{ head: true, tail, runs: [[from.client, from.clock, to.clock, 1]] }]);
  });
  return to;
};
/** p の文書を持つ、エディタの無い 2 人と、その更新を p の上の人へ届ける関数 */
const gcWriters = (p: Pair) => {
  const writers = [10, 11].map((id) => {
    const doc = new Y.Doc();
    doc.clientID = id;
    createdDocs.push(doc);
    Y.applyUpdate(doc, Y.encodeStateAsUpdate(p.docs[0]));
    return doc;
  });
  const send = async (from: Y.Doc) => {
    Y.applyUpdate(p.docs[0], Y.encodeStateAsUpdate(from), 'relay');
    await flushPromises();
  };
  return { writers, send };
};

describe('DocumentEditor: 分割の記録', () => {
  it('記録は分割と同じ更新に入り、取り消すと両方の文書が元に戻る', async () => {
    for (const tail of [false, true]) {
      const p = await pair('あいうえお\n', 'none');
      if (tail) keepTail(p, 0);
      let updates = 0;
      p.docs[0].on('update', () => (updates += 1));
      enterAt(p.upper(), 3);
      expect(updates).toBe(1);
      expect(p.docs[0].getArray(MOVES_FIELD).length).toBe(1);
      p.relay();
      await flushPromises();
      expect(both(p)).toEqual([
        ['あい', 'うえお'],
        ['あい', 'うえお'],
      ]);
      p.upper().commands.undo();
      p.relay();
      await flushPromises();
      expect(both(p)).toEqual([['あいうえお'], ['あいうえお']]);
      document.body.innerHTML = '';
    }
  });

  it('3 人が同じ段落を同時に分けても、字は 1 つずつ残る', async () => {
    const p = await pair('あいうえお\n', 'none', [1, 2]);
    const q = await pair('か\n', 'none', [3, 4]);
    // q の上の人を 3 人目にする。同じ段落を持たせてから、3 人が同じ位置で分ける
    const third = q.docs[0];
    Y.applyUpdate(third, Y.encodeStateAsUpdate(p.docs[0]), 'relay');
    const editors = [p.upper(), p.lower(), q.upper()];
    const docs = [p.docs[0], p.docs[1], third];
    const before = docs.map((doc) => Y.encodeStateVector(doc));
    for (const editor of editors) {
      const at = positionOf(editor, 'あいうえお') + 2;
      enterAt(editor, at);
    }
    const splits = docs.map((doc, i) => Y.encodeStateAsUpdate(doc, before[i]));
    // 分割を 1 つずつ受け取る（2 つ目で 2 重の写しを消し、3 つ目でもう一度選ぶ）
    docs.forEach((doc, i) => {
      splits.forEach((update, j) => {
        if (i !== j) Y.applyUpdate(doc, update, 'relay');
      });
    });
    for (let round = 0; round < 4; round += 1) {
      for (const to of docs) {
        for (const from of docs) {
          if (to !== from) Y.applyUpdate(to, Y.encodeStateAsUpdate(from), 'relay');
        }
      }
    }
    await flushPromises();
    // 3 人目が初めから持っていた段落「か」は除いて比べる
    const got = editors.map((editor) => texts(editor).join('').replace('か', ''));
    expect(got).toEqual(['あいうえお', 'あいうえお', 'あいうえお']);
  });

  it('残した写しが要素ごと消えて gc された後に次の分割が届いても、前に消した写しを選び直して字を消さない', async () => {
    const p = await pair('あ\n', 'none', [1, 2]);
    const leaf = liveLeaves(p.docs[0].getXmlFragment(COLLAB_FIELD).get(0) as Y.XmlElement)[0]!;
    const { writers, send } = gcWriters(p);
    // 2 人が同時に写し、受け手が片方を消す
    const copies = writers.map((doc) => copyToFront(doc, leaf, false));
    for (const doc of writers) await send(doc);
    expect(texts(p.upper()).join('')).toBe('あ');
    const kept = copies.findIndex((id) => Y.getItem(p.docs[0].store, id).deleted === false);
    const writer = writers[kept]!;
    Y.applyUpdate(writer, Y.encodeStateAsUpdate(p.docs[0]));
    // 残った写しを、テキストごと消す分割でもう一度写す。受け手では、残した写しが gc される
    const second = copyToFront(writer, copies[kept]!, true);
    await send(writer);
    expect(Y.getItem(p.docs[0].store, copies[kept]!)).toBeInstanceOf(Y.GC);
    copyToFront(writer, second, false);
    await send(writer);
    expect(texts(p.upper()).join('')).toBe('あ');
  });

  it.each([false, true])(
    '消した方の写しが段落ごと消えて gc された後の分割でも、残った写しへ同時に打った字と、そこから引く行き先は、写した先へ移る（テキストごと消す分割: %s）',
    async (whole) => {
      const p = await pair('あ\n', 'none', [1, 2]);
      const leaf = liveLeaves(p.docs[0].getXmlFragment(COLLAB_FIELD).get(0) as Y.XmlElement)[0]!;
      const { writers, send } = gcWriters(p);
      const copies = writers.map((doc) => copyToFront(doc, leaf, false));
      for (const doc of writers) await send(doc);
      const kept = copies.findIndex((id) => Y.getItem(p.docs[0].store, id).deleted === false);
      const [writer, loser] = [writers[kept]!, writers[1 - kept]!];
      // 字の消えた方の段落を消す。受け手では、消した方の写しが gc される
      Y.applyUpdate(loser, Y.encodeStateAsUpdate(p.docs[0]));
      const fragment = loser.getXmlFragment(COLLAB_FIELD);
      const text = (Y.getItem(loser.store, copies[1 - kept]!) as Y.Item).parent as Y.XmlText;
      fragment.delete(fragment.toArray().indexOf(text.parent as Y.XmlElement), 1);
      await send(loser);
      expect(Y.getItem(p.docs[0].store, copies[1 - kept]!)).toBeInstanceOf(Y.GC);
      Y.applyUpdate(writer, Y.encodeStateAsUpdate(p.docs[0]));
      // テキストごと消す分割では、同時に打った字が親ごと消える。テキストを残す分割では、写した範囲の後ろに残る
      p.upper().commands.insertContentAt(positionOf(p.upper(), 'あ') + 1, 'x');
      // テキストごと消す分割は、段落を丸ごと写した形（後ろに残る葉が無い）
      const second = copyToFront(writer, copies[kept]!, whole, whole);
      await send(writer);
      // カーソルと範囲選択の端は、消えた葉からこの関数で写した先を引く
      expect(follow(p.docs[0], copies[kept]!)).toEqual(second);
      if (whole) expect(blocks(p.upper())).toContain('あx');
    },
  );

  it('残す側の写しの先が gc で決められない状態を取り直しても、消す側の写しへ打った字は、生きている写しへ移る', async () => {
    const p = await pair('あ\n', 'none', [1, 2]);
    const leaf = liveLeaves(p.docs[0].getXmlFragment(COLLAB_FIELD).get(0) as Y.XmlElement)[0]!;
    const { writers, send } = gcWriters(p);
    const [front, back] = writers as [Y.Doc, Y.Doc];
    // 受け手は前半の写し（種類の違いで消す側）だけを受け、そこへ打つ
    const mine = copyToFront(front, leaf, false);
    await send(front);
    p.upper().commands.insertContentAt(positionOf(p.upper(), 'あ') + 1, 'x');
    // 相手は後半の写し（残す側）を作り、それを 2 回、前半の写しにする。元のテキストと片方の段落は消す
    let kept = leaf;
    back.transact(() => {
      const fragment = back.getXmlFragment(COLLAB_FIELD);
      const block = new Y.XmlElement('paragraph');
      const text = new Y.XmlText();
      fragment.insert(fragment.length, [block]);
      block.insert(0, [text]);
      text.insert(0, 'あ');
      kept = liveLeaves(block)[0]!;
      ((Y.getItem(back.store, leaf) as Y.Item).parent as Y.XmlText).delete(0, 1);
      pushRecord(back, [
        { head: false, tail: true, runs: [[leaf.client, leaf.clock, kept.clock, 1]] },
      ]);
    });
    const gone = copyToFront(back, kept, false);
    const live = copyToFront(back, kept, true);
    const fragment = back.getXmlFragment(COLLAB_FIELD);
    const text = (Y.getItem(back.store, gone) as Y.Item).parent as Y.XmlText;
    fragment.delete(fragment.toArray().indexOf(text.parent as Y.XmlElement), 1);
    await send(back);
    expect(Y.getItem(p.docs[0].store, kept)).toBeInstanceOf(Y.GC);
    expect(Y.getItem(p.docs[0].store, gone)).toBeInstanceOf(Y.GC);
    // カーソルと範囲選択の端は、消えた葉からこの関数で写した先を引く
    expect(follow(p.docs[0], mine)).toEqual(live);
    expect(blocks(p.upper()).filter(Boolean)).toEqual(['あx']);
  });

  it('2 重の写しの片方の先が gc で決められなくても、範囲選択の両端は同じ写しの枝へ移る', async () => {
    const p = await pair('あいう\n', 'none', [1, 2]);
    const base = p.docs[0].getXmlFragment(COLLAB_FIELD).get(0) as Y.XmlElement;
    const [, left, right] = liveLeaves(base) as [Y.ID, Y.ID, Y.ID];
    const at = positionOf(p.upper(), 'あいう');
    p.upper().commands.setTextSelection({ from: at + 1, to: at + 3 });
    const { writers, send } = gcWriters(p);
    // 2 人が同時に「いう」を後半の写しにする。字ごとに別のテキストへ写す
    const copies = writers.map((doc) => {
      let to: Y.ID[] = [];
      doc.transact(() => {
        const fragment = doc.getXmlFragment(COLLAB_FIELD);
        const block = new Y.XmlElement('paragraph');
        const parts = [new Y.XmlText(), new Y.XmlText()];
        fragment.insert(1, [block]);
        block.insert(0, parts);
        parts[0]!.insert(0, 'い');
        parts[1]!.insert(0, 'う');
        to = liveLeaves(block);
        ((Y.getItem(doc.store, left) as Y.Item).parent as Y.XmlText).delete(1, 2);
        pushRecord(doc, [
          {
            head: false,
            tail: true,
            runs: [
              [left.client, left.clock, to[0]!.clock, 1],
              [right.client, right.clock, to[1]!.clock, 1],
            ],
          },
        ]);
      });
      return to as [Y.ID, Y.ID];
    });
    const [first, last] = writers as [Y.Doc, Y.Doc];
    Y.applyUpdate(last, Y.encodeStateAsUpdate(first));
    // 文書の後ろにある写し（右端が並びで選ぶ方）の「い」を、テキストごと消す分割でもう一度写す
    const fragment = last.getXmlFragment(COLLAB_FIELD);
    const blocks = fragment.toArray() as Y.XmlElement[];
    const kept = copies.findLast(([, to]) =>
      liveLeaves(blocks.at(-1)!).some((id) => Y.compareIDs(id, to)),
    )!;
    let again = kept[0];
    last.transact(() => {
      const block = new Y.XmlElement('paragraph');
      const text = new Y.XmlText();
      fragment.insert(fragment.length - 1, [block]);
      block.insert(0, [text]);
      text.insert(0, 'い');
      again = liveLeaves(block)[0]!;
      blocks.at(-1)!.delete(0, 1);
      pushRecord(last, [
        { head: true, tail: false, runs: [[kept[0].client, kept[0].clock, again.clock, 1]] },
      ]);
    });
    await send(last);
    expect(Y.getItem(p.docs[0].store, kept[0])).toBeInstanceOf(Y.GC);
    const { state } = p.upper();
    expect(state.doc.textBetween(state.selection.from, state.selection.to)).toBe('いう');
    expect(followPair(p.docs[0], left, right)?.from).toEqual(again);
  });

  /** froms の字を 1 字ずつ別のテキストに入れた段落を at の位置へ足し、写しとして記録する */
  const copyApart = (doc: Y.Doc, at: number, froms: Y.ID[], front: boolean) => {
    const block = new Y.XmlElement('paragraph');
    doc.getXmlFragment(COLLAB_FIELD).insert(at, [block]);
    block.insert(
      0,
      froms.map(() => new Y.XmlText()),
    );
    (block.toArray() as Y.XmlText[]).forEach((text, i) => text.insert(0, 'いう'[i]!));
    const to = liveLeaves(block);
    pushRecord(doc, [
      {
        head: front,
        tail: !front,
        runs: froms.map((from, i) => [from.client, from.clock, to[i]!.clock, 1]),
      },
    ]);
    return { block, to };
  };
  /**
   * 「あいう」の「いう」を選んだ受け手が、同じ種類の写しが残った gc 後の状態を 1 回で取り直す。
   * B の枝は、もう一度写した「い」（後ろに他の人の x）だけ、C の枝は「う」だけが生きている。
   * whole なら、両端とも生きている D の枝がある
   */
  const takeBranches = async (backward: boolean, whole: boolean) => {
    const p = await pair('あいう\n', 'none', [1, 2]);
    const editor = p.upper();
    const base = p.docs[0].getXmlFragment(COLLAB_FIELD).get(0) as Y.XmlElement;
    const [, left, right] = liveLeaves(base) as [Y.ID, Y.ID, Y.ID];
    const at = positionOf(editor, 'あいう');
    const ends = backward ? [at + 3, at + 1] : [at + 1, at + 3];
    editor.view.dispatch(
      editor.state.tr.setSelection(TextSelection.create(editor.state.doc, ends[0]!, ends[1])),
    );
    const { writers, send } = gcWriters(p);
    const writer = writers[0]!;
    writer.transact(() => {
      const b = copyApart(writer, 1, [left, right], false);
      const c = copyApart(writer, 2, [left, right], false);
      if (whole) copyApart(writer, 3, [left, right], false);
      ((Y.getItem(writer.store, left) as Y.Item).parent as Y.XmlText).delete(1, 2);
      const again = copyApart(writer, 1, [b.to[0]!], true);
      const typed = new Y.XmlText();
      again.block.insert(1, [typed]);
      typed.insert(0, 'x');
      b.block.delete(0, 2);
      c.block.delete(0, 1);
    });
    await send(writer);
    expect(blocks(editor).filter(Boolean)).toEqual(['あ', 'いx', 'う', ...(whole ? ['いう'] : [])]);
    return editor;
  };

  it.each([false, true])(
    '同じ種類の写しが 3 つ残り、両端のそろう写しが 1 つだけなら、範囲選択はその写しへ移り、置き換えても他の人の字を消さない（逆向きの選択: %s）',
    async (backward) => {
      const editor = await takeBranches(backward, true);
      const { selection, doc } = editor.state;
      expect(doc.textBetween(selection.from, selection.to, '|')).toBe('いう');
      expect(selection.anchor > selection.head).toBe(backward);
      editor.commands.insertContent('z');
      expect(blocks(editor).filter(Boolean)).toEqual(['あ', 'いx', 'う', 'z']);
    },
  );

  it.each([false, true])(
    '同じ種類の写しのどれにも両端がそろわなければ、範囲選択はカーソルになり、打っても何も置き換えない（逆向きの選択: %s）',
    async (backward) => {
      const editor = await takeBranches(backward, false);
      expect(editor.state.selection.empty).toBe(true);
      editor.commands.insertContent('z');
      expect(blocks(editor).join('').replace('z', '')).toBe('あいxう');
    },
  );

  it('段落が分かれない変更では記録を書かない', async () => {
    const p = await pair('あいうえお\n', 'none');
    p.upper().commands.insertContentAt(3, 'x');
    p.upper().commands.setTextSelection(7);
    press(p.upper(), 'Enter');
    p.upper().commands.deleteRange({ from: 1, to: 3 });
    expect(p.docs[0].getArray(MOVES_FIELD).length).toBe(0);
  });

  it('記録の入った状態を読み込んでも、取り直しても、字は消えない', async () => {
    const p = await pair('あいうえお\n', 'none');
    p.lower().commands.deleteRange({ from: 4, to: 5 });
    p.lower().commands.insertContentAt(5, 'y');
    enterAt(p.upper(), 3);
    p.relay();
    await flushPromises();
    expect(blocks(p.upper())).toEqual(['あい', 'うおy']);
    const state = Y.encodeStateAsUpdate(p.docs[0]);

    // 別の文書を開いているエディタへ、記録ごと読み込む（初回の読み込みに当たる）
    const fresh = await pair('かきく\n', 'none');
    for (const doc of fresh.docs) Y.applyUpdate(doc, state, 'relay');
    fresh.relay();
    await flushPromises();
    expect(both(fresh).map((got) => got.sort())).toEqual([
      ['あい', 'うおy', 'かきく'],
      ['あい', 'うおy', 'かきく'],
    ]);
    // 同じ状態をもう一度取り直す
    for (const doc of [...fresh.docs, ...p.docs]) Y.applyUpdate(doc, state, 'relay');
    fresh.relay();
    p.relay();
    await flushPromises();
    expect(both(fresh).map((got) => got.sort())).toEqual([
      ['あい', 'うおy', 'かきく'],
      ['あい', 'うおy', 'かきく'],
    ]);
    expect(both(p)).toEqual([
      ['あい', 'うおy'],
      ['あい', 'うおy'],
    ]);
  });

  it('形の合わない記録を他の人が書いても、例外を投げず、字を消さない', async () => {
    const p = await pair('あいうえお\n', 'none');
    p.lower().commands.deleteRange({ from: 4, to: 5 });
    const other = new Y.Doc();
    createdDocs.push(other);
    Y.applyUpdate(other, Y.encodeStateAsUpdate(p.docs[0]));
    const text = firstText(other);
    const [client, clock] = [text._start!.id.client, text._start!.id.clock];
    other.getArray(MOVES_FIELD).push([
      null,
      'x',
      { at: 0 },
      { at: 0, blocks: 'x' },
      { at: 0, blocks: [null] },
      { at: 0, blocks: [{ head: true, tail: true, runs: 'x' }] },
      { at: 0, blocks: [{ head: true, tail: true, runs: [[client, clock, 0]] }] },
      { at: 0, blocks: [{ head: true, tail: true, runs: [[client, clock, 0, 'x']] }] },
      { at: 0, blocks: [{ head: true, tail: true, runs: [[client, clock, 0, -1]] }] },
      { at: 0, blocks: [{ head: true, tail: true, runs: [[client, clock, 0, 2 ** 40]] }] },
      // 形は合うが、届いていない item を指す
      { at: 0, blocks: [{ head: true, tail: true, runs: [[client + 1, 99, 99, 5]] }] },
      { at: 0, blocks: [{ head: 1, tail: true, runs: [[client, clock, 0, 5]] }] },
    ]);
    const error = vi.spyOn(console, 'error').mockImplementation(() => {});
    for (const doc of p.docs) Y.applyUpdate(doc, Y.encodeStateAsUpdate(other), 'relay');
    p.relay();
    await flushPromises();
    expect(error).not.toHaveBeenCalled();
    error.mockRestore();
    expect(both(p)).toEqual([['あいうお'], ['あいうお']]);
    // 壊れた記録があっても、その後の分割は当て直される
    p.lower().commands.insertContentAt(5, 'y');
    enterAt(p.upper(), 3);
    p.relay();
    await flushPromises();
    expect(both(p)).toEqual([
      ['あい', 'うおy'],
      ['あい', 'うおy'],
    ]);
  });

  it('変換中（IME）の人の字は、分割を受けても動かさず、確定の後に後半へ移す', async () => {
    const p = await pair('あいうえお\n', 'none');
    p.lower().commands.insertContentAt(6, 'y');
    p.lower().view.dom.dispatchEvent(new CompositionEvent('compositionstart'));
    expect(p.lower().view.composing).toBe(true);
    enterAt(p.upper(), 3);
    p.deliver(1);
    await flushPromises();
    // 元の段落（前半）に残ったまま
    expect(blocks(p.lower())).toEqual(['あいy', 'うえお']);
    p.lower().view.dom.dispatchEvent(new CompositionEvent('compositionend'));
    await new Promise((resolve) => setTimeout(resolve, 80));
    p.relay();
    await flushPromises();
    expect(both(p)).toEqual([
      ['あい', 'うえおy'],
      ['あい', 'うえおy'],
    ]);
  });
});

describe('DocumentEditor: 分割の記録（境界）', () => {
  it('変換中（IME）でも、要素ごと写されて消えた字は待たずに写しへ移す', async () => {
    const p = await pair(`あい${IMAGE}うえ\n`, 'none');
    keepLastText(p, 0);
    p.lower().commands.insertContentAt(2, 'x');
    p.lower().view.dom.dispatchEvent(new CompositionEvent('compositionstart'));
    expect(p.lower().view.composing).toBe(true);
    enterAt(p.upper(), positionOf(p.upper(), 'う'));
    p.deliver(1);
    await flushPromises();
    expect(inlines(p.lower())).toEqual(['あxい画', 'うえ']);
    p.lower().view.dom.dispatchEvent(new CompositionEvent('compositionend'));
    await new Promise((resolve) => setTimeout(resolve, 80));
    p.relay();
    await flushPromises();
    expect([inlines(p.upper()), inlines(p.lower())]).toEqual([
      ['あxい画', 'うえ'],
      ['あxい画', 'うえ'],
    ]);
  });

  it('長い段落を分けても、記録を書くときに写し先の段落の葉を読み直すのは段落ごとに 1 回', async () => {
    const half = 'あ'.repeat(30_000);
    const p = await pair(`${half}${half}\n`, 'none');
    // 段落の葉は liveLeaves が要素の toArray から数える。葉ごとに読み直すと 3 万回を越える
    const reads = vi.spyOn(Y.XmlElement.prototype, 'toArray');
    try {
      enterAt(p.upper(), half.length + 1);
      expect(reads.mock.calls.length).toBeLessThan(100);
    } finally {
      reads.mockRestore();
    }
    expect(p.docs[0].getArray(MOVES_FIELD).length).toBe(1);
    expect(texts(p.upper()).map((text) => text.length)).toEqual([half.length, half.length]);
  }, 120_000);

  it('記録を足すときに、自分の古い記録は 10 分で、他の人の記録は 1 日の余裕を足してから消す', () => {
    const [mine, theirs] = [new Y.Doc(), new Y.Doc()];
    mine.clientID = 2;
    theirs.clientID = 1;
    createdDocs.push(mine, theirs);
    const block = (clock: number) => [
      { head: true, tail: true, runs: [[1, clock, 0, 1]] as [number, number, number, number][] },
    ];
    pushRecord(mine, block(0));
    pushRecord(theirs, block(1));
    Y.applyUpdate(mine, Y.encodeStateAsUpdate(theirs));
    const clocks = () =>
      mine
        .getArray<{ blocks: { runs: number[][] }[] }>(MOVES_FIELD)
        .toArray()
        .map((record) => record.blocks[0]!.runs[0]![1])
        .sort();
    const start = new Date().getTime();
    vi.useFakeTimers({ toFake: ['Date'] });
    try {
      // 時計の進んだ人でも、書かれて間もない他の人の記録は消さない
      vi.setSystemTime(start + 11 * 60_000);
      pushRecord(mine, block(2));
      expect(clocks()).toEqual([1, 2]);
      // 閉じた接続の記録も、1 日と 10 分を過ぎれば消える
      vi.setSystemTime(start + MOVE_TTL_MS + OTHERS_GRACE_MS + 60_000);
      pushRecord(mine, block(3));
      expect(clocks()).toEqual([3]);
    } finally {
      vi.useRealTimers();
    }
  });

  it('読み手が捨てる大きさの記録は書かない', () => {
    const doc = new Y.Doc();
    createdDocs.push(doc);
    for (const length of [100_000, 100_001]) {
      pushRecord(doc, [{ head: true, tail: true, runs: [[1, 0, 0, length]] }]);
    }
    expect(doc.getArray(MOVES_FIELD).length).toBe(1);
  });
});

/** 文書が出した更新（中継で受けた分を除く） */
const outgoing = (doc: Y.Doc) => {
  const out: Uint8Array[] = [];
  doc.on('update', (update: Uint8Array, origin: unknown) => {
    if (origin !== 'relay') out.push(update);
  });
  return out;
};

/** p の文書を持つ 3 人目。別の組の上の人を使う。初めから持っている段落「か」は比べるときに除く */
const third = async (p: Pair) => {
  const q = await pair('か\n', 'none', [3, 4]);
  Y.applyUpdate(q.docs[0], Y.encodeStateAsUpdate(p.docs[0]), 'relay');
  await flushPromises();
  return { editor: q.upper, doc: q.docs[0] };
};

const syncAll = async (docs: Y.Doc[]) => {
  for (let round = 0; round < 4; round += 1) {
    for (const to of docs) {
      for (const from of docs) {
        if (to !== from) Y.applyUpdate(to, Y.encodeStateAsUpdate(from), 'relay');
      }
    }
  }
  await flushPromises();
};

const withoutKa = (editor: Editor) => inlines(editor).filter((text) => text !== 'か');

describe('DocumentEditor: 分割の当て直しは、変更をした本人だけが行う', () => {
  it.each([
    ['入力の更新で埋める', false, false],
    ['状態の取り直しで埋める', true, false],
    ['受け手が後半の字を先に消していた', false, true],
  ] as const)(
    '分割の削除だけが先に当たっても、受け手は消していない字の写しを消さない（%s）',
    async (_name, resync, deletes) => {
      const p = await pair('あいうえお\n', 'none');
      const sent = outgoing(p.docs[0]);
      if (deletes) p.lower().commands.deleteRange({ from: 5, to: 6 });
      p.upper().commands.insertContentAt(1, 'z');
      enterAt(p.upper(), 4);
      expect(sent).toHaveLength(2);
      const received = outgoing(p.docs[1]);
      // 分割の更新は入力の更新に続くので、item は保留になり、削除だけが当たる
      Y.applyUpdate(p.docs[1], sent[1]!, 'relay');
      await flushPromises();
      expect(blocks(p.lower())).toEqual(['あい']);
      Y.applyUpdate(p.docs[1], resync ? Y.encodeStateAsUpdate(p.docs[0]) : sent[0]!, 'relay');
      await flushPromises();
      // 消した本人の当て直しは、届く順に依らない
      expect(received).toHaveLength(deletes ? 1 : 0);
      p.relay();
      await flushPromises();
      const want = ['zあい', deletes ? 'うえ' : 'うえお'];
      expect(both(p)).toEqual([want, want]);
    },
  );

  it('字を消していない人は写しを消さず、消した本人が分割を受けて消す', async () => {
    const p = await pair('あいうえお\n', 'none');
    const c = await third(p);
    const [fromA, fromB, fromC] = [p.docs[0], p.docs[1], c.doc].map(outgoing);
    p.lower().commands.deleteRange({ from: 5, to: 6 });
    enterAt(p.upper(), 3);
    // 3 人目は、削除を先に受けてから分割を受ける
    Y.applyUpdate(c.doc, fromB![0]!, 'relay');
    Y.applyUpdate(c.doc, fromA![0]!, 'relay');
    await flushPromises();
    expect(fromC).toHaveLength(0);
    expect(withoutKa(c.editor())).toEqual(['あい', 'うえお']);
    p.relay();
    await flushPromises();
    await syncAll([p.docs[0], p.docs[1], c.doc]);
    for (const editor of [p.upper(), p.lower(), c.editor()]) {
      expect(withoutKa(editor)).toEqual(['あい', 'うえ']);
    }
  });

  it('エディタを同じ Y.Doc で作り直した後に届いた分割でも、作り直す前に消した字の写しが消える', async () => {
    const p = await pair('あいうえお\n', 'none');
    p.lower().commands.deleteRange({ from: 5, to: 6 });
    await p.reopen(1);
    enterAt(p.upper(), 3);
    p.relay();
    await flushPromises();
    expect(both(p)).toEqual([
      ['あい', 'うえ'],
      ['あい', 'うえ'],
    ]);
  });

  it('3 人目が元の字を消していて、2 件の分割をまとめて受けると、その字の写しが全部消える', async () => {
    const p = await pair('あいうえお\n', 'none', [1, 2]);
    const c = await third(p);
    const docs = [p.docs[0], p.docs[1], c.doc];
    const before = docs.map((doc) => Y.encodeStateVector(doc));
    enterAt(p.upper(), 3);
    enterAt(p.lower(), 3);
    const at = positionOf(c.editor(), 'お');
    c.editor().commands.deleteRange({ from: at, to: at + 1 });
    const splits = [0, 1].map((i) => Y.encodeStateAsUpdate(docs[i]!, before[i]));
    Y.applyUpdate(c.doc, Y.mergeUpdates(splits), 'relay');
    await flushPromises();
    await syncAll(docs);
    for (const editor of [p.upper(), p.lower(), c.editor()]) {
      expect(withoutKa(editor).join('')).toBe('あいうえ');
    }
  });
});

describe('DocumentEditor: 親の要素ごと消えた字', () => {
  it('分割の削除だけが先に当たり、記録が後から届いても、同時に打った字は写しに残る', async () => {
    const p = await pair(`あい${IMAGE}うえ\n`, 'none');
    keepLastText(p, 0);
    const sent = outgoing(p.docs[0]);
    p.lower().commands.insertContentAt(2, 'x');
    p.upper().commands.insertContentAt(positionOf(p.upper(), 'え') + 1, 'z');
    enterAt(p.upper(), positionOf(p.upper(), 'う'));
    expect(sent).toHaveLength(2);
    // 前半のテキストごと消す削除だけが当たる。写しと記録は、入力の更新が届くまで保留になる
    Y.applyUpdate(p.docs[1], sent[1]!, 'relay');
    await flushPromises();
    expect(inlines(p.lower())).toEqual(['うえ']);
    Y.applyUpdate(p.docs[1], sent[0]!, 'relay');
    await flushPromises();
    p.relay();
    await flushPromises();
    expect([inlines(p.upper()), inlines(p.lower())]).toEqual([
      ['あxい画', 'うえz'],
      ['あxい画', 'うえz'],
    ]);
  });

  it('移した後に、その字ごと消していた別の人が記録を受けると、移した先が消える', async () => {
    const p = await pair(`あい${IMAGE}うえ\n`, 'none');
    const c = await third(p);
    keepLastText(p, 0);
    const fromB = outgoing(p.docs[1]);
    p.lower().commands.insertContentAt(2, 'x');
    // 3 人目は字を受け取って消す。上の人は、その字を見ないまま分ける
    Y.applyUpdate(c.doc, fromB[0]!, 'relay');
    await flushPromises();
    const at = positionOf(c.editor(), 'x');
    c.editor().commands.deleteRange({ from: at, to: at + 1 });
    enterAt(p.upper(), positionOf(p.upper(), 'う'));
    p.deliver(1);
    await flushPromises();
    expect(inlines(p.lower())).toEqual(['あxい画', 'うえ']);
    await syncAll([p.docs[0], p.docs[1], c.doc]);
    for (const editor of [p.upper(), p.lower(), c.editor()]) {
      expect(withoutKa(editor)).toEqual(['あい画', 'うえ']);
    }
  });
});

describe('DocumentEditor: 移した字の取り消し', () => {
  it.each(['入力から 500 ms を越えて分割が届く', 'IME の確定の後に移す'] as const)(
    '%s 場合も、1 回の取り消しで消え、やり直すと写した先の段落へ戻る',
    async (when) => {
      const ime = when === 'IME の確定の後に移す';
      const p = await pair('あいうえお\n', 'none');
      const settle = async () => {
        p.relay();
        await flushPromises();
      };
      p.lower().commands.insertContentAt(6, 'y');
      if (ime) p.lower().view.dom.dispatchEvent(new CompositionEvent('compositionstart'));
      enterAt(p.upper(), 3);
      // 取り消しの単位をまとめる時間（500 ms）を越えさせる
      vi.useFakeTimers({ toFake: ['Date'] });
      try {
        vi.setSystemTime(new Date().getTime() + 5_000);
        await settle();
        if (ime) {
          expect(blocks(p.lower())).toEqual(['あいy', 'うえお']);
          p.lower().view.dom.dispatchEvent(new CompositionEvent('compositionend'));
          await new Promise((resolve) => setTimeout(resolve, 80));
          await settle();
        }
        const moved = [
          ['あい', 'うえおy'],
          ['あい', 'うえおy'],
        ];
        const gone = [
          ['あい', 'うえお'],
          ['あい', 'うえお'],
        ];
        expect(both(p)).toEqual(moved);
        p.lower().commands.undo();
        await settle();
        expect(both(p)).toEqual(gone);
        p.lower().commands.redo();
        await settle();
        expect(both(p)).toEqual(moved);
        p.lower().commands.undo();
        await settle();
        expect(both(p)).toEqual(gone);
      } finally {
        vi.useRealTimers();
      }
    },
  );
});

// 新しい要素の並びは client ID の大小で決まり、どちらの写しが残るかも変わるので、両方の順で確かめる
describe.each([
  [1, 2],
  [2, 1],
] as const)('DocumentEditor: 2 重の写しで消す側の段落（client ID = %i, %i）', (...ids) => {
  const split = async (tail: boolean) => {
    const p = await pair('abcde\n', 'none', [...ids]);
    if (tail) for (const who of [0, 1] as const) keepTail(p, who);
    enterAt(p.upper(), 3);
    enterAt(p.lower(), 3);
    return p;
  };
  const settled = async (p: Pair) => {
    p.relay();
    await flushPromises();
    expect(texts(p.lower())).toEqual(texts(p.upper()));
    // 消した側の段落は空で残る。字だけの段落は残らない
    return texts(p.upper()).filter(Boolean);
  };

  it.each([
    ['後半の写しの途中', false, 6, ['ab', 'cxde']],
    ['後半の写しの末尾', false, 8, ['ab', 'cdex']],
    ['前半の写しの途中', true, 2, ['axb', 'cde']],
  ] as const)('%s へ打った字は、残す側の同じ位置へ移る', async (_name, tail, at, want) => {
    const p = await split(tail);
    p.upper().commands.insertContentAt(at, 'x');
    expect(await settled(p)).toEqual(want);
  });

  it('3 人目が元の段落へ打った字は、2 件の分割を束ねて受けても、残す側の同じ位置へ移る', async () => {
    const p = await pair('abcde\n', 'none', [...ids]);
    const c = await third(p);
    const docs = [p.docs[0], p.docs[1], c.doc];
    const before = docs.map((doc) => Y.encodeStateVector(doc));
    enterAt(p.upper(), 3);
    enterAt(p.lower(), 3);
    c.editor().commands.insertContentAt(positionOf(c.editor(), 'de'), 'x');
    const splits = [0, 1].map((i) => Y.encodeStateAsUpdate(docs[i]!, before[i]));
    Y.applyUpdate(c.doc, Y.mergeUpdates(splits), 'relay');
    await flushPromises();
    await syncAll(docs);
    for (const editor of [p.upper(), p.lower(), c.editor()]) {
      expect(withoutKa(editor).filter(Boolean)).toEqual(['ab', 'cxde']);
    }
  });

  it('自分の写しの 2 字を選んだまま相手の分割を受けて打つと、選んだ字だけが置き換わる', async () => {
    const p = await split(false);
    p.upper().commands.setTextSelection({ from: 6, to: 8 });
    await settled(p);
    p.upper().commands.insertContent('X');
    expect(await settled(p)).toEqual(['ab', 'cX']);
  });

  it('自分の写しにカーソルを置いたまま相手の分割を受けて打つと、残す側の同じ位置に入る', async () => {
    const p = await split(false);
    p.upper().commands.setTextSelection(6);
    await settled(p);
    p.upper().commands.insertContent('X');
    p.upper().commands.insertContent('Y');
    expect(await settled(p)).toEqual(['ab', 'cXYde']);
  });
});

const ORIGINAL = 'あいうえおかきくけこ';
const FUZZ_SEEDS = Number(process.env.COLLAB_FUZZ_SEEDS ?? 20);

describe.each([`${ORIGINAL}\n`, `- ${ORIGINAL}\n`])(
  'DocumentEditor: 乱数の同時編集 %s',
  (markdown) => {
    it('字が増えも戻りも消えもせず、元の字の順も変わらない', async () => {
      const bad: string[] = [];
      for (let seed = 1; seed <= FUZZ_SEEDS; seed += 1) {
        const random = rng(seed);
        const p = await pair(markdown, 'none');
        // 種の半分では、後半の要素を残す分割を通す。3 つに 1 つは束ねて、3 つに 1 つは逆順に届ける
        const tails = seed % 2 === 0;
        if (tails) for (const who of [0, 1] as const) keepTail(p, who);
        const merged = seed % 3 === 0 || (seed % 3 === 1 && 'reversed');
        const alive = new Set(ORIGINAL);
        const dead = new Set<string>();
        let next = 0x4e00;
        const log: string[] = [];
        for (let round = 0; round < 5; round += 1) {
          for (const [who, editor] of [p.upper(), p.lower()].entries()) {
            const ops = 1 + Math.floor(random() * 3);
            for (let n = 0; n < ops; n += 1) {
              const spots: number[] = [];
              editor.state.doc.descendants((node, pos) => {
                if (!node.isTextblock) return;
                for (let i = 0; i <= node.content.size; i += 1) spots.push(pos + 1 + i);
              });
              const at = spots[Math.floor(random() * spots.length)]!;
              const $at = editor.state.doc.resolve(at);
              const kind = random();
              if (kind < 0.4) {
                const char = String.fromCodePoint(next);
                next += 1;
                alive.add(char);
                editor.commands.insertContentAt(at, char);
                log.push(`${who}+${char}@${at}`);
              } else if (kind < 0.7) {
                const width = Math.min($at.parentOffset, 1 + Math.floor(random() * 3));
                if (width === 0) continue;
                const chars = $at.parent.textContent.slice(
                  $at.parentOffset - width,
                  $at.parentOffset,
                );
                for (const char of chars) dead.add(char);
                editor.commands.deleteRange({ from: at - width, to: at });
                log.push(`${who}-${chars}`);
              } else {
                if ($at.parentOffset === 0 || $at.parentOffset === $at.parent.content.size)
                  continue;
                enterAt(editor, at);
                log.push(`${who}E@${at}`);
              }
            }
          }
          p.relay(merged);
          await flushPromises();
          log.push(`=> ${JSON.stringify(blocks(p.upper()))}`);
        }
        const [a, b] = both(p);
        const text = a!.join('');
        const want = [...alive].filter((char) => !dead.has(char));
        const kept = text
          .split('')
          .filter((char) => ORIGINAL.includes(char))
          .join('');
        const ok =
          JSON.stringify(a) === JSON.stringify(b) &&
          text.length === want.length &&
          want.every((char) => text.includes(char)) &&
          // 後半を残す分割と前半を残す分割が隣の段落で同時に起きると、新しい段落どうしの並びが
          // client ID で決まり、順が入れ替わることがある（残る制限）。順はそれ以外の種で確かめる
          (tails ||
            kept ===
              ORIGINAL.split('')
                .filter((char) => !dead.has(char))
                .join(''));
        if (!ok) bad.push(`seed ${seed}: ${JSON.stringify([a, b])} ${log.join(' ')}`);
        document.body.innerHTML = '';
      }
      expect(bad).toEqual([]);
    }, 600_000);
  },
);
