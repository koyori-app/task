/**
 * 共同編集で、段落が分かれても同時の変更が失われないようにする（TASK-934）。
 *
 * Yjs には要素の移動が無く、段落を分けると片方が新しい要素へ写される（字は新しい item になり、
 * 元の item は消える）。写された側への同時の変更は写しに届かない。そこで、写した字の対応
 * （元の ID → 写した先の ID）を、分割と同じ Yjs のトランザクションで文書の `collabMoves` に記録する。
 * 記録を受け取った各クライアントは、手元の同時の変更を写しへ当て直す。
 *
 * - 消す操作: 元の字が記録の届く前から消えていれば、写しも消す（誰が行っても同じ結果になる）
 * - 打つ操作: 写された範囲に自分の打った字が残っていれば、写しの対応する位置へ移す（打った本人だけ）
 *
 * 「葉」は、段落の中の字 1 つか、大きさ 1 の行内の要素 1 つ。Yjs の ID で表す。
 *
 * 書き手は y-tiptap の内部の名前（`binding.mux`・`binding._prosemirrorChanged`）を使う。
 * y-tiptap の `ySyncPlugin` の view の `update` と同じ手順で書き、同じトランザクションに記録を足す。
 */
import { Extension } from '@tiptap/core';
import type { Node as PMNode, ResolvedPos } from '@tiptap/pm/model';
import { Plugin, PluginKey, type Transaction } from '@tiptap/pm/state';
import { ReplaceAroundStep, ReplaceStep } from '@tiptap/pm/transform';
import { ySyncPluginKey } from '@tiptap/y-tiptap';
import * as Y from 'yjs';

export const MOVES_FIELD = 'collabMoves';
export const MOVE_TTL_MS = 600_000;
/** 消す当て直しの origin。取り消しの対象にしない（他の人の削除を自分の取り消しで戻さない） */
const REPAIR_ORIGIN = 'collab-move-repair';
/** 写しをたどる回数の上限 */
const MAX_HOPS = 32;
/** 1 件の記録が表せる葉の数の上限。壊れた記録で止まらないようにする */
const MAX_LEAVES = 100_000;

type Run = [fromClient: number, fromClock: number, toClock: number, length: number];
export type MoveBlock = { head: boolean; tail: boolean; runs: Run[] };
export type MoveRecord = { at: number; blocks: MoveBlock[] };

type Tree = { type: Y.XmlFragment };
type Sync = Tree & {
  doc: Y.Doc;
  isChangeOrigin?: boolean;
  addToHistory?: boolean;
  snapshot?: unknown;
  prevSnapshot?: unknown;
  binding: {
    mux: (f: () => void) => void;
    _prosemirrorChanged: (doc: PMNode) => void;
  };
};

/** 読み込んだ記録の 1 段落ぶん。写した先の client は、記録を書いた item の作者 */
type Block = {
  source: Y.Item;
  by: number;
  head: boolean;
  tail: boolean;
  pairs: [from: Y.ID, to: Y.ID][];
};
type Copy = { to: Y.ID; block: Block };
type Index = { blocks: Block[]; copies: Map<string, Copy[]> };

const key = (id: Y.ID) => `${id.client}:${id.clock}`;

/** 手元に届いている item。届いていない ID と gc 済みは null */
function itemOf(doc: Y.Doc, id: Y.ID): Y.Item | null {
  if (Y.getState(doc.store, id.client) <= id.clock) return null;
  const struct: unknown = Y.getItem(doc.store, id);
  return struct instanceof Y.Item ? struct : null;
}

const isLive = (doc: Y.Doc, id: Y.ID) => itemOf(doc, id)?.deleted === false;

/** 位置の入っている段落の Yjs の要素 */
export function yBlockAt(sync: Tree, $pos: ResolvedPos): Y.XmlElement | null {
  let found: Y.XmlFragment = sync.type;
  for (let depth = 0; depth < $pos.depth; depth += 1) {
    const next = found.get($pos.index(depth));
    if (!(next instanceof Y.XmlElement)) return null;
    found = next;
  }
  return found instanceof Y.XmlElement && found.nodeName === $pos.parent.type.name ? found : null;
}

