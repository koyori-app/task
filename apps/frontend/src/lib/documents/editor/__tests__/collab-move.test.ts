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
  followPair,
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

/** 葉を 1 字ずつ別のテキストに入れた段落を文書の末尾へ足し、froms の写しとして記録する */
function copyTo(doc: Y.Doc, froms: Y.ID[], front = false) {
  const fragment = doc.getXmlFragment('default');
  const block = new Y.XmlElement('paragraph');
  fragment.insert(fragment.length, [block]);
  block.insert(
    0,
    froms.map(() => new Y.XmlText()),
  );
  for (const text of block.toArray() as Y.XmlText[]) text.insert(0, 'あ');
  const to = liveLeaves(block);
  pushRecord(doc, [
    {
      head: front,
      tail: !front,
      runs: froms.map((from, i) => [from.client, from.clock, to[i]!.clock, 1]),
    },
  ]);
  return to;
}
const textOf = (doc: Y.Doc, id: Y.ID) => (Y.getItem(doc.store, id) as Y.Item).parent as Y.XmlText;
/** copyTo の写しの字を消す。item は残るので、並びは引ける */
const kill = (doc: Y.Doc, id: Y.ID) => textOf(doc, id).delete(0, 1);
/** copyTo の写しの組の、右端（う）の字が生きている */
const isLive = (doc: Y.Doc, pair: Y.ID[]) => textOf(doc, pair[1]!).toString() === 'あ';
/** copyTo の写しの字を、テキストごと消して gc させる。並びを引けなくなる */
const gcLeaf = (doc: Y.Doc, id: Y.ID) => {
  const text = textOf(doc, id);
  const block = text.parent as Y.XmlElement;
  block.delete(block.toArray().indexOf(text), 1);
  expect(Y.getItem(doc.store, id)).toBeInstanceOf(Y.GC);
};
/** 段落「いう」の 2 字を消した文書と、その 2 字（範囲選択の両端） */
function twoEnds() {
  const p = paragraph('いう');
  const [left, right] = liveLeaves(p.block) as [Y.ID, Y.ID];
  p.text.delete(0, 2);
  return { doc: p.doc, left, right };
}

