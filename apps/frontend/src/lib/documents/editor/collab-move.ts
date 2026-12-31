/**
 * 共同編集で、段落が分かれても同時の変更が失われないようにする（TASK-934）。
 *
 * Yjs には要素の移動が無く、段落を分けると片方が新しい要素へ写される（字は新しい item になり、
 * 元の item は消える）。写された側への同時の変更は写しに届かない。そこで、写した字の対応
 * （元の ID → 写した先の ID）を、分割と同じ Yjs のトランザクションで文書の `collabMoves` に記録する。
 * 記録を受け取った各クライアントは、自分のした同時の変更だけを写しへ当て直す。
 *
 * - 消す操作: 手元の操作で字を消した本人が、その字の写しを消す。届く順からは推し量らない
 * - 打つ操作: 写された範囲に自分の打った字が残っていれば、写しの対応する位置へ移す（打った本人だけ）
 * - 2 重の写し（同時の分割）: 記録と item の並びだけから残す 1 つを決め、ほかを消す（誰が行っても同じ）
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
import { ySyncPluginKey, yUndoPluginKey } from '@tiptap/y-tiptap';
import * as Y from 'yjs';

export const MOVES_FIELD = 'collabMoves';
export const MOVE_TTL_MS = 600_000;
/** 他の人の記録を消すまでに足す余裕。その人の時計がこれより遅れていなければ、書かれて間もない記録を消さない */
export const OTHERS_GRACE_MS = 86_400_000;
/** 当て直しの origin。取り消しの単位を作らず、手元の削除の一覧にも入れない */
export const REPAIR_ORIGIN = 'collab-move-repair';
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
/** copies は「元 → 写した先」、origin は逆向きの「写した先 → 元」 */
type Index = { blocks: Block[]; copies: Map<string, Copy[]>; origin: Map<string, Y.ID> };

type Ranges = ReturnType<typeof Y.createDeleteSet>;
/**
 * 他の人の更新で親の要素ごと消えた、自分の打った字。leaves は消えた字のあった段落の葉の並び
 * （消えたものも含む）で、char はまだ移していない自分の字だけに入る
 */
type Lost = { leaves: { id: Y.ID; char: string | null }[]; at: number };
/**
 * Y.Doc ごとの手元の状態。エディタを作り直しても残り、Y.Doc と一緒に消える。
 * deleted は手元の操作が消した ID、copied は自分の分割が写した「元」の ID
 */
type Ledger = {
  deleted: Ranges;
  copied: Ranges;
  lost: Lost[];
  index: Index | null;
  queued: { added: Set<Y.Item>; ytr: Y.Transaction } | null;
};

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

const ledgers = new WeakMap<Y.Doc, Ledger>();

/** ID の一覧を区間の集まりにする。続いた ID は 1 つの区間にまとまる */
function rangesOf(ids: Y.ID[]): Ranges {
  const ranges = Y.createDeleteSet();
  for (const { client, clock } of ids) {
    const items = ranges.clients.get(client);
    if (items) items.push({ clock, len: 1 });
    else ranges.clients.set(client, [{ clock, len: 1 }]);
  }
  return Y.mergeDeleteSets([ranges]);
}

/** mergeDeleteSets は渡した区間を書き換えるので、トランザクションの deleteSet は写してから混ぜる */
function cloneRanges(ranges: Ranges): Ranges {
  const out = Y.createDeleteSet();
  ranges.clients.forEach((items, client) =>
    out.clients.set(
      client,
      items.map(({ clock, len }) => ({ clock, len })),
    ),
  );
  return out;
}

/**
 * Y.Doc の手元の状態。最初の 1 回で observer と afterTransaction を結ぶ。
 * view の当て直しより先に結ぶこと（同じトランザクションで控えた字を、同じ回の当て直しが使う）
 */
function ledgerOf(doc: Y.Doc): Ledger {
  const found = ledgers.get(doc);
  if (found) return found;
  const ledger: Ledger = {
    deleted: Y.createDeleteSet(),
    copied: Y.createDeleteSet(),
    lost: [],
    index: null,
    queued: null,
  };
  ledgers.set(doc, ledger);
  // y-tiptap の描き直し（深い observer）より先に呼ばれる
  doc.getArray<unknown>(MOVES_FIELD).observe((event, ytr) => {
    ledger.index = null;
    if (event.changes.added.size > 0) ledger.queued = { added: event.changes.added, ytr };
  });
  doc.on('afterTransaction', (ytr: Y.Transaction) => {
    // afterTransaction の中で投げると、更新の適用が止まる
    try {
      if (!ytr.local) noteLost(doc, ledger, ytr);
      else if (ytr.origin !== REPAIR_ORIGIN) noteLocal(doc, ledger, ytr);
    } catch (error) {
      console.error('collab-move: 手元の変更の記録に失敗しました', error);
    }
  });
  return ledger;
}