/** 段落の生きている葉の ID。PM の段落内の位置 i が leaves[i] に当たる */
export function liveLeaves(yBlock: Y.XmlElement): Y.ID[] {
  const out: Y.ID[] = [];
  for (const child of yBlock.toArray()) {
    if (child instanceof Y.XmlText) {
      for (let item = child._start; item; item = item.right) {
        if (item.deleted || !(item.content instanceof Y.ContentString)) continue;
        for (let k = 0; k < item.length; k += 1) {
          out.push(Y.createID(item.id.client, item.id.clock + k));
        }
      }
    } else if (child instanceof Y.XmlElement) {
      out.push(child._item!.id);
    }
  }
  return out;
}

/** 位置の段落の葉。段落でない・大きさ 1 でない行内の要素がある・Yjs と長さが合わないときは null */
export function leavesAt(sync: Tree, $pos: ResolvedPos): Y.ID[] | null {
  const block = $pos.parent;
  if (!block.isTextblock) return null;
  let atoms = true;
  block.forEach((node) => {
    if (!node.isText && node.nodeSize !== 1) atoms = false;
  });
  const yBlock = atoms ? yBlockAt(sync, $pos) : null;
  const leaves = yBlock && liveLeaves(yBlock);
  return leaves && leaves.length === block.content.size ? leaves : null;
}

/** 記録の形を確かめて読む。他のクライアントが書くので、形の合わない記録は丸ごと無視する */
function parse(value: unknown, source: Y.Item): Block[] {
  const blocks = (value as { blocks?: unknown } | null)?.blocks;
  if (!Array.isArray(blocks)) return [];
  const by = source.id.client;
  const out: Block[] = [];
  let budget = MAX_LEAVES;
  for (const raw of blocks) {
    const { head, tail, runs } = (raw ?? {}) as Partial<MoveBlock>;
    if (typeof head !== 'boolean' || typeof tail !== 'boolean' || !Array.isArray(runs)) return [];
    const pairs: Block['pairs'] = [];
    for (const run of runs as unknown[]) {
      if (!Array.isArray(run) || run.length !== 4) return [];
      if (!run.every((n) => Number.isSafeInteger(n) && n >= 0)) return [];
      const [client, clock, to, length] = run as Run;
      budget -= length;
      if (budget < 0) return [];
      for (let k = 0; k < length; k += 1) {
        pairs.push([Y.createID(client, clock + k), Y.createID(by, to + k)]);
      }
    }
    if (pairs.length > 0) out.push({ source, by, head, tail, pairs });
  }
  return out;
}

const indexes = new WeakMap<Y.Doc, Index | null>();

/** 全記録の対応表（元の ID → 写した先）。記録が変わるまで使い回す */
function moveIndex(doc: Y.Doc): Index {
  const cached = indexes.get(doc);
  if (cached) return cached;
  const moves = doc.getArray<unknown>(MOVES_FIELD);
  // 最初の 1 回だけ。y-tiptap の描き直し（深い observer）より先に呼ばれる
  if (cached === undefined) moves.observe(() => indexes.set(doc, null));
  const index: Index = { blocks: [], copies: new Map() };
  for (let item = moves._start; item; item = item.right) {
    if (item.deleted) continue;
    for (const value of item.content.getContent() as unknown[]) {
      for (const block of parse(value, item)) {
        index.blocks.push(block);
        for (const [from, to] of block.pairs) {
          const copies = index.copies.get(key(from));
          if (copies) copies.push({ to, block });
          else index.copies.set(key(from), [{ to, block }]);
        }
      }
    }
  }
  indexes.set(doc, index);
  return index;
}

function followIn(doc: Y.Doc, index: Index, id: Y.ID, hops: number): Y.ID | null {
  if (isLive(doc, id)) return id;
  if (hops <= 0) return null;
  for (const { to } of index.copies.get(key(id)) ?? []) {
    const found = followIn(doc, index, to, hops - 1);
    if (found) return found;
  }
  return null;
}

/** 葉が生きていればそれを、消えていれば写した先をたどって生きている葉を返す。無ければ null */
export function follow(doc: Y.Doc, id: Y.ID): Y.ID | null {
  return followIn(doc, moveIndex(doc), id, MAX_HOPS);
}

function toRuns(pairs: [Y.ID, Y.ID][]): Run[] {
  const runs: Run[] = [];
  for (const [from, to] of pairs) {
    const last = runs.at(-1);
    if (
      last &&
      last[0] === from.client &&
      last[1] + last[3] === from.clock &&
      last[2] + last[3] === to.clock
    ) {
      last[3] += 1;
    } else runs.push([from.client, from.clock, to.clock, 1]);
  }
  return runs;
}

