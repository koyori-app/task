import { afterEach, describe, expect, it, vi } from 'vitest';
import * as Y from 'yjs';

import {
  MOVES_FIELD,
  MOVE_TTL_MS,
  type MoveBlock,
  type MoveRecord,
  REPAIR_ORIGIN,
  blockOf,
  follow,
  heir,
  joinUndo,
  liveLeaves,
  pushRecord,
  userDeleted,
} from '../collab-move';

const docs: Y.Doc[] = [];
afterEach(() => {
  vi.useRealTimers();
  for (const doc of docs.splice(0)) doc.destroy();
});

/** 段落 1 つの文書と、その段落・テキスト */
function paragraph(content: string) {
  const doc = new Y.Doc();
  docs.push(doc);
  const block = new Y.XmlElement('paragraph');
  const text = new Y.XmlText();
  doc.getXmlFragment('default').insert(0, [block]);
  block.insert(0, [text]);
  text.insert(0, content);
  return { doc, block, text };
}

const one = (from: Y.ID, to: Y.ID): MoveBlock => ({
  head: false,
  tail: false,
  runs: [[from.client, from.clock, to.clock, 1]],
});

/** 末尾の字を、新しく入れた字へ写したことにする（元の字を消し、対応を記録する） */
function copyLast({ doc, block, text }: ReturnType<typeof paragraph>) {
  const from = liveLeaves(block).at(-1)!;
  text.insert(text.length, 'x');
  const to = liveLeaves(block).at(-1)!;
  text.delete(text.length - 2, 1);
  pushRecord(doc, [one(from, to)]);
  return to;
}

describe('pushRecord', () => {
  it('ちょうど 10 分前の記録は残し、それより古い記録は消す', () => {
    vi.useFakeTimers();
    const { doc } = paragraph('あ');
    const at = () =>
      doc
        .getArray<MoveRecord>(MOVES_FIELD)
        .toArray()
        .map((record) => record.at);
    const block = one(Y.createID(1, 0), Y.createID(doc.clientID, 0));
    vi.setSystemTime(1_000_000);
    pushRecord(doc, [block]);
    vi.setSystemTime(1_000_001);
    pushRecord(doc, [block]);
    vi.setSystemTime(1_000_000 + MOVE_TTL_MS);
    pushRecord(doc, [block]);
    expect(at()).toEqual([1_000_000, 1_000_001, 1_000_000 + MOVE_TTL_MS]);
    vi.setSystemTime(1_000_001 + MOVE_TTL_MS);
    pushRecord(doc, [block]);
    expect(at()).toEqual([1_000_001, 1_000_000 + MOVE_TTL_MS, 1_000_001 + MOVE_TTL_MS]);
  });

  it('段落が無ければ何も書かない', () => {
    const { doc } = paragraph('あ');
    pushRecord(doc, []);
    expect(doc.getArray(MOVES_FIELD).length).toBe(0);
  });
});

describe('follow', () => {
  it('生きている葉はそのまま返し、消えた葉は記録をたどって生きている写し先を返す', () => {
    const p = paragraph('あい');
    const first = liveLeaves(p.block).at(-1)!;
    expect(follow(p.doc, first)).toEqual(first);
    copyLast(p);
    const last = copyLast(p);
    expect(follow(p.doc, first)).toEqual(last);
    // 写し先が全部消えていれば null
    p.text.delete(p.text.length - 1, 1);
    expect(follow(p.doc, first)).toBeNull();
    // 記録に無く、消えている葉も null。届いていない ID も null
    expect(follow(p.doc, Y.createID(p.doc.clientID + 1, 5))).toBeNull();
  });

  it('たどる回数の上限を越える連鎖では止まる', () => {
    const p = paragraph('あい');
    const first = liveLeaves(p.block).at(-1)!;
    let last = first;
    for (let hop = 0; hop < 32; hop += 1) last = copyLast(p);
    expect(follow(p.doc, first)).toEqual(last);
    copyLast(p);
    expect(follow(p.doc, first)).toBeNull();
  });
});