/** 手元の操作が消した ID と、自分の分割が写した「元」の ID を足す */
function noteLocal(doc: Y.Doc, ledger: Ledger, ytr: Y.Transaction) {
  // shortcut: 文書を開いている間は捨てない。区間が数万を超えるようなら世代で捨てる
  if (ytr.deleteSet.clients.size > 0) {
    ledger.deleted = Y.mergeDeleteSets([ledger.deleted, cloneRanges(ytr.deleteSet)]);
  }
  const added = ledger.queued?.ytr === ytr ? ledger.queued.added : null;
  if (!added) return;
  const from = moveIndex(doc)
    .blocks.filter((block) => added.has(block.source))
    .flatMap((block) => block.pairs.map((pair) => pair[0]));
  ledger.copied = Y.mergeDeleteSets([ledger.copied, rangesOf(from)]);
}

/**
 * 他の人の更新で、自分の打った字が親の要素ごと消えたら、中身と段落の葉の並びを控える。
 * このトランザクションの後は gc で読めなくなる。記録が同じ更新で届くことは当てにしない
 */
function noteLost(doc: Y.Doc, ledger: Ledger, ytr: Y.Transaction) {
  const mine = ytr.deleteSet.clients.get(doc.clientID);
  if (!mine) return;
  const only = Y.createDeleteSet();
  only.clients.set(doc.clientID, mine);
  const gone = new Map<Y.XmlElement, Set<string>>();
  Y.iterateDeletedStructs(ytr, only, (struct) => {
    if (!(struct instanceof Y.Item) || !(struct.content instanceof Y.ContentString)) return;
    const parent: unknown = struct.parent;
    if (!(parent instanceof Y.XmlText) || parent._item?.deleted !== true) return;
    const owner: unknown = parent._item.parent;
    if (!(owner instanceof Y.XmlElement)) return;
    const keys = gone.get(owner) ?? new Set<string>();
    gone.set(owner, keys);
    for (let k = 0; k < struct.length; k += 1)
      keys.add(`${struct.id.client}:${struct.id.clock + k}`);
  });
  if (gone.size === 0) return;
  const now = new Date().getTime();
  ledger.lost = ledger.lost.filter((lost) => lost.at >= now - MOVE_TTL_MS);
  for (const [owner, keys] of gone) {
    ledger.lost.push({
      at: now,
      leaves: allLeaves(owner).map(({ id, char }) => ({
        id,
        char: keys.has(key(id)) ? char : null,
      })),
    });
  }
}

/** 手元の操作で消した字なら真。自分の分割が消した元の字と、当て直しが消した字は入らない */
export function userDeleted(doc: Y.Doc, id: Y.ID): boolean {
  const { deleted, copied } = ledgerOf(doc);
  return Y.isDeleted(deleted, id) && !Y.isDeleted(copied, id);
}

/** 全記録の対応表（元の ID → 写した先）。記録が変わるまで使い回す */
function moveIndex(doc: Y.Doc): Index {
  const ledger = ledgerOf(doc);
  if (ledger.index) return ledger.index;
  const index: Index = { blocks: [], copies: new Map(), origin: new Map() };
  for (let item = doc.getArray<unknown>(MOVES_FIELD)._start; item; item = item.right) {
    if (item.deleted) continue;
    for (const value of item.content.getContent() as unknown[]) {
      for (const block of parse(value, item)) {
        index.blocks.push(block);
        for (const [from, to] of block.pairs) {
          const copies = index.copies.get(key(from));
          if (copies) copies.push({ to, block });
          else index.copies.set(key(from), [{ to, block }]);
          if (!index.origin.has(key(to))) index.origin.set(key(to), from);
        }
      }
    }
  }
  ledger.index = index;
  return index;
}

/** 写しをさかのぼった根の ID */
function rootOf(index: Index, id: Y.ID): Y.ID {
  let at = id;
  for (let hops = MAX_HOPS; hops > 0; hops -= 1) {
    const from = index.origin.get(key(at));
    if (!from) break;
    at = from;
  }
  return at;
}

const isFront = ({ block }: Copy) => block.head && !block.tail;

/**
 * 2 重の写しのうち a を残すなら真。記録と item の並びだけで決まる全順序で、届いた順・字の生死・
 * 手元の履歴に依らない。前半の写し（後半を残した分割）は元の段落の前に、それ以外は後ろに入る。
 * 種類が違えば「それ以外」を、どちらも前半の写しなら文書の前の方を、どちらも「それ以外」なら
 * 後ろの方を残すと、つないだ字の順が保たれる
 */