/**
 * 写す前の葉の列と「位置 → 写した先の ID」から、1 つの段落ぶんの記録を作る。
 * head / tail は、写された範囲の前 / 後ろに、元の要素に残った葉が無いこと
 */
export function blockOf(old: Y.ID[], moved: Map<number, Y.ID>, doc: Y.Doc): MoveBlock | null {
  const at = [...moved.keys()].sort((a, b) => a - b);
  if (at.length === 0) return null;
  const kept = old.map((id, i) => !moved.has(i) && isLive(doc, id));
  return {
    head: !kept.slice(0, at[0]).some(Boolean),
    tail: !kept.slice(at.at(-1)! + 1).some(Boolean),
    runs: toRuns(at.map((i) => [old[i]!, moved.get(i)!])),
  };
}

/** 記録を 1 件足す。古い記録（MOVE_TTL_MS より前）はここで消す。写しと同じトランザクションで呼ぶ */
export function pushRecord(doc: Y.Doc, blocks: MoveBlock[]): void {
  if (blocks.length === 0) return;
  const moves = doc.getArray<MoveRecord>(MOVES_FIELD);
  const now = new Date().getTime();
  const values: unknown[] = moves.toArray();
  for (let i = values.length - 1; i >= 0; i -= 1) {
    const at = (values[i] as { at?: unknown } | null)?.at;
    if (typeof at === 'number' && at < now - MOVE_TTL_MS) moves.delete(i, 1);
  }
  moves.push([{ at: now, blocks }]);
}

// ---- 書き手: 手元の変更で分かれた段落を捕まえ、y-tiptap の書き込みと同じトランザクションで記録する ----

/** 分かれた段落。old は変更前の葉、to は葉ごとの移った先の位置（消えた葉は null） */
type Capture = { old: Y.ID[]; to: (number | null)[] };

const captureKey = new PluginKey<{ captures: Capture[] }>('collabMoveCapture');

function capture(sync: Tree, oldDoc: PMNode, tr: Transaction): Capture[] {
  let structural = false;
  let from = Infinity;
  let to = -Infinity;
  tr.steps.forEach((step, i) => {
    if (step instanceof ReplaceAroundStep) structural = true;
    else if (step instanceof ReplaceStep) {
      const { slice } = step;
      if (slice.openStart > 0 || slice.openEnd > 0) structural = true;
      slice.content.forEach((node) => {
        if (!node.isInline) structural = true;
      });
    } else return;
    // step の範囲を、変更前の文書の座標へ戻す
    const back = tr.mapping.slice(0, i).invert();
    from = Math.min(from, back.map(step.from, -1));
    to = Math.max(to, back.map(step.to, 1));
  });
  if (!structural || from > to) return [];
  const out: Capture[] = [];
  oldDoc.nodesBetween(Math.max(0, from), Math.min(oldDoc.content.size, to), (node, pos) => {
    if (!node.isTextblock) return true;
    const leaves = leavesAt(sync, oldDoc.resolve(pos + 1));
    if (!leaves || leaves.length === 0) return false;
    const targets = leaves.map((_, i) => {
      const result = tr.mapping.mapResult(pos + 1 + i, 1);
      return result.deletedAfter ? null : result.pos;
    });
    // 残った葉が 2 つ以上の段落に分かれたときだけ（分割）
    const parents = new Set(
      targets.filter((at) => at !== null).map((at) => tr.doc.resolve(at).start()),
    );
    if (parents.size >= 2) out.push({ old: leaves, to: targets });
    return false;
  });
  return out;
}

