/**
 * 共同編集で、段落の途中の Enter が他の人の入力を壊さないようにする（TASK-669）。
 *
 * y-tiptap は段落を分割すると前半の要素を残し、後半を新しい要素へ写す。後半で入力している人が
 * 居ると、その人の同時の削除は写しに効かず（消した字が残る）、同時の入力は前半の末尾へ入る。
 * 他の人のカーソルが分割の位置より後ろに多いときは、逆に後半の要素を残して前半を写す。
 * 受け手の側では、カーソルの左の字か行内の要素が残っていれば、Yjs の位置どおりにカーソルを置き直す
 * （y-tiptap は段落の文字列が変わると、前半の段落へカーソルを移す）。
 *
 * 範囲選択の端は、左端を右隣の葉の手前に、右端を左隣の葉の直後に結ぶ（TASK-935）。y-tiptap は
 * 両端を同じ形の相対位置で持つので、端へ入った相手の字が選択に入る。
 *
 * 写した字の対応の記録と、同時の変更の当て直しは `collab-move.ts` にある（TASK-934）。
 *
 * 拡張の配列の先頭に置く。候補の一覧・入力規則（``` など）・リストの Enter より後に通すため。
 */
import { type Editor, Extension } from '@tiptap/core';
import type { ResolvedPos } from '@tiptap/pm/model';
import { Plugin, PluginKey, TextSelection } from '@tiptap/pm/state';
import { canSplit } from '@tiptap/pm/transform';
import { relativePositionToAbsolutePosition, ySyncPluginKey } from '@tiptap/y-tiptap';
import type { Awareness } from 'y-protocols/awareness';
import * as Y from 'yjs';

import { blockOf, follow, leavesAt, liveLeaves, pushRecord, yBlockAt } from './collab-move';

type Delta = { insert: string; attributes?: Record<string, unknown> }[];
type Sync = {
  doc: Y.Doc;
  type: Y.XmlFragment;
  binding: {
    mapping: Map<unknown, unknown>;
    beforeTransactionSelection: {
      type: string;
      anchor: Y.RelativePosition;
      head: Y.RelativePosition;
    } | null;
  };
};

/** Enter を既存の処理（リストの項目の分割）に任せる親 */
const OWN_ENTER = ['listItem', 'taskItem'];

function headOfDelta(delta: Delta, length: number): Delta {
  const head: Delta = [];
  let rest = length;
  for (const op of delta) {
    if (rest <= 0) break;
    head.push({ ...op, insert: op.insert.slice(0, rest) });
    rest -= op.insert.length;
  }
  return head;
}

const absolute = (sync: Sync, position: Y.RelativePosition) =>
  relativePositionToAbsolutePosition(sync.doc, sync.type, position, sync.binding.mapping as never);

/**
 * 他の人のカーソルの位置。awareness は更新より先に届くので、まだ届いていない字を指すことがある。
 * そのときは、その人の届いている最後の字で代える。その字がカーソルのあるテキストに無ければ、
 * テキストの末尾で代える。届いているのに解決できない位置は null（数えない）
 */
function remoteCursor(sync: Sync, head: unknown): number | null {
  const position = Y.createRelativePositionFromJSON(head);
  const at = absolute(sync, position);
  if (at !== null || !position.item) return at;
  const { client, clock } = position.item;
  const known = Y.getState(sync.doc.store, client);
  if (known > clock) return null;
  if (known > 0) {
    const item = Y.createID(client, known - 1);
    const last = Y.createRelativePositionFromJSON({ ...(head as object), item });
    const text = Y.createAbsolutePositionFromRelativePosition(last, sync.doc)?.type;
    if (text && Y.compareIDs(text._item?.id ?? null, position.type)) return absolute(sync, last);
  }
  const end = { ...(head as object), item: null, assoc: 0 };
  return absolute(sync, Y.createRelativePositionFromJSON(end));
}

/**
 * 位置の左にある行内の要素（画像・メンション・改行）の Yjs の ID。左が字か段落の先頭なら null。
 * 文字のノードの数は PM と Yjs で合わないことがあるので、要素だけを数えて対応づける
 */
function leftInlineId(sync: Sync, $pos: ResolvedPos): Y.ID | null {
  const left = $pos.nodeBefore;
  if (!left?.isInline || left.isText) return null;
  let count = 0;
  $pos.parent.forEach((node, offset) => {
    if (!node.isText && offset < $pos.parentOffset) count += 1;
  });
  const elements = yBlockAt(sync, $pos)
    ?.toArray()
    .filter((child) => child instanceof Y.XmlElement);
  const element = elements?.[count - 1];
  return element?.nodeName === left.type.name ? element._item!.id : null;
}