function outranks(doc: Y.Doc, a: Copy, b: Copy): boolean {
  if (isFront(a) !== isFront(b)) return isFront(b);
  return isBefore(doc, a.to, b.to) === isFront(a);
}

/**
 * 葉の写しのうち、残す 1 つ。種類の違いは記録だけで決まるので、並びで比べるのは残す種類の中だけ。
 * gc 済みの写し（親の要素ごと消えた）は並びを引けないので、比べる相手がいるのに引けなければ
 * 決めない（null）。引ける写しだけで決めると、前に消した写しを選び直す
 */
function best(doc: Y.Doc, index: Index, id: Y.ID): Copy | null {
  const all = index.copies.get(key(id)) ?? [];
  const rest = all.filter((copy) => !isFront(copy));
  const copies = rest.length > 0 ? rest : all;
  if (copies.length > 1 && copies.some((copy) => !itemOf(doc, copy.to))) return null;
  let top: Copy | null = null;
  for (const copy of copies) if (!top || outranks(doc, copy, top)) top = copy;
  return top;
}

/**
 * 葉の系譜（根と、そこからたどれる写し）のうち、残す葉。残す 1 つが決まる段では生死を見ない。
 * 決められない段では、id の属する枝、ほかの枝の順に先を見て、生きている葉に着く枝を進む
 * （行き先を引くだけで、消す写しは planKills が決める）。どの枝も生きていなければ、id の枝の先か、
 * id がその先に無ければその段で止まる
 */
export function heir(doc: Y.Doc, id: Y.ID): Y.ID {
  const index = moveIndex(doc);
  // 根から id までの道
  const way = [id];
  for (let hops = MAX_HOPS; hops > 0; hops -= 1) {
    const from = index.origin.get(key(way[0]!));
    if (!from) break;
    way.unshift(from);
  }
  // 枝を見る分も合わせて数える。輪になった壊れた記録でも止まる
  let hops = MAX_HOPS;
  const walk = (from: Y.ID, path: Y.ID[]): Y.ID => {
    let at = from;
    for (; hops > 0; hops -= 1) {
      const top = best(doc, index, at);
      if (top) {
        path = path[0] && Y.compareIDs(top.to, path[0]) ? path.slice(1) : [];
        at = top.to;
        continue;
      }
      const own = path[0];
      const others = (index.copies.get(key(at)) ?? []).map((copy) => copy.to);
      let stop = at;
      for (const to of own
        ? [own, ...others.filter((other) => !Y.compareIDs(other, own))]
        : others) {
        if (hops <= 0) break;
        hops -= 1;
        const end = walk(to, to === own ? path.slice(1) : []);
        if (isLive(doc, end)) return end;
        if (to === own) stop = end;
      }
      return stop;
    }
    return at;
  };
  return walk(way[0]!, way.slice(1));
}

/** 葉が生きていればそれを、消えていれば系譜の残す葉を返す。それも消えていれば null */
export function follow(doc: Y.Doc, id: Y.ID): Y.ID | null {
  if (isLive(doc, id)) return id;
  const kept = heir(doc, id);
  return isLive(doc, kept) ? kept : null;
}

/** 根から葉までにたどった記録の 1 段。from は写された元の葉、free は残す 1 つが決まらなかった段 */
type Step = { block: Block; from: Y.ID; free: boolean };
type Cand = { id: Y.ID; steps: Step[] };

/**
 * 消えた葉の行き先の候補（系譜の先の、生きている葉）。残す 1 つが決まる段は残す写しだけへ、
 * 決まらない段は写しの全部へ進む。幅優先なので、長い消えた枝の後ろの短い枝も上限の中で拾う。
 * 並びは heir と同じで、枝の分かれる段ごとに、id へ向かう枝を前に、あとは記録の順にする。
 * 上限で系譜を探し切れなければ null（見つけた分だけでは、相手の端とそろうかを確かめられない）
 */
function candidates(doc: Y.Doc, index: Index, id: Y.ID): Cand[] | null {
  const way = new Set<string>();
  for (let at: Y.ID | undefined = id, hops = MAX_HOPS; at && hops > 0; hops -= 1) {
    way.add(key(at));
    at = index.origin.get(key(at));
  }
  const queue: Cand[] = [{ id: rootOf(index, id), steps: [] }];
  if (index.origin.has(key(queue[0]!.id))) return null;
  const out: Cand[] = [];
  let seen = 0;
  for (; seen < queue.length && seen < MAX_HOPS; seen += 1) {
    const at = queue[seen]!;
    const copies = index.copies.get(key(at.id)) ?? [];
    if (copies.length === 0 && isLive(doc, at.id)) out.push(at);
    const top = best(doc, index, at.id);
    for (const { to, block } of top ? [top] : copies) {
      queue.push({ id: to, steps: [...at.steps, { block, from: at.id, free: !top }] });
    }
  }
  if (seen < queue.length) return null;
  // 分かれた段 k で進んだ先が id への道にあれば最前、無ければ記録の順
  const rank = (cand: Cand, k: number) =>
    way.has(key(cand.steps[k + 1]?.from ?? cand.id))
      ? -1
      : index.blocks.indexOf(cand.steps[k]!.block);
  return out.sort((a, b) => {
    const k = a.steps.findIndex((step, i) => step.block !== b.steps[i]?.block);
    return k < 0 || !b.steps[k] ? 0 : rank(a, k) - rank(b, k);
  });
}