/** 捕まえた葉のうち、今は消えているものが写された葉。移り先の位置の葉が写した先 */
function record(sync: Sync, doc: PMNode, captures: Capture[], ytr: Y.Transaction) {
  const me = sync.doc.clientID;
  const since = ytr.beforeState.get(me) ?? 0;
  const blocks: MoveBlock[] = [];
  // 写し先の段落の葉は、段落ごとに 1 回だけ取る（葉ごとに取り直すと、長い段落で字数の 2 乗になる）
  const cache = new Map<number, Y.ID[] | null>();
  const leavesOf = ($pos: ResolvedPos) => {
    const start = $pos.start();
    if (!cache.has(start)) cache.set(start, leavesAt(sync, $pos));
    return cache.get(start);
  };
  for (const { old, to } of captures) {
    const moved = new Map<number, Y.ID>();
    let ok = true;
    old.forEach((id, i) => {
      const at = to[i];
      if (at == null || isLive(sync.doc, id)) return;
      const $pos = at <= doc.content.size ? doc.resolve(at) : null;
      const target = $pos && leavesOf($pos)?.[$pos.parentOffset];
      // 写した先は、このトランザクションで自分が作った item に限る
      if (target && target.client === me && target.clock >= since) moved.set(i, target);
      else ok = false;
    });
    const block = ok ? blockOf(old, moved, sync.doc) : null;
    if (block) blocks.push(block);
  }
  pushRecord(sync.doc, blocks);
}

// ---- 読み手: 届いた記録に、手元の同時の変更を当て直す ----

type Leaf = { id: Y.ID; item: Y.Item; char: string | null };

/** 段落の葉を、消えたものも含めて item の並びの順に返す。gc 済みのテキストの中は読めない */
function allLeaves(yBlock: Y.XmlElement): Leaf[] {
  const out: Leaf[] = [];
  for (let child = yBlock._start; child; child = child.right) {
    if (!(child.content instanceof Y.ContentType)) continue;
    const type: unknown = child.content.type;
    if (type instanceof Y.XmlText) {
      for (let item = type._start; item; item = item.right) {
        const str = item.content instanceof Y.ContentString ? item.content.str : null;
        if (str === null && !(item.content instanceof Y.ContentDeleted)) continue;
        for (let k = 0; k < item.length; k += 1) {
          out.push({
            id: Y.createID(item.id.client, item.id.clock + k),
            item,
            char: str === null ? null : str[k]!,
          });
        }
      }
    } else out.push({ id: child.id, item: child, char: null });
  }
  return out;
}

/** 文書の中で a が b より前にあれば真。item の並びから求め、生死には依らない */
function isBefore(doc: Y.Doc, a: Y.ID, b: Y.ID): boolean {
  const chain = (id: Y.ID) => {
    const out: Y.Item[] = [];
    for (let at = itemOf(doc, id); at; at = (at.parent as Y.AbstractType<unknown>)._item) {
      out.unshift(at);
    }
    return out;
  };
  const ca = chain(a);
  const cb = chain(b);
  let depth = 0;
  while (depth < ca.length && depth < cb.length && ca[depth] === cb[depth]) depth += 1;
  if (depth === ca.length || depth === cb.length) {
    return ca.length === cb.length ? a.clock < b.clock : ca.length < cb.length;
  }
  for (let at = ca[depth]!.right; at; at = at.right) if (at === cb[depth]) return true;
  return false;
}

/**
 * 条件「記録の届く前から消えていた」。この更新の前から手元にあり、今は消えていて、
 * この更新が消したのではない。初回の読み込みでは 1 つ目が成り立たないので、何も消さない
 */
const deadBefore = (doc: Y.Doc, ytr: Y.Transaction, id: Y.ID) =>
  id.clock < (ytr.beforeState.get(id.client) ?? 0) &&
  !isLive(doc, id) &&
  !Y.isDeleted(ytr.deleteSet, id);

