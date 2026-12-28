import type { Editor } from '@tiptap/core';
import { Fragment, Slice } from '@tiptap/pm/model';
import { flushPromises } from '@vue/test-utils';
import { describe, expect, it, vi } from 'vitest';
import * as Y from 'yjs';

import { COLLAB_FIELD } from '@/lib/documents/editor/codec';
import { MOVES_FIELD } from '@/lib/documents/editor/collab-move';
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

    it('移す当て直しは取り消せる。消す当て直しは、行った人の取り消しで戻らない', async () => {
      const p = await pair('あいうえお\n', 'none');
      p.lower().commands.insertContentAt(6, 'y');
      enterAt(p.upper(), 3);
      await settle(p);
      expect(both(p)).toEqual([
        ['あい', 'うえおy'],
        ['あい', 'うえおy'],
      ]);
      // 他の人の変更を受けた後の当て直しは、入力とは別の取り消しの単位になることがある。
      // そのときは 1 回目で字が元の段落へ戻り、2 回目で消える
      p.lower().commands.undo();
      await settle(p);
      if (blocks(p.lower()).join('').includes('y')) {
        expect(blocks(p.lower())).toEqual(['あいy', 'うえお']);
        p.lower().commands.undo();
        await settle(p);
      }
      expect(both(p)).toEqual([
        ['あい', 'うえお'],
        ['あい', 'うえお'],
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
  },
);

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

  it('長い段落を分けても、記録を書く時間は字数の 2 乗にならない', async () => {
    const half = 'あ'.repeat(30_000);
    const p = await pair(`${half}${half}\n`, 'none');
    const started = performance.now();
    enterAt(p.upper(), half.length + 1);
    const took = performance.now() - started;
    expect(p.docs[0].getArray(MOVES_FIELD).length).toBe(1);
    expect(texts(p.upper()).map((text) => text.length)).toEqual([half.length, half.length]);
    // 葉ごとに写し先の段落を読み直すと、3 万字 × 3 万字で数秒を越える（直した後は 0.1 秒ほど）
    expect(took).toBeLessThan(2_000);
  }, 120_000);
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
        // 種の半分では、後半の要素を残す分割を通す。3 つに 1 つは束ねて届ける
        const tails = seed % 2 === 0;
        if (tails) for (const who of [0, 1] as const) keepTail(p, who);
        const merged = seed % 3 === 0;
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