/**
 * 範囲選択の両端の候補が、2 重の写しの同じ枝にそろうなら真。枝を選べた（free）段で、その葉を
 * 写した別の記録を相手がたどっていたら、一緒に進めたのに別の枝へ進んでいるので、そろわない。
 * 両端の系譜の深さは違うことがあるので、段の添字ではなく相手の列の全体から探す。
 * 残す 1 つが決まった段で別々の記録へ進むのは、整理の後に写しが 1 つずつ残る形なので、そろう
 */
function aligned(index: Index, a: Cand, b: Cand): boolean {
  const strays = (mine: Cand, theirs: Cand) =>
    mine.steps.some(
      (step) =>
        step.free &&
        index.copies
          .get(key(step.from))
          ?.some(
            (copy) =>
              copy.block !== step.block && theirs.steps.some((other) => other.block === copy.block),
          ),
    );
  return !strays(a, b) && !strays(b, a);
}

/**
 * 範囲選択の両端の葉の移り先を、組で決める。生きている端と null の端は動かさない。消えた端は
 * 候補のうち、相手の端とそろう最初の組を採る。候補の無い端は null（呼び出し元が今の位置のままに
 * する）。両端に候補があるのに、そろう組が無ければ全体が null。どちらかの端の系譜を上限で探し切れ
 * ないときも、相手の端が何であっても全体が null（片端だけを移さない）。別々の写しにまたがる範囲を
 * 作ると、置き換えたときに間の他の人の字が消えるので、呼び出し元は選択をカーソルへ畳む
 */