/** 消す当て直しで消す葉 */
function planKills(doc: Y.Doc, index: Index, blocks: Block[], ytr: Y.Transaction): Y.ID[] {
  const killed = new Set<string>();
  const kills: Y.ID[] = [];
  const kill = (id: Y.ID, hops = MAX_HOPS) => {
    // 写しがさらに写されていれば、写した先まで消す
    if (killed.has(key(id))) return;
    killed.add(key(id));
    kills.push(id);
    if (hops > 0) for (const { to } of index.copies.get(key(id)) ?? []) kill(to, hops - 1);
  };
  const within = (id: Y.ID, block: Block) =>
    !!index.copies.get(key(id))?.some((copy) => copy.block === block);
  // 写しの連鎖の末端（生きている葉か、もう写されていない葉）が、前から消えていたか
  const reallyDead = (id: Y.ID, hops = MAX_HOPS): boolean => {
    const next = isLive(doc, id) ? [] : (index.copies.get(key(id)) ?? []);
    if (next.length === 0 || hops <= 0) return deadBefore(doc, ytr, id) && !killed.has(key(id));
    return next.some(({ to }) => reallyDead(to, hops - 1));
  };
  // 前の写し（earlier）と後ろの写しのどちらに残すと、つないだ字の順が保たれるかで決める。
  // どちらも段落の前半の写し（後半を残した分割）なら前に、どちらも後半の写しなら後ろに残す。
  // それ以外は、前の写しの末尾の葉が後ろの写しに無く、後ろの写しの先頭の葉が前の写しにあれば
  // 前に、そうでなければ後ろに残す。記録と item の並びだけで決まり、どのクライアントでも同じになる
  const keepsEarlier = (earlier: Block, later: Block) => {
    const heads = earlier.head && !earlier.tail && later.head && !later.tail;
    const tails = earlier.tail && !earlier.head && later.tail && !later.head;
    if (heads || tails) return heads;
    return !within(earlier.pairs.at(-1)![0], later) && within(later.pairs[0]![0], earlier);
  };
  for (const block of blocks) {
    for (const [from] of block.pairs) {
      if (!deadBefore(doc, ytr, from) && !killed.has(key(from))) continue;
      const copies = index.copies.get(key(from)) ?? [];
      // 同時の分割で 2 重に写された字は、写しを 1 つだけ残す。この更新より前に届いていた
      // 写しが全部消されていれば（本当の削除）、全部の写しを消す。前に届いた写しが 2 つ以上
      // あれば、前の整理が 1 つだけ残しているので、生きている写しが 1 つでもあれば削除ではない。
      // 前に届いた写しが無いのに元の字が消えていたときも、分割ではない本当の削除である
      const older = copies.filter(
        ({ block }) => block.source.id.clock < (ytr.beforeState.get(block.source.id.client) ?? 0),
      );
      let winner: Copy | null = null;
      if (copies.length > 1 && !older.every(({ to }) => reallyDead(to))) {
        const placed = copies
          .filter(({ to }) => itemOf(doc, to))
          .sort((x, y) => (isBefore(doc, x.to, y.to) ? -1 : 1));
        for (const later of placed) {
          if (!winner || !keepsEarlier(winner.block, later.block)) winner = later;
        }
      }
      for (const copy of copies) if (copy !== winner) kill(copy.to);
    }
  }
  return kills;
}

type Insert = { ids: Y.ID[]; text: string; after: Y.ID | null; before: Y.ID | null };

/** 記録の元の段落の要素。写された葉の item の親から引く。gc 済みなら null */
function sourceBlock(doc: Y.Doc, block: Block): Y.XmlElement | null {
  for (const [from] of block.pairs) {
    const parent: unknown = itemOf(doc, from)?.parent;
    const owner: unknown = parent instanceof Y.XmlText ? parent._item?.parent : parent;
    if (owner instanceof Y.XmlElement) return owner;
  }
  return null;
}

/**
 * 移す当て直しの対象。写された範囲の中に残った、自分の打った字。
 * ytr が無いとき（IME の確定の後のやり直し）は、生きている字だけを対象にする。
 * taken は、先の記録が移すと決めた字。束ねて届いた 2 つの記録が同じ字を 2 回移さないように、
 * 記録の順で先のものだけが移す。deadOnly が真なら、この更新で親の要素ごと消えた字だけを対象にする
 */
function planMoves(
  doc: Y.Doc,
  block: Block,
  yBlock: Y.XmlElement,
  ytr: Y.Transaction | null,
  taken: Set<string>,
  deadOnly = false,
) {
  const inserts: Insert[] = [];
  const copyOf = new Map(block.pairs.map(([from, to]) => [key(from), to]));
  const leaves = allLeaves(yBlock);
  const copied = leaves.map((leaf) => copyOf.has(key(leaf.id)));
  const first = copied.indexOf(true);
  const last = copied.lastIndexOf(true);
  // 消えた字は、この更新で親の要素ごと消えて、どの記録にも写されていないものだけを移す。
  // 束ねて届いた別の記録が写した字と、相手が 1 字ずつ消した字は、ここに入らない
  const { copies } = moveIndex(doc);
  const lost = (leaf: Leaf) =>
    ytr !== null &&
    Y.isDeleted(ytr.deleteSet, leaf.id) &&
    (leaf.item.parent as Y.AbstractType<unknown>)._item?.deleted === true &&
    !copies.has(key(leaf.id));
  let run: Insert | null = null;
  leaves.forEach((leaf, i) => {
    if (copied[i]) {
      run = null;
      return;
    }
    const mine =
      leaf.id.client === doc.clientID &&
      leaf.char !== null &&
      !taken.has(key(leaf.id)) &&
      (leaf.item.deleted ? lost(leaf) : !deadOnly);
    if (!mine || !((i > first || block.head) && (i < last || block.tail))) return;
    if (!run) {
      // 行き先は直前の写された葉の写し先の直後。直前が無ければ、直後の写された葉の写し先の手前
      const prev = copied.lastIndexOf(true, i);
      const next = copied.indexOf(true, i);
      run = {
        ids: [],
        text: '',
        after: prev >= 0 ? copyOf.get(key(leaves[prev]!.id))! : null,
        before: prev < 0 && next >= 0 ? copyOf.get(key(leaves[next]!.id))! : null,
      };
      inserts.push(run);
    }
    taken.add(key(leaf.id));
    run.ids.push(leaf.id);
    run.text += leaf.char;
  });
  return inserts;
}