/** 後半の要素を残して分割する。条件に合わなければ何もせず false を返す（既存の Enter に任せる） */
function splitKeepingTail(editor: Editor, awareness: Awareness): boolean {
  const { state, view } = editor;
  const { $from, empty } = state.selection;
  const block = $from.parent;
  const sync = ySyncPluginKey.getState(state) as Sync | undefined;
  const offset = $from.parentOffset;
  if (!sync || !empty || !block.isTextblock || block.type.spec.code) return false;
  if (offset === 0 || offset === block.content.size) return false;
  // スキーマが許さない分割（段落 1 つの表のセルなど）を Yjs へ書くと、y-tiptap が親ごと消す
  if (!canSplit(state.doc, $from.pos)) return false;
  for (let depth = $from.depth - 1; depth > 0; depth -= 1) {
    if (OWN_ENTER.includes($from.node(depth).type.name)) return false;
  }
  let inline = true;
  block.forEach((node) => {
    if (!node.isText && node.nodeSize !== 1) inline = false;
  });
  if (!inline) return false;

  let after = 0;
  let before = 0;
  for (const [clientId, remote] of awareness.getStates()) {
    const head = (remote as { cursor?: { head?: unknown } }).cursor?.head;
    if (clientId === awareness.clientID || !head) continue;
    const at = remoteCursor(sync, head);
    if (at === null || at < $from.start() || at > $from.end()) continue;
    if (at < $from.pos) before += 1;
    else after += 1;
  }
  if (after <= before) return false;

  const yBlock = yBlockAt(sync, $from);
  if (!yBlock) return false;
  const parent = yBlock.parent as Y.XmlFragment;
  const index = $from.index($from.depth - 1);
  const ySize = yBlock
    .toArray()
    .reduce((sum, child) => sum + (child instanceof Y.XmlText ? child.length : 1), 0);
  if (ySize !== block.content.size) return false;

  // 前半の写しを作る。丸ごと前半に入る子は複製し、位置をまたぐテキストは頭だけを写す
  const head: (Y.XmlElement | Y.XmlText)[] = [];
  let rest = offset;
  let whole = 0;
  let textCut = 0;
  for (const child of yBlock.toArray()) {
    if (rest === 0) break;
    if (!(child instanceof Y.XmlText) && !(child instanceof Y.XmlElement)) return false;
    const size = child instanceof Y.XmlText ? child.length : 1;
    if (size <= rest) {
      head.push(child.clone());
      whole += 1;
      rest -= size;
      continue;
    }
    if (!(child instanceof Y.XmlText)) return false;
    const part = new Y.XmlText();
    part.applyDelta(headOfDelta(child.toDelta() as Delta, rest));
    head.push(part);
    textCut = rest;
    rest = 0;
  }
  if (rest !== 0) return false;

  // origin を y-tiptap のものにして、取り消しの対象にする。結び付けが PM の文書を描き直す
  const old = liveLeaves(yBlock);
  sync.doc.transact(() => {
    const element = new Y.XmlElement(yBlock.nodeName);
    for (const [key, value] of Object.entries(yBlock.getAttributes())) {
      element.setAttribute(key, value as string);
    }
    element.insert(0, head);
    if (textCut > 0) (yBlock.get(whole) as Y.XmlText).delete(0, textCut);
    if (whole > 0) yBlock.delete(0, whole);
    parent.insert(index, [element]);
    // 前半の写しの対応を、同じトランザクションで記録する
    const copy = blockOf(old, new Map(liveLeaves(element).entries()), sync.doc);
    if (copy) pushRecord(sync.doc, [copy]);
  }, ySyncPluginKey);

  // カーソルの左の字は前半へ写して消したので、y-tiptap は前半の末尾へ戻す。通常の分割と同じく、
  // 後半の先頭へ置き、次に打つ字の装飾も引き継ぐ
  const { splittableMarks } = editor.extensionManager;
  const marks = (state.storedMarks ?? $from.marks()).filter((mark) =>
    splittableMarks.includes(mark.type.name),
  );
  const { tr } = view.state;
  tr.setSelection(TextSelection.create(tr.doc, $from.pos + 2));
  view.dispatch(tr.ensureMarks(marks).scrollIntoView());
  return true;
}

/** 位置が、消されていない字に付いていれば真。段落の先頭や行内の要素の直後の位置は偽 */
function onLivingChar(doc: Y.Doc, { item: id }: Y.RelativePosition): boolean {
  const item = id && Y.getItem(doc.store, id);
  return !!item && !item.deleted && item.content instanceof Y.ContentString;
}