/** 段落「あ」を持つ文書へ、3 人が同じ字を新しい段落へ写した更新を、渡した順に当てる */
function tripled(fronts: boolean[], order: number[]) {
  const base = paragraph('あ');
  const leaf = liveLeaves(base.block)[0]!;
  const state = Y.encodeStateAsUpdate(base.doc);
  const copies = fronts.map((front, i) => {
    const doc = new Y.Doc();
    docs.push(doc);
    doc.clientID = i + 1;
    Y.applyUpdate(doc, state);
    const fragment = doc.getXmlFragment('default');
    const source = (fragment.get(0) as Y.XmlElement).get(0) as Y.XmlText;
    let to = leaf;
    doc.transact(() => {
      const block = new Y.XmlElement('paragraph');
      const text = new Y.XmlText();
      // 前半の写しは元の段落の前に、後半の写しは後ろに入る
      fragment.insert(front ? 0 : 1, [block]);
      block.insert(0, [text]);
      text.insert(0, 'あ');
      to = liveLeaves(block)[0]!;
      source.delete(0, 1);
      pushRecord(doc, [
        { head: front, tail: !front, runs: [[leaf.client, leaf.clock, to.clock, 1]] },
      ]);
    });
    return { to, front, update: Y.encodeStateAsUpdate(doc, Y.encodeStateVector(base.doc)) };
  });
  const doc = new Y.Doc();
  docs.push(doc);
  Y.applyUpdate(doc, state);
  const heirs = order.map((i) => {
    Y.applyUpdate(doc, copies[i]!.update);
    return heir(doc, leaf);
  });
  return { doc, leaf, copies, heirs };
}

const ORDERS = [
  [0, 1, 2],
  [0, 2, 1],
  [1, 0, 2],
  [1, 2, 0],
  [2, 0, 1],
  [2, 1, 0],
];

