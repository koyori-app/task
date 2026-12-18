/**
 * render-description の描画の本体。Elysia を読まないので、Storybook（ブラウザ）からも同じ描画を呼べる
 * （コメント・指摘の story は `useRenderedComment` の送り先をこれに替える）。
 */
import type { MentionTable } from '@/lib/comment-mention';
import { renderDescription } from '@/lib/markup-renderer';

/** 脚注 id の接頭辞になる scope の字種と長さ。 */
export const SCOPE_RE = /^[A-Za-z0-9_-]{1,64}$/;

export type RenderInput = {
  description: string;
  scope: string;
  profile?: 'comment';
  tenant?: string;
  mentions?: MentionTable;
  currentUserId?: string | null;
};

/** 1 つの本文を描く。描画の失敗は null（呼び出し側はプレーン表示へ倒す） */
export async function renderOne(input: RenderInput): Promise<string | null> {
  if (!input.description) return null;
  const { tenant } = input;
  try {
    // scope は呼び出し側が決定的な値を送る（task-<uuid> / doc-<uuid> / comment-<id>）。同じ断片なら
    // SSR の +data.ts と両経路で脚注 id が一致する。tenant は KEY-N のリンク先で、
    // 字種外ならプラグイン側が何もしない（fail-closed）
    return await renderDescription(input.description, {
      scope: input.scope,
      ...(input.profile ? { profile: input.profile } : {}),
      ...(tenant ? { taskRef: { tenant } } : {}),
      // メンションの印を札にする表（API の `mentions`）。省略なら印は素の文字のまま
      mentions: input.mentions,
      // 本人へのメンションの札を強調する。描くのは送られた表の字だけなので、権限の境は動かない
      ...(input.currentUserId ? { currentUserId: input.currentUserId } : {}),
      // いま入れる者の札をプロフィールへの link にする。詳細ページ（+data.ts）と同じく、
      // 道は利用者の id とテナントだけで組む。tenant は body の字種の縛りを通った値で、
      // 無い時（ドキュメントは送らない）は札を link にしない
      mentionTenant: tenant,
    });
  } catch (error) {
    // 描画失敗で 500 を返すと、呼び出し側は説明以外も含めて壊れたように見える。
    // 説明の KFM 表示は付加価値なので null へ倒し、プレーン表示を選ばせる。
    // fn / fnref を含む scope も renderDescription が throw するのでここへ来る
    console.error('[render-description] failed', error);
    return null;
  }
}

/**
 * まとめて描く形の本体。入力と同じ順に返す。scope が不正な要素だけをプレーン表示（null）にする。
 * 順に描く（並べても同じイベントループを使うので速くならず、他の要求を長く待たせる）
 */
export async function renderBatch(
  items: readonly RenderInput[],
): Promise<{ html: string | null }[]> {
  const rendered: { html: string | null }[] = [];
  for (const item of items) {
    rendered.push({ html: SCOPE_RE.test(item.scope) ? await renderOne(item) : null });
  }
  return rendered;
}