export function followPair(
  doc: Y.Doc,
  from: Y.ID | null,
  to: Y.ID | null,
): { from: Y.ID | null; to: Y.ID | null } | null {
  const still = (id: Y.ID | null) => !id || isLive(doc, id);
  if (still(from) && still(to)) return { from, to };
  const index = moveIndex(doc);
  // 生きている端は、根からその葉までの列を持つ候補 1 つ。null の端は相手に制約を掛けない
  let capped = false;
  const options = (id: Y.ID | null): Cand[] | null => {
    if (!id) return null;
    if (!isLive(doc, id)) {
      const found = candidates(doc, index, id);
      capped ||= !found;
      return found;
    }
    const steps: Step[] = [];
    let at = id;
    for (let hops = MAX_HOPS; ; hops -= 1) {
      if (hops <= 0) {
        capped ||= index.origin.has(key(at));
        break;
      }
      const leaf = at;
      const source = index.origin.get(key(leaf));
      const copy = source && index.copies.get(key(source))?.find((c) => Y.compareIDs(c.to, leaf));
      if (!copy) break;
      steps.unshift({ block: copy.block, from: source, free: !best(doc, index, source) });
      at = source;
    }
    return [{ id, steps }];
  };
  const [lefts, rights] = [options(from), options(to)];
  if (capped) return null;
  // 候補は幅優先、follow は深さ優先で、同じ上限でも見る葉が違う。follow が葉を返すのに候補が
  // 空の端は、上限で探し切れていない。相手とそろうか確かめられないので、畳む
  const cut = (id: Y.ID | null, cands: Cand[] | null) =>
    id !== null && cands?.length === 0 && follow(doc, id) !== null;
  if (from && to && (cut(from, lefts) || cut(to, rights))) return null;
  // 組にする相手が無ければ、端 1 つで決める。候補があれば先頭（上限に当たらなければ follow と同じ葉）
  if (!lefts?.length || !rights?.length) {
    const one = (id: Y.ID | null, cands: Cand[] | null) =>
      cands?.[0]?.id ?? (id && follow(doc, id));
    return { from: one(from, lefts), to: one(to, rights) };
  }
  for (const left of lefts) {
    const right = rights.find((other) => aligned(index, left, other));
    if (right) return { from: left.id, to: right.id };
  }
  return null;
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

/**
 * 記録を 1 件足す。自分の書いた古い記録（自分の時計で MOVE_TTL_MS より前）はここで消す。他の人の
 * 記録は、その人の時計で書かれているので、OTHERS_GRACE_MS の余裕を足してから消す（閉じた接続の
 * 記録も、これで誰かが消す）。読み手が捨てる大きさ（MAX_LEAVES を超える）の
 * 記録は書かない。写しと同じトランザクションで呼ぶ
 */
export function pushRecord(doc: Y.Doc, blocks: MoveBlock[]): void {
  if (blocks.length === 0) return;
  const size = blocks.reduce((sum, block) => sum + block.runs.reduce((n, run) => n + run[3], 0), 0);
  if (size > MAX_LEAVES) return;
  const moves = doc.getArray<MoveRecord>(MOVES_FIELD);
  const now = new Date().getTime();
  const stale: number[] = [];
  let i = 0;
  for (let item = moves._start; item; item = item.right) {
    if (item.deleted) continue;
    const values = item.content.getContent() as unknown[];
    values.forEach((value, k) => {
      const at = (value as { at?: unknown } | null)?.at;
      const grace = item.id.client === doc.clientID ? 0 : OTHERS_GRACE_MS;
      if (typeof at === 'number' && at < now - MOVE_TTL_MS - grace) {
        stale.push(i + k);
      }
    });
    i += values.length;
  }
  for (const at of stale.reverse()) moves.delete(at, 1);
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

// ---- 読み手: 届いた記録に、自分のした同時の変更を当て直す ----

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

/** 葉の入っている段落の要素。gc 済みなら null */
function ownerOf(doc: Y.Doc, id: Y.ID): Y.XmlElement | null {
  const parent: unknown = itemOf(doc, id)?.parent;
  const owner: unknown = parent instanceof Y.XmlText ? parent._item?.parent : parent;
  return owner instanceof Y.XmlElement ? owner : null;
}

/** 記録の元の段落の要素。写された葉の item の親から引く */
function sourceBlock(doc: Y.Doc, block: Block): Y.XmlElement | null {
  for (const [from] of block.pairs) {
    const owner = ownerOf(doc, from);
    if (owner) return owner;
  }
  return null;
}

/**
 * 取り消しで戻す写し（to）と、その字の系譜（from）。前の当て直しで単位の削除が系譜の写しに
 * 置き換わっていることがあるので、手元で消した葉だけでなく系譜全体で単位を探す
 */
type Restore = { from: Y.ID[]; to: Y.ID };

/**
 * 消す当て直しで消す葉。足された記録の「元」の系譜（根と、そこからたどれる写し）ごとに決める。
 * 系譜のどれかを手元の操作で消していれば、写しを全部消す（kills だけに入る）。
 * そうでなければ、各段で残す 1 つ以外の写しを、その先の写しごと消す（doomed にも入る）。
 * 残す 1 つを決められない段では何も消さず、どの写しの先も見る。生死は見ずに挙げる
 */
function planKills(doc: Y.Doc, index: Index, blocks: Block[]) {
  const kills: Y.ID[] = [];
  const doomed: Y.ID[] = [];
  const restores: Restore[] = [];
  const roots = new Set<string>();
  /** id より先の写しを全部挙げる。visited は、輪になった壊れた記録で止まるため */
  const below = (id: Y.ID, visited = new Set<string>([key(id)])): Y.ID[] => {
    const out: Y.ID[] = [];
    for (const { to } of index.copies.get(key(id)) ?? []) {
      if (visited.has(key(to))) continue;
      visited.add(key(to));
      out.push(to, ...below(to, visited));
    }
    return out;
  };
  for (const block of blocks) {
    for (const [from] of block.pairs) {
      const root = rootOf(index, from);
      if (roots.has(key(root))) continue;
      roots.add(key(root));
      const copies = below(root);
      const deleted = [root, ...copies].filter((id) => userDeleted(doc, id));
      if (deleted.length > 0) {
        // 残す写しを消す前に引く
        const kept = heir(doc, root);
        if (isLive(doc, kept)) restores.push({ from: [root, ...copies], to: kept });
        kills.push(...copies);
        continue;
      }
      const queue = [root];
      for (let hops = MAX_HOPS; hops > 0 && queue.length > 0; hops -= 1) {
        const at = queue.shift()!;
        const top = best(doc, index, at);
        const all = index.copies.get(key(at)) ?? [];
        if (!top) {
          queue.push(...all.map((copy) => copy.to));
          continue;
        }
        for (const copy of all) {
          // 写し先の重なる壊れた記録で、残す葉を消さない
          if (copy === top || Y.compareIDs(copy.to, top.to)) continue;
          doomed.push(copy.to, ...below(copy.to, new Set([key(copy.to), key(top.to)])));
        }
        queue.push(top.to);
      }
    }
  }
  kills.push(...doomed);
  return { kills, doomed, restores };
}

/** 写された範囲。記録の 1 段落ぶんか、整理で消す写しを「消す葉 → 残す葉」の写しと見たもの */
type Span = { span: Pick<Block, 'head' | 'tail' | 'pairs'>; yBlock: Y.XmlElement };

/**
 * 整理で消す写しを、段落ごとに「消す葉 → 残す葉」の写しとして表す。文書には書かない
 * （誰でも同じものを計算できる）。消す側の段落へ打った字を、分割の記録と同じ処理で残す側へ移す。
 * head / tail は、消す葉の前 / 後ろに、消さない生きている写しが無いこと
 */
function doomedSpans(doc: Y.Doc, index: Index, doomed: Y.ID[]): Span[] {
  const byOwner = new Map<Y.XmlElement, Set<string>>();
  for (const id of doomed) {
    const owner = ownerOf(doc, id);
    if (!owner) continue;
    const keys = byOwner.get(owner) ?? new Set<string>();
    byOwner.set(owner, keys);
    keys.add(key(id));
  }
  const spans: Span[] = [];
  for (const [yBlock, keys] of byOwner) {
    const leaves = allLeaves(yBlock);
    const gone = leaves.map((leaf) => keys.has(key(leaf.id)));
    // 写しでない葉（誰かが打った字）は数えない。段落の端へ打った字も、消す葉と一緒に移す
    const kept = leaves.map(
      (leaf, i) => !gone[i] && !leaf.item.deleted && index.origin.has(key(leaf.id)),
    );
    spans.push({
      yBlock,
      span: {
        head: !kept.slice(0, gone.indexOf(true)).some(Boolean),
        tail: !kept.slice(gone.lastIndexOf(true) + 1).some(Boolean),
        pairs: leaves.filter((_, i) => gone[i]).map(({ id }) => [id, heir(doc, id)]),
      },
    });
  }
  return spans;
}

type Insert = { ids: Y.ID[]; text: string; after: Y.ID | null; before: Y.ID | null };

/**
 * 移す当て直しの対象。写された範囲の中に残った、自分の打った字（生きていて、どの記録の
 * 「元」にも「写した先」にも入っていない字。写しは打った字ではない）。
 * taken は、先の記録が移すと決めた字。束ねて届いた 2 つの記録が同じ字を 2 回移さないように、
 * 記録の順で先のものだけが移す
 */
function planMoves(doc: Y.Doc, index: Index, { span, yBlock }: Span, taken: Set<string>) {
  const inserts: Insert[] = [];
  const copyOf = new Map(span.pairs.map(([from, to]) => [key(from), to]));
  const leaves = allLeaves(yBlock);
  const copied = leaves.map((leaf) => copyOf.has(key(leaf.id)));
  const first = copied.indexOf(true);
  const last = copied.lastIndexOf(true);
  let run: Insert | null = null;
  leaves.forEach((leaf, i) => {
    if (copied[i]) {
      run = null;
      return;
    }
    const at = key(leaf.id);
    const mine =
      leaf.id.client === doc.clientID &&
      leaf.char !== null &&
      !leaf.item.deleted &&
      !index.copies.has(at) &&
      !index.origin.has(at) &&
      !taken.has(at);
    if (!mine || !((i > first || span.head) && (i < last || span.tail))) return;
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
    taken.add(at);
    run.ids.push(leaf.id);
    run.text += leaf.char;
  });
  return inserts;
}

/**
 * 控えた字（親の要素ごと消えた自分の字）のうち、この回に届いた記録が同じ段落の葉を写したものを移す。
 * 記録ごとに、planMoves と同じく写された範囲（head / tail）の中の字だけを移す。行き先は、並びを
 * 前へたどって最初に当たるその記録の写された葉の写しの直後。無ければ後ろへたどって最初に当たる
 * 葉の写しの手前。どちらも無ければ控えたままにする。
 * 字そのものが誰かの記録の「元」に入っていれば（相手が見て写した）、移さずに捨てる
 */
function planLost(doc: Y.Doc, ledger: Ledger, index: Index, blocks: Block[]): Insert[] {
  if (ledger.lost.length === 0) return [];
  const inserts: Insert[] = [];
  ledger.lost = ledger.lost.filter(({ leaves }) => {
    for (const leaf of leaves) if (index.copies.has(key(leaf.id))) leaf.char = null;
    for (const block of blocks) {
      const from = new Set(block.pairs.map(([id]) => key(id)));
      const copied = leaves.map(({ id }) => from.has(key(id)));
      const first = copied.indexOf(true);
      const last = copied.lastIndexOf(true);
      if (first < 0) continue;
      let run: Insert | null = null;
      leaves.forEach((leaf, i) => {
        if (copied[i]) {
          run = null;
          return;
        }
        if (leaf.char === null) return;
        if (!((i > first || block.head) && (i < last || block.tail))) return;
        if (!run) {
          const prev = copied.lastIndexOf(true, i);
          const next = copied.indexOf(true, i);
          const after = prev >= 0 ? follow(doc, leaves[prev]!.id) : null;
          const before = !after && next >= 0 ? follow(doc, leaves[next]!.id) : null;
          if (!after && !before) return;
          run = { ids: [], text: '', after, before };
          inserts.push(run);
        }
        run.ids.push(leaf.id);
        // ID は UTF-16 の 1 単位ごとに振られる
        run.text += leaf.char;
        leaf.char = null;
      });
    }
    return leaves.some(({ char }) => char !== null);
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

/**
 * 自分の字を写しへ移し、移した対応を同じトランザクションに記録する（他の人が移した先を追える。
 * 元の字を手元の操作で消していた人は、この記録を受けて移した先を消す）。移した対応を返す
 */
function applyMoves(doc: Y.Doc, inserts: Insert[]): [Y.ID, Y.ID][] {
  const blocks: MoveBlock[] = [];
  const moved: [Y.ID, Y.ID][] = [];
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
    for (const id of ids) remove(doc, id);
    // 属性は渡さず、行き先の左隣の装飾を引き継ぐ
    target.insert(index, text);
    const pairs: [Y.ID, Y.ID][] = [];
    ids.forEach((id, i) => {
      const made = Y.createRelativePositionFromTypeIndex(target, index + i, 0).item;
      if (made) pairs.push([id, made]);
    });
    if (pairs.length > 0) blocks.push({ head: false, tail: false, runs: toRuns(pairs) });
    moved.push(...pairs);
  }
  pushRecord(doc, blocks);
  return moved;
}

/**
 * 移した字を、その字を打った取り消しの単位へ足す。1 回の取り消しで字が消え、やり直すと
 * 移した先へ戻る。単位が見つからない字は何もしない（取り消しでは消えず、移した先に残る）
 */
export function joinUndo(undoManager: Y.UndoManager, pairs: [Y.ID, Y.ID][]) {
  type Unit = Y.UndoManager['undoStack'][number];
  const found = new Map<Unit, { from: Y.ID[]; to: Y.ID[] }>();
  for (const [from, to] of pairs) {
    let unit: Unit | null = null;
    for (let i = undoManager.undoStack.length - 1; i >= 0 && !unit; i -= 1) {
      if (Y.isDeleted(undoManager.undoStack[i]!.insertions, from)) unit = undoManager.undoStack[i]!;
    }
    if (!unit) continue;
    const ids = found.get(unit) ?? { from: [], to: [] };
    found.set(unit, ids);
    ids.from.push(from);
    ids.to.push(to);
  }
  for (const [unit, { from, to }] of found) {
    unit.insertions = Y.mergeDeleteSets([unit.insertions, rangesOf(to)]);
    unit.deletions = Y.mergeDeleteSets([unit.deletions, rangesOf(from)]);
  }
}

/** 区間の集まりから ids を抜く */
function withoutIds(ranges: Ranges, ids: Y.ID[]): Ranges {
  const drop = new Set(ids.map(key));
  const kept: Y.ID[] = [];
  ranges.clients.forEach((items, client) => {
    for (const { clock, len } of items) {
      for (let k = clock; k < clock + len; k += 1) {
        if (!drop.has(`${client}:${k}`)) kept.push(Y.createID(client, k));
      }
    }
  });
  return rangesOf(kept);
}

/**
 * 手元の操作で消した字の写しを当て直しで消したら、その字を消した取り消しの単位で、消した字を
 * 写しに置き換える。取り消すと写しの段落へ戻る（元の字のままだと分割の前の段落へ戻り、
 * 両方を残すと二重に戻る）。単位が見つからない字は何もしない。
 * 単位ごとにまとめて 1 回で組み直す（字ごとに組み直すと、消した字数の 2 乗になる）
 */
function joinUndoDeletions(undoManager: Y.UndoManager, restores: Restore[]) {
  type Unit = Y.UndoManager['undoStack'][number];
  const found = new Map<Unit, { from: Y.ID[]; to: Y.ID[] }>();
  for (const { from, to } of restores) {
    // 字を打った単位は、joinUndo が移した元の字を deletions に足しているので除く
    const unit = undoManager.undoStack.findLast((item) =>
      from.some((id) => Y.isDeleted(item.deletions, id) && !Y.isDeleted(item.insertions, id)),
    );
    if (!unit) continue;
    const ids = found.get(unit) ?? { from: [], to: [] };
    found.set(unit, ids);
    ids.from.push(...from);
    ids.to.push(to);
  }
  for (const [unit, { from, to }] of found) {
    unit.deletions = Y.mergeDeleteSets([withoutIds(unit.deletions, from), rangesOf(to)]);
  }
}

/**
 * 当て直しを 1 つのトランザクションで書く。移す方を先に書く（行き先の葉が生きているうちに
 * 位置を解く）。origin は取り消しの追跡の対象でないので、取り消しの単位を作らず、やり直しの
 * 履歴も消さない
 */
function write(
  doc: Y.Doc,
  inserts: Insert[],
  kills: Y.ID[],
  undoManager: Y.UndoManager | null,
  restores: Restore[] = [],
) {
  if (inserts.length + kills.length === 0) return;
  let moved: [Y.ID, Y.ID][] = [];
  // 取り消しで作り直せるよう、消す写しの中身を gc させない（UndoManager が追う削除と同じ扱い）
  if (undoManager) for (const { to } of restores) itemOf(doc, to)!.keep = true;
  doc.transact(() => {
    moved = applyMoves(doc, inserts);
    for (const id of kills) remove(doc, id);
  }, REPAIR_ORIGIN);
  if (undoManager) {
    joinUndo(undoManager, moved);
    joinUndoDeletions(undoManager, restores);
  }
}

/**
 * 届いた記録への当て直し。記録が届いたトランザクションの afterTransaction で呼ぶ
 * （observer の中で書くと、y-tiptap の描き直しより先に木が変わる）。
 * hold が真を返した段落の移す当て直しは行わず、戻り値で返す
 */
function repair(
  doc: Y.Doc,
  added: Set<Y.Item>,
  hold: (yBlock: Y.XmlElement) => boolean,
  undoManager: Y.UndoManager | null,
): Span[] {
  const index = moveIndex(doc);
  const blocks = index.blocks.filter((block) => added.has(block.source));
  const theirs = blocks.filter((block) => block.by !== doc.clientID);
  // 自分の記録だけの回は何もしない
  if (theirs.length === 0) return [];
  const { kills, doomed, restores } = planKills(doc, index, blocks);
  const spans: Span[] = [];
  for (const span of theirs) {
    const yBlock = sourceBlock(doc, span);
    if (yBlock) spans.push({ span, yBlock });
  }
  spans.push(...doomedSpans(doc, index, doomed));
  const held: Span[] = [];
  const inserts: Insert[] = [];
  const taken = new Set<string>();
  for (const span of spans) {
    if (hold(span.yBlock)) held.push(span);
    else inserts.push(...planMoves(doc, index, span, taken));
  }
  // 親の要素ごと消えた字は、変換中でも待たずに移す（画面からは消えている）
  inserts.push(...planLost(doc, ledgerOf(doc), index, theirs));
  // 束ねて届いた 2 重の写しで、行き先がこの回に消す写しなら、残す側の対応する葉へ向ける
  const dead = new Set(doomed.map(key));
  const kept = (id: Y.ID | null) => (id && dead.has(key(id)) ? heir(doc, id) : id);
  for (const insert of inserts) {
    insert.after = kept(insert.after);
    insert.before = kept(insert.before);
  }
  write(doc, inserts, kills, undoManager, restores);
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
          // 手元の状態の afterTransaction を、下の当て直しより先に結ぶ
          const ledger = ledgerOf(doc);
          let handled: unknown = null;
          // IME の変換中に届いた記録。確定の後に移す
          let held: Span[] = [];
          const undoManager = () =>
            (yUndoPluginKey.getState(view.state) as { undoManager?: Y.UndoManager } | undefined)
              ?.undoManager ?? null;
          const after = (ytr: Y.Transaction) => {
            const job = ledger.queued;
            if (job?.ytr !== ytr) return;
            // afterTransaction の中で投げると、更新の適用が止まる
            try {
              const hold = (yBlock: Y.XmlElement) => view.composing && !yBlock._item?.deleted;
              held.push(...repair(doc, job.added, hold, undoManager()));
            } catch (error) {
              console.error('collab-move: 当て直しに失敗しました', error);
            }
          };
          const composed = () =>
            setTimeout(() => {
              const spans = held;
              held = [];
              if (view.isDestroyed || spans.length === 0) return;
              const index = moveIndex(doc);
              const taken = new Set<string>();
              const inserts = spans.flatMap((span) => planMoves(doc, index, span, taken));
              write(doc, inserts, [], undoManager());
            }, 0);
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
              doc.off('afterTransaction', after);
              view.dom.removeEventListener('compositionend', composed);
            },
          };
        },
      }),
    ];
  },
});