describe('heir', () => {
  it.each([
    ['前半の写しが 3 つ', [true, true, true]],
    ['後半の写しが 3 つ', [false, false, false]],
    ['前半の写しが 1 つと後半の写しが 2 つ', [true, false, false]],
    ['前半の写しが 2 つと後半の写しが 1 つ', [true, true, false]],
  ])('%s: 残す写しは届く順に依らず、前に消した写しへ戻らない', (_name, fronts) => {
    const results = ORDERS.map((order) => ({ order, ...tripled(fronts, order) }));
    const kept = results[0]!.heirs[2]!;
    for (const { order, copies, heirs } of results) {
      expect(heirs[2]).toEqual(kept);
      // 3 つ目が届いた後に残るのは、2 つのときに残した写しか、3 つ目の写し
      expect([heirs[1], copies[order[2]!]!.to]).toContainEqual(heirs[2]);
    }
    // 種類が違えば、前半の写しでない方を残す
    const winner = results[0]!.copies.find(({ to }) => Y.compareIDs(to, kept))!;
    expect(winner.front).toBe(fronts.every(Boolean));
  });

  /** 写しの段落を要素ごと消し、写しの item を gc させる */
  const gcCopy = (doc: Y.Doc, to: Y.ID) => {
    const text = (Y.getItem(doc.store, to) as Y.Item).parent as Y.XmlText;
    const fragment = doc.getXmlFragment('default');
    fragment.delete(fragment.toArray().indexOf(text.parent as Y.XmlElement), 1);
    expect(Y.getItem(doc.store, to)).toBeInstanceOf(Y.GC);
  };

  it('同じ種類の写しの片方が gc 済みで残す 1 つを決められなくても、渡した葉の枝を進む', () => {
    const { doc, leaf, copies } = tripled([true, true], [0, 1]);
    gcCopy(doc, copies[0]!.to);
    expect(heir(doc, copies[1]!.to)).toEqual(copies[1]!.to);
    // 根からは、生きている葉に着く枝を進む
    expect(heir(doc, leaf)).toEqual(copies[1]!.to);
    // どの枝も生きていなければ、決められない段で止まる
    gcCopy(doc, copies[1]!.to);
    expect(heir(doc, leaf)).toEqual(leaf);
  });

  it('残す種類の写しの先が gc で決められなくても、消す側の写しから、生きている写しを引く', () => {
    // 前半の写し（消す側）と後半の写し（残す側）。後半の写しを、さらに 2 人が前半の写しにする
    const { doc, leaf, copies } = tripled([true, false], [0, 1]);
    const fragment = doc.getXmlFragment('default');
    const kept = copies[1]!.to;
    const again = [0, 1].map(() => {
      const block = new Y.XmlElement('paragraph');
      const text = new Y.XmlText();
      fragment.insert(0, [block]);
      block.insert(0, [text]);
      text.insert(0, 'あ');
      const to = liveLeaves(block)[0]!;
      pushRecord(doc, [
        { head: true, tail: false, runs: [[kept.client, kept.clock, to.clock, 1]] },
      ]);
      return to;
    });
    gcCopy(doc, kept);
    gcCopy(doc, again[0]!);
    expect(heir(doc, copies[0]!.to)).toEqual(again[1]);
    expect(heir(doc, leaf)).toEqual(again[1]);
    // 決められない段の先がもう一度写されていても、その先の生きている葉まで進む
    const text = (Y.getItem(doc.store, again[1]!) as Y.Item).parent as Y.XmlText;
    const last = copyLast({ doc, block: text.parent as Y.XmlElement, text });
    expect(heir(doc, copies[0]!.to)).toEqual(last);
  });

  it('決められない段では、相手の端が進んだ記録の枝を先に見るので、範囲の両端が別々の写しへ分かれない', () => {
    // 段落「いう」を 2 人が同時に後半の写しにする。字ごとに別のテキストへ写す
    const base = paragraph('いう');
    const [left, right] = liveLeaves(base.block) as [Y.ID, Y.ID];
    const state = Y.encodeStateAsUpdate(base.doc);
    const doc = new Y.Doc();
    docs.push(doc);
    Y.applyUpdate(doc, state);
    const copies = [1, 2].map((client) => {
      const writer = new Y.Doc();
      docs.push(writer);
      writer.clientID = client;
      Y.applyUpdate(writer, state);
      const fragment = writer.getXmlFragment('default');
      let to: Y.ID[] = [];
      writer.transact(() => {
        const block = new Y.XmlElement('paragraph');
        const texts = [new Y.XmlText(), new Y.XmlText()];
        fragment.insert(1, [block]);
        block.insert(0, texts);
        texts[0]!.insert(0, 'い');
        texts[1]!.insert(0, 'う');
        to = liveLeaves(block);
        ((fragment.get(0) as Y.XmlElement).get(0) as Y.XmlText).delete(0, 2);
        pushRecord(writer, [
          {
            head: true,
            tail: true,
            runs: [
              [left.client, left.clock, to[0]!.clock, 1],
              [right.client, right.clock, to[1]!.clock, 1],
            ],
          },
        ]);
      });
      Y.applyUpdate(doc, Y.encodeStateAsUpdate(writer, Y.encodeStateVector(base.doc)));
      return to as [Y.ID, Y.ID];
    });
    // 右端は並びで決まる。その写しの「い」を、テキストごと消す分割でもう一度写す
    const kept = copies.findIndex(([, to]) => Y.compareIDs(to, heir(doc, right)));
    const other = copies[1 - kept]!;
    const [gone] = copies[kept]!;
    const fragment = doc.getXmlFragment('default');
    const block = new Y.XmlElement('paragraph');
    const text = new Y.XmlText();
    fragment.insert(0, [block]);
    block.insert(0, [text]);
    text.insert(0, 'い');
    const again = liveLeaves(block)[0]!;
    pushRecord(doc, [
      { head: true, tail: false, runs: [[gone.client, gone.clock, again.clock, 1]] },
    ]);
    const source = (Y.getItem(doc.store, gone) as Y.Item).parent as Y.XmlText;
    (source.parent as Y.XmlElement).delete(0, 1);
    expect(Y.getItem(doc.store, gone)).toBeInstanceOf(Y.GC);
    // 相手の端を渡さなければ記録の順で枝を選ぶので、渡したときだけ結果が変わる向きを確かめる
    const alone = heir(doc, left);
    const paired = heir(doc, left, heir(doc, right));
    expect(paired).toEqual(again);
    expect([again, other[0]]).toContainEqual(alone);
    // 相手の端の枝が生きていなければ、ほかの生きている枝へ進む
    text.delete(0, 1);
    expect(heir(doc, left, heir(doc, right))).toEqual(other[0]);
  });

  it('前半の写しが gc 済みでも、それ以外の写しがあれば、記録だけでそれを残す', () => {
    const { doc, leaf, copies } = tripled([true, false], [0, 1]);
    gcCopy(doc, copies[0]!.to);
    expect(heir(doc, leaf)).toEqual(copies[1]!.to);
  });
});

describe('follow（2 重の写し）', () => {
  it('消えた写しから根へ戻り、残す側の生きている葉を返す', () => {
    const { doc, leaf, copies, heirs } = tripled([false, false, false], [0, 1, 2]);
    const kept = heirs[2]!;
    // 残す写しのほかを消す（整理の後の形）
    for (const block of doc.getXmlFragment('default').toArray() as Y.XmlElement[]) {
      const [id] = liveLeaves(block);
      if (id && !Y.compareIDs(id, kept)) (block.get(0) as Y.XmlText).delete(0, 1);
    }
    for (const { to } of copies) expect(follow(doc, to)).toEqual(kept);
    expect(follow(doc, leaf)).toEqual(kept);
  });
});