export const CollabSplit = Extension.create<{ awareness: Awareness | null }>({
  name: 'collabSplit',
  addOptions: () => ({ awareness: null }),
  addKeyboardShortcuts() {
    return {
      Enter: () =>
        !!this.options.awareness &&
        this.editor.isEditable &&
        !this.editor.view.composing &&
        splitKeepingTail(this.editor, this.options.awareness),
    };
  },
  addProseMirrorPlugins() {
    let left: { anchor: Y.ID | null; head: Y.ID | null } = { anchor: null, head: null };
    // 範囲選択の端の葉。左端は右隣、右端は左隣。カーソルだけのときは null
    let range: { from: Y.ID | null; to: Y.ID | null; forward: boolean } | null = null;
    return [
      new Plugin({
        key: new PluginKey('collabSplitSelection'),
        view(view) {
          const { doc } = ySyncPluginKey.getState(view.state) as Sync;
          // y-tiptap が beforeTransactionSelection を取るのと同じ時機に取る
          const record = () => {
            const sync = ySyncPluginKey.getState(view.state) as Sync;
            const { selection } = view.state;
            const { $anchor, $head, $from, $to } = selection;
            left = { anchor: leftInlineId(sync, $anchor), head: leftInlineId(sync, $head) };
            range =
              selection.empty || !(selection instanceof TextSelection)
                ? null
                : {
                    from: leavesAt(sync, $from)?.[$from.parentOffset] ?? null,
                    to: leavesAt(sync, $to)?.[$to.parentOffset - 1] ?? null,
                    forward: $anchor.pos <= $head.pos,
                  };
          };
          doc.on('beforeAllTransactions', record);
          return { destroy: () => doc.off('beforeAllTransactions', record) };
        },
        appendTransaction(transactions, _old, state) {
          const meta = transactions
            .map(
              (tr) =>
                tr.getMeta(ySyncPluginKey) as
                  | { isChangeOrigin?: boolean; isUndoRedoOperation?: boolean }
                  | undefined,
            )
            .find((value) => value?.isChangeOrigin);
          const sync = ySyncPluginKey.getState(state) as Sync | undefined;
          const before = sync?.binding.beforeTransactionSelection;
          if (!meta || meta.isUndoRedoOperation || !sync || !before) return null;
          if (!(state.selection instanceof TextSelection)) return null;
          if (before.type !== 'text') return null;
          // 決められない端は、y-tiptap の結果のままにする
          const kept = (position: Y.RelativePosition, id: Y.ID | null, $now: ResolvedPos) => {
            const at = absolute(sync, position);
            if (onLivingChar(sync.doc, position)) return at ?? $now.pos;
            // 左の葉が消えていて写されていれば、写した先の直後。生きているときは下の処理のまま
            const leftId = id ?? (position.assoc < 0 ? position.item : null);
            const moved =
              leftId && Y.getState(sync.doc.store, leftId.client) > leftId.clock
                ? follow(sync.doc, leftId)
                : null;
            if (moved && !Y.compareIDs(moved, leftId)) {
              const to = absolute(sync, new Y.RelativePosition(null, null, moved, -1));
              if (to !== null) return to;
            }
            // 行内の要素の直後の位置は、左の要素を指さない。後ろに字が増えたり写されたりしても
            // 追えるように、左の要素の ID から位置を求める
            const item = id && Y.getItem(sync.doc.store, id);
            if (!item || item.deleted) return $now.pos;
            const after = absolute(sync, new Y.RelativePosition(null, null, id, -1));
            if (after === null) return $now.pos;
            if (!state.doc.resolve(after).sameParent($now)) return after;
            // 同じ段落に残っていれば、間に入った相手の字を選択の範囲に入れないように動かさない。
            // ただし y-tiptap は段落の中の古い位置へ戻すことがあるので、両隣の間に収める
            return Math.max(after, Math.min($now.pos, at ?? $now.pos));
          };
          let anchor = kept(before.anchor, left.anchor, state.selection.$anchor);
          let head = kept(before.head, left.head, state.selection.$head);
          if (range) {
            // 端の葉が消えていれば写した先。葉が無い・写しも無い・解けない端は、上の結果のまま
            const edge = (live: Y.ID | null, assoc: number, fallback: number) => {
              const at = live && absolute(sync, new Y.RelativePosition(null, null, live, assoc));
              return at ?? fallback;
            };
            // 2 重の写しの残す 1 つが決まらない端は、相手の端が進んだ枝へ寄せる。別々の枝へ
            // 分かれると、間に挟まった写しの段落が選択に入る
            const pair = (id: Y.ID | null, near: Y.ID | null) => id && follow(sync.doc, id, near);
            const start = pair(range.from, pair(range.to, null));
            const end = pair(range.to, start);
            const from = edge(start, 0, Math.min(anchor, head));
            const to = Math.max(from, edge(end, -1, Math.max(anchor, head)));
            anchor = range.forward ? from : to;
            head = range.forward ? to : from;
          }
          if (anchor === state.selection.anchor && head === state.selection.head) return null;
          return state.tr.setSelection(
            TextSelection.between(state.doc.resolve(anchor), state.doc.resolve(head)),
          );
        },
      }),
    ];
  },
});
