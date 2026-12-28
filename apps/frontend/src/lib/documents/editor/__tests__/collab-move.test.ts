import { afterEach, describe, expect, it, vi } from 'vitest';
import * as Y from 'yjs';

import {
  MOVES_FIELD,
  MOVE_TTL_MS,
  type MoveBlock,
  type MoveRecord,
  blockOf,
  follow,
  liveLeaves,
  pushRecord,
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