describe('userDeleted', () => {
  it('手元の操作で消した字だけが真になる。自分の分割・当て直し・他の人が消した字は入らない', () => {
    const { doc, block, text } = paragraph('あいうえ');
    const [a, i, u, e] = liveLeaves(block) as [Y.ID, Y.ID, Y.ID, Y.ID];
    expect(userDeleted(doc, a)).toBe(false);
    text.delete(0, 1);
    expect(userDeleted(doc, a)).toBe(true);
    // 自分の分割: 写しと記録を同じトランザクションで書く
    doc.transact(() => {
      text.insert(text.length, 'x');
      const to = liveLeaves(block).at(-1)!;
      text.delete(0, 1);
      pushRecord(doc, [one(i, to)]);
    });
    expect(userDeleted(doc, i)).toBe(false);
    doc.transact(() => text.delete(0, 1), REPAIR_ORIGIN);
    expect(userDeleted(doc, u)).toBe(false);
    const other = new Y.Doc();
    docs.push(other);
    Y.applyUpdate(other, Y.encodeStateAsUpdate(doc));
    const theirs = (other.getXmlFragment('default').get(0) as Y.XmlElement).get(0) as Y.XmlText;
    theirs.delete(0, 1);
    Y.applyUpdate(doc, Y.encodeStateAsUpdate(other));
    expect(text.toString()).toBe('x');
    expect(userDeleted(doc, e)).toBe(false);
  });
});

describe('joinUndo', () => {
  it('移した先を、元の字を打った取り消しの単位へだけ足す。単位が無ければ何もしない', () => {
    const { doc, block, text } = paragraph('あ');
    const undoManager = new Y.UndoManager(text, {
      trackedOrigins: new Set(['me']),
      captureTimeout: 0,
    });
    doc.transact(() => text.insert(1, 'a'), 'me');
    doc.transact(() => text.insert(2, 'b'), 'me');
    const from = liveLeaves(block)[1]!;
    doc.transact(() => {
      text.delete(1, 1);
      text.insert(text.length, 'A');
    }, REPAIR_ORIGIN);
    const to = liveLeaves(block).at(-1)!;
    expect(text.toString()).toBe('あbA');
    joinUndo(undoManager, [
      [from, to],
      // 取り消しの単位に無い字
      [Y.createID(doc.clientID + 1, 0), Y.createID(doc.clientID, 99)],
    ]);
    expect(undoManager.undoStack).toHaveLength(2);
    expect(undoManager.undoStack.map((unit) => Y.isDeleted(unit.insertions, to))).toEqual([
      true,
      false,
    ]);
    expect(
      undoManager.undoStack.some((unit) =>
        Y.isDeleted(unit.insertions, Y.createID(doc.clientID, 99)),
      ),
    ).toBe(false);
    undoManager.undo();
    expect(text.toString()).toBe('あA');
    undoManager.undo();
    expect(text.toString()).toBe('あ');
    undoManager.redo();
    expect(text.toString()).toBe('あA');
    undoManager.destroy();
  });
});

describe('blockOf', () => {
  const copied = (content: string, indexes: number[]) => {
    const { doc, block } = paragraph(content);
    const old = liveLeaves(block);
    const moved = new Map(indexes.map((i) => [i, Y.createID(doc.clientID, 100 + i)]));
    return { made: blockOf(old, moved, doc), old };
  };

  it('後半を写したら tail、前半を写したら head、全部を写したら両方が立つ', () => {
    const tail = copied('あいうえお', [2, 3, 4]);
    expect(tail.made).toEqual({
      head: false,
      tail: true,
      runs: [[tail.old[2]!.client, tail.old[2]!.clock, 102, 3]],
    });
    expect(copied('あいうえお', [0, 1]).made).toMatchObject({ head: true, tail: false });
    expect(copied('あいうえお', [0, 1, 2, 3, 4]).made).toMatchObject({ head: true, tail: true });
    expect(copied('あいうえお', [1, 2]).made).toMatchObject({ head: false, tail: false });
  });

  it('写した葉が無ければ null', () => {
    expect(copied('あいうえお', []).made).toBeNull();
  });

  it('続かない ID は別の run にする', () => {
    const { doc, block } = paragraph('あいう');
    const old = liveLeaves(block);
    const moved = new Map([
      [0, Y.createID(doc.clientID, 100)],
      [1, Y.createID(doc.clientID, 105)],
      [2, Y.createID(doc.clientID, 106)],
    ]);
    expect(blockOf(old, moved, doc)?.runs).toEqual([
      [old[0]!.client, old[0]!.clock, 100, 1],
      [old[1]!.client, old[1]!.clock, 105, 2],
    ]);
  });
});