describe('followPair', () => {
  it.each([
    ['B・C・D', [0, 1, 2]],
    ['D・B・C', [2, 0, 1]],
    ['B・D・C', [0, 2, 1]],
  ])(
    '枝が 3 本あり、両端のそろう枝が 1 本だけなら、記録の順（%s）に依らずその枝の組を返す',
    (_name, order) => {
      const { doc, left, right } = twoEnds();
      const made: [Y.ID, Y.ID][] = [];
      for (const i of order) made[i] = copyTo(doc, [left, right]) as [Y.ID, Y.ID];
      const [b, c, d] = made as [[Y.ID, Y.ID], [Y.ID, Y.ID], [Y.ID, Y.ID]];
      // B の枝は、もう一度写した左端だけが生きている。C の枝は右端だけ。D の枝は両端
      const [again] = copyTo(doc, [b[0]], true);
      gcLeaf(doc, b[0]);
      gcLeaf(doc, b[1]);
      gcLeaf(doc, c[0]);
      expect(followPair(doc, left, right)).toEqual({ from: d[0], to: d[1] });
      // D の枝が無ければ、そろう組は無い
      kill(doc, d[0]);
      kill(doc, d[1]);
      expect(follow(doc, left)).toEqual(again);
      expect(follow(doc, right)).toEqual(c[1]);
      expect(followPair(doc, left, right)).toBeNull();
    },
  );

  /** 2 人が「いう」を後半の写しにし、右端が並びで決まる方の「い」を、テキストごと消す分割でもう一度写す */
  function twoBranches() {
    const { doc, left, right } = twoEnds();
    const other = copyTo(doc, [left, right]) as [Y.ID, Y.ID];
    const kept = copyTo(doc, [left, right]) as [Y.ID, Y.ID];
    expect(heir(doc, right)).toEqual(kept[1]);
    const [again] = copyTo(doc, [kept[0]], true) as [Y.ID];
    gcLeaf(doc, kept[0]);
    return { doc, left, right, other, kept, again };
  }

  it('枝が 2 本で、右端が並びで決まれば、左端も同じ記録の写しの先へ進む。そろう組が無ければ null', () => {
    const { doc, left, right, other, kept, again } = twoBranches();
    expect(followPair(doc, left, right)).toEqual({ from: again, to: kept[1] });
    // 右端の決まった枝に左端が残っていなければ、別々の枝にまたがる組は返さない
    kill(doc, again);
    expect(follow(doc, left)).toEqual(other[0]);
    expect(followPair(doc, left, right)).toBeNull();
  });

  it('自分の枝の先が生きていても、相手の端が決まった記録の写しへ進む', () => {
    const { doc, other, kept, again } = twoBranches();
    // 範囲は消す側の写しにあった。その「う」は整理で消え、「い」は前半の写しとしてもう一度写される
    kill(doc, other[1]);
    const [own] = copyTo(doc, [other[0]], true) as [Y.ID];
    kill(doc, other[0]);
    expect(follow(doc, other[0])).toEqual(own);
    expect(followPair(doc, other[0], other[1])).toEqual({ from: again, to: kept[1] });
  });

  it('どの段も残す 1 つが決まれば、両端が別々の記録の写しへ進む組をそのまま返す', () => {
    // 「えお」の前で分けた人（えお を写す）と、「お」の前で分けた人（お を写す）
    const { doc, left, right } = twoEnds();
    const [e, o] = copyTo(doc, [left, right]) as [Y.ID, Y.ID];
    const [last] = copyTo(doc, [right]) as [Y.ID];
    kill(doc, o);
    expect(followPair(doc, left, right)).toEqual({ from: e, to: last });
  });

  it('生きている端は動かさない。系譜に生きている葉の無い端は null にし、相手は follow と同じ葉を返す', () => {
    const p = paragraph('あい');
    const [first, second] = liveLeaves(p.block) as [Y.ID, Y.ID];
    expect(followPair(p.doc, first, second)).toEqual({ from: first, to: second });
    expect(followPair(p.doc, null, second)).toEqual({ from: null, to: second });
    const copied = copyLast(p);
    expect(followPair(p.doc, first, second)).toEqual({ from: first, to: copied });
    p.text.delete(0, 1);
    expect(followPair(p.doc, first, second)).toEqual({ from: null, to: follow(p.doc, second) });
    expect(followPair(p.doc, first, null)).toEqual({ from: null, to: null });
  });

  it('左端だけが前に 1 回写されていても、両端のそろう枝の組を返し、そろう組が無ければ null', () => {
    const { doc, left, right } = twoEnds();
    // 左端は前の分割の写し（系譜の深さ 1）、右端はその後に打った字（深さ 0）
    const [copied] = copyTo(doc, [left]) as [Y.ID];
    const [b, c, d] = [0, 1, 2].map(() => copyTo(doc, [copied, right])) as [
      [Y.ID, Y.ID],
      [Y.ID, Y.ID],
      [Y.ID, Y.ID],
    ];
    kill(doc, copied);
    const [again] = copyTo(doc, [b[0]], true);
    gcLeaf(doc, b[0]);
    gcLeaf(doc, b[1]);
    gcLeaf(doc, c[0]);
    expect(followPair(doc, copied, right)).toEqual({ from: d[0], to: d[1] });
    kill(doc, d[0]);
    kill(doc, d[1]);
    expect(follow(doc, copied)).toEqual(again);
    expect(follow(doc, right)).toEqual(c[1]);
    expect(followPair(doc, copied, right)).toBeNull();
    expect(followPair(doc, right, copied)).toBeNull();
  });

  it('両端のそろう枝が複数あれば、先の記録の枝が深くても、follow と同じ記録の順で選ぶ', () => {
    const { doc, left, right } = twoEnds();
    const b = copyTo(doc, [left, right]) as [Y.ID, Y.ID];
    copyTo(doc, [left, right]);
    // 先の記録 B の両端だけが、もう一度写される
    const deep = copyTo(doc, b, true) as [Y.ID, Y.ID];
    gcLeaf(doc, b[0]);
    gcLeaf(doc, b[1]);
    expect(follow(doc, left)).toEqual(deep[0]);
    expect(followPair(doc, left, right)).toEqual({ from: deep[0], to: deep[1] });
    expect(followPair(doc, left, null)).toEqual({ from: deep[0], to: null });
  });

  it('上限を超える長さの消えた枝があれば、短い生きている枝が見つかっても、どの端も移さず null', () => {
    const { doc, left, right } = twoEnds();
    const long = copyTo(doc, [left, right]) as [Y.ID, Y.ID];
    const short = copyTo(doc, [left, right]) as [Y.ID, Y.ID];
    let [at] = long;
    for (let hop = 0; hop < 40; hop += 1) {
      const [next] = copyTo(doc, [at], true) as [Y.ID];
      if (hop === 0) gcLeaf(doc, at);
      else kill(doc, at);
      at = next;
    }
    kill(doc, at);
    gcLeaf(doc, long[1]);
    expect(isLive(doc, short)).toBe(true);
    expect(follow(doc, left)).toBeNull();
    expect(followPair(doc, left, right)).toBeNull();
    expect(followPair(doc, left, null)).toBeNull();
  });

  /** 葉を hops 回写し直した先の、生きている葉。消えた葉から始めてもよい */
  const chain = (doc: Y.Doc, from: Y.ID, hops: number) => {
    let at = from;
    for (let hop = 0; hop < hops; hop += 1) {
      const [next] = copyTo(doc, [at], true) as [Y.ID];
      if (textOf(doc, at).toString()) kill(doc, at);
      at = next;
    }
    return at;
  };

  // 系譜の葉の数（根を含む）が上限の 32 個ちょうどなら探し切れる。33 個からは探し切れない
  it.each([
    ['両端とも上限ちょうど', 31, 31, true],
    ['左端だけが上限越え', 32, 31, false],
    ['右端だけが上限越え', 31, 32, false],
    ['両端とも上限越え', 32, 32, false],
    ['上限を大きく越える', 40, 1, false],
  ])('消えた端の系譜が%sなら、探し切れた組だけを返す', (_name, lefts, rights, fits) => {
    const { doc, left, right } = twoEnds();
    const ends = { from: chain(doc, left, lefts), to: chain(doc, right, rights) };
    expect(followPair(doc, left, right)).toEqual(fits ? ends : null);
    expect(followPair(doc, right, left)).toEqual(fits ? { from: ends.to, to: ends.from } : null);
    // 相手の端が無くても、生きていても、探し切れない端だけを移さない
    expect(followPair(doc, left, null)).toEqual(lefts > 31 ? null : { from: ends.from, to: null });
    expect(followPair(doc, null, right)).toEqual(rights > 31 ? null : { from: null, to: ends.to });
    // 生きている端は、根までの深さが 32 を越えると探し切れない
    expect(followPair(doc, left, ends.to)).toEqual(lefts > 31 ? null : ends);
    expect(followPair(doc, ends.from, right)).toEqual(lefts > 32 || rights > 31 ? null : ends);
  });

  it.each([
    ['上限ちょうど', 32, true],
    ['上限越え', 33, false],
  ])(
    '生きている端の系譜の深さが%sなら、相手の消えた端を移すのは探し切れたときだけ',
    (_name, hops, fits) => {
      const { doc, left, right } = twoEnds();
      const deep = chain(doc, left, hops);
      const to = chain(doc, right, 1);
      expect(followPair(doc, deep, right)).toEqual(fits ? { from: deep, to } : null);
      expect(followPair(doc, right, deep)).toEqual(fits ? { from: to, to: deep } : null);
    },
  );

  it('両端とも上限に当たり、片端だけ候補が見つかっても、その端だけを移さず null', () => {
    const { doc, left, right } = twoEnds();
    const [b, c, d] = [0, 1, 2].map(() => copyTo(doc, [left, right])) as [
      [Y.ID, Y.ID],
      [Y.ID, Y.ID],
      [Y.ID, Y.ID],
    ];
    // 記録の順で最初の B は、両端とも 40 回写し直して全部消す。深さ優先はここで上限を使い切る
    for (const from of b) {
      const end = chain(doc, from, 40);
      gcLeaf(doc, from);
      kill(doc, end);
    }
    // 左端は C と D でも 12 回写し直され、C の先だけが生きている。幅優先は届かない
    chain(doc, c[0], 12);
    kill(doc, chain(doc, d[0], 12));
    // 右端は C の写しが gc 済みで、浅い D の写しが生きている
    gcLeaf(doc, c[1]);
    expect(isLive(doc, d)).toBe(true);
    expect(follow(doc, left)).toBeNull();
    expect(follow(doc, right)).toBeNull();
    expect(followPair(doc, left, right)).toBeNull();
    expect(followPair(doc, right, left)).toBeNull();
  });

  it('片端の候補が上限で探し切れなければ、両端を別々に進めず null', () => {
    const { doc, left, right } = twoEnds();
    const [b, c, d] = [0, 1, 2].map(() => copyTo(doc, [left, right])) as [
      [Y.ID, Y.ID],
      [Y.ID, Y.ID],
      [Y.ID, Y.ID],
    ];
    // 左端は 3 本の枝とも 12 回写し直され、B の先だけが生きている。幅優先は 1 段に 3 個ずつ使い、届かない
    const ends = [b, c, d].map(([from], branch) => {
      let at = from;
      for (let hop = 0; hop < 12; hop += 1) {
        const [next] = copyTo(doc, [at], true) as [Y.ID];
        if (branch === 0 && hop === 0) gcLeaf(doc, at);
        else kill(doc, at);
        at = next;
      }
      if (branch > 0) kill(doc, at);
      return at;
    });
    // 右端は B の写しが gc 済みで、C の写しだけが生きている
    gcLeaf(doc, b[1]);
    kill(doc, d[1]);
    expect(follow(doc, left)).toEqual(ends[0]);
    expect(follow(doc, right)).toEqual(c[1]);
    expect(followPair(doc, left, right)).toBeNull();
    expect(followPair(doc, right, left)).toBeNull();
    // 端が 1 つでも、探し切れない端は移さない
    expect(followPair(doc, left, null)).toBeNull();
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
