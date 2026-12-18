/**
 * ドキュメントのエディタのメンション。名前の引き表を NodeView に渡す入れ物と、`@` で開く候補の絞り込み。
 * 引き表は担当者候補（`assignable-users`）から作る。表に無い利用者は「不明な利用者」の札になる。
 * shortcut: プロジェクトの外の利用者・退会した利用者の名前は出せない。要るならサーバーから
 * コメントと同じ `mentions` の表を返す
 */
import { type MentionTable, type MentionUser, lookup } from '@/lib/comment-mention';

export type MentionSource = {
  lookup: (id: string) => MentionUser | undefined;
  currentUserId: () => string | null;
  /** 表が替わったら呼ぶ。返り値で解除する */
  subscribe: (listener: () => void) => () => void;
};

export function createMentionSource() {
  let table: MentionTable = {};
  let me: string | null = null;
  const listeners = new Set<() => void>();
  return {
    lookup: (id: string) => lookup(table, id),
    currentUserId: () => me,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    set(next: MentionTable, currentUserId: string | null) {
      table = next;
      me = currentUserId;
      for (const listener of listeners) listener();
    },
  } satisfies MentionSource & { set: unknown };
}