const place = (doc: Y.Doc, id: Y.ID, assoc: number) =>
  Y.createAbsolutePositionFromRelativePosition(new Y.RelativePosition(null, null, id, assoc), doc);

function remove(doc: Y.Doc, id: Y.ID) {
  if (!isLive(doc, id)) return;
  const at = place(doc, id, 0);
  if (at) (at.type as Y.XmlText | Y.XmlElement).delete(at.index, 1);
}

/** 自分の字を写しへ移し、移した対応を同じトランザクションに記録する（他の人が移した先を追える） */
function applyMoves(doc: Y.Doc, inserts: Insert[]) {
  const blocks: MoveBlock[] = [];
  for (const { ids, text, after, before } of inserts) {
    const anchor = after ?? before;
    const at = anchor && place(doc, follow(doc, anchor) ?? anchor, after ? -1 : 0);
    if (!at) continue;
    let target: unknown = at.type;
    let { index } = at;
    if (target instanceof Y.XmlElement) {
      // 行内の要素の隣。隣のテキストの端へ入れ、無ければテキストを作る
      const near: unknown = after ? target.get(index) : target.get(index - 1);
      if (near instanceof Y.XmlText) {
        index = after ? 0 : near.length;
        target = near;
      } else {
        const fresh = new Y.XmlText();
        target.insert(index, [fresh]);
        target = fresh;
        index = 0;
      }
    }
    if (!(target instanceof Y.XmlText)) continue;
    // 親の要素ごと消えていた字は、記録の対に入れない。入れると、受け取った人（自分も含む）が
    // 「元の字が前から消えていた」と見て、移した先を消す
    const alive = ids.map((id) => isLive(doc, id));
    for (const id of ids) remove(doc, id);
    // 属性は渡さず、行き先の左隣の装飾を引き継ぐ
    target.insert(index, text);
    const pairs: [Y.ID, Y.ID][] = [];
    ids.forEach((id, i) => {
      const made = Y.createRelativePositionFromTypeIndex(target, index + i, 0).item;
      if (made && alive[i]) pairs.push([id, made]);
    });
    if (pairs.length > 0) blocks.push({ head: false, tail: false, runs: toRuns(pairs) });
  }
  pushRecord(doc, blocks);
}

/**
 * 届いた記録への当て直し。記録が届いたトランザクションの afterTransaction で呼ぶ
 * （observer の中で書くと、y-tiptap の描き直しより先に木が変わる。gc の前なので消えた字も読める）。
 * hold が真を返した段落の移す当て直しは行わず、戻り値で返す
 */
function repair(
  doc: Y.Doc,
  added: Set<Y.Item>,
  ytr: Y.Transaction,
  hold: (yBlock: Y.XmlElement) => boolean,
): Block[] {
  const index = moveIndex(doc);
  const blocks = index.blocks.filter((block) => added.has(block.source));
  const kills = planKills(doc, index, blocks, ytr);
  const inserts: Insert[] = [];
  const held: Block[] = [];
  const taken = new Set<string>();
  for (const block of blocks) {
    const yBlock = block.by === doc.clientID ? null : sourceBlock(doc, block);
    if (!yBlock) continue;
    // 保留する段落でも、親の要素ごと消えた字は待たずに移す（確定の後には読めなくなる）
    const holding = hold(yBlock);
    if (holding) held.push(block);
    inserts.push(...planMoves(doc, block, yBlock, ytr, taken, holding));
  }
  // 移す方（item を作る）を先に出す。逆にすると、消すだけの更新に移した item が入り、
  // 受け手が「前から消えていた」と誤って判定する
  if (inserts.length > 0) doc.transact(() => applyMoves(doc, inserts), ySyncPluginKey);
  if (kills.length > 0) doc.transact(() => kills.forEach((id) => remove(doc, id)), REPAIR_ORIGIN);
  return held;
}

export const CollabMove = Extension.create({
  name: 'collabMove',
  // Collaboration（1000）より先に view の update を受け、y-tiptap より先に書く
  priority: 1001,
  addProseMirrorPlugins() {
    return [
      new Plugin<{ captures: Capture[] }>({
        key: captureKey,
        state: {
          init: () => ({ captures: [] }),
          apply(tr, value, oldState) {
            // 起点のトランザクションごとに空から始める。appendTransaction の分は位置を送るだけ
            if (tr.getMeta('appendedTransaction')) {
              if (!tr.docChanged || value.captures.length === 0) return value;
              const send = (at: number | null) => {
                const result = at === null ? null : tr.mapping.mapResult(at, 1);
                return !result || result.deletedAfter ? null : result.pos;
              };
              return { captures: value.captures.map(({ old, to }) => ({ old, to: to.map(send) })) };
            }
            const sync = ySyncPluginKey.getState(oldState) as Sync | undefined;
            const meta = tr.getMeta(ySyncPluginKey) as { isChangeOrigin?: boolean } | undefined;
            if (!sync || meta?.isChangeOrigin || !tr.docChanged) return { captures: [] };
            return { captures: capture(sync, oldState.doc, tr) };
          },
        },
        view(view) {
          const { doc } = ySyncPluginKey.getState(view.state) as Sync;
          const moves = doc.getArray<unknown>(MOVES_FIELD);
          let handled: unknown = null;
          let queued: { added: Set<Y.Item>; ytr: Y.Transaction } | null = null;
          // IME の変換中に届いた記録。確定の後に移す
          let held: Block[] = [];
          const observer = (event: Y.YArrayEvent<unknown>, ytr: Y.Transaction) => {
            if (event.changes.added.size > 0) queued = { added: event.changes.added, ytr };
          };
          const after = (ytr: Y.Transaction) => {
            const job = queued;
            if (job?.ytr !== ytr) return;
            queued = null;
            // afterTransaction の中で投げると、更新の適用が止まる
            try {
              const hold = (yBlock: Y.XmlElement) => view.composing && !yBlock._item?.deleted;
              held.push(...repair(doc, job.added, ytr, hold));
            } catch (error) {
              console.error('collab-move: 当て直しに失敗しました', error);
            }
          };
          const composed = () =>
            setTimeout(() => {
              const blocks = held;
              held = [];
              if (view.isDestroyed || blocks.length === 0) return;
              const taken = new Set<string>();
              const inserts = blocks.flatMap((block) => {
                const yBlock = sourceBlock(doc, block);
                return yBlock ? planMoves(doc, block, yBlock, null, taken) : [];
              });
              if (inserts.length > 0) doc.transact(() => applyMoves(doc, inserts), ySyncPluginKey);
            }, 0);
          moves.observe(observer);
          doc.on('afterTransaction', after);
          view.dom.addEventListener('compositionend', composed);
          return {
            update(now) {
              const value = captureKey.getState(now.state);
              if (!value || value === handled || value.captures.length === 0) return;
              handled = value;
              const sync = ySyncPluginKey.getState(now.state) as Sync;
              // 記録を書けないときは何もしない。y-tiptap がいつもどおり書く
              if (sync.snapshot != null || sync.prevSnapshot != null) return;
              if (sync.isChangeOrigin || sync.addToHistory === false) return;
              sync.binding.mux(() => {
                sync.doc.transact((ytr) => {
                  ytr.meta.set('addToHistory', true);
                  sync.binding._prosemirrorChanged(now.state.doc);
                  record(sync, now.state.doc, value.captures, ytr);
                }, ySyncPluginKey);
              });
            },
            destroy() {
              moves.unobserve(observer);
              doc.off('afterTransaction', after);
              view.dom.removeEventListener('compositionend', composed);
            },
          };
        },
      }),
    ];
  },
});
