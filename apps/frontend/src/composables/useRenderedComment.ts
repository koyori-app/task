import { onScopeDispose, ref, watchEffect, type Ref } from 'vue';

import { codePointLength } from '@/lib/code-points';
import { findMarkers, lookup, type MentionTable } from '@/lib/comment-mention';
import { RENDER_DESCRIPTION_PATH } from '@/composables/useRenderedDescription';

/**
 * コメント・レビューの指摘の本文を、サーバ（POST /internal/render-description）でまとめて KFM 描画する。
 *
 * KFM の描画器をブラウザへ載せると、描画器一式と starry-night の onig.wasm を読み、件数ぶん
 * メインスレッドで描くことになる（TASK-650）。同じ tick に mount した本文を 1 回の POST にまとめ、
 * HTML だけを受け取る。失敗したら呼び出し側は素の文字で出す。
 */
export type RenderItem = {
  description: string;
  /** 脚注 id の接頭辞。断片ごとに決定的な値（`comment-<id>` / `finding-<id>`） */
  scope: string;
  profile?: 'comment';
  /** KEY-N と札のリンク先のテナント（表示用 id） */
  tenant?: string;
  mentions?: MentionTable;
  currentUserId?: string | null;
};

// サーバ（server/middlewares/render-description.ts）の上限と同じ値。向こうを import すると
// 描画器ごとクライアントへ載るので、値だけ写す。文字数は backend の本文の上限と同じく code point で数える
const MAX_BATCH_ITEMS = 32;
const MAX_BATCH_CHARS = 65_536;
const MAX_BATCH_BYTES = MAX_BATCH_CHARS * 8;
/** `{"items":[` と `]}` と区切りの分 */
const ENVELOPE_BYTES = 64;
/** 描いた HTML を覚える件数。開き直した画面で素の文字を一瞬出さない */
const CACHE_MAX = 500;

export type RenderTransport = (items: RenderItem[]) => Promise<{ html: string | null }[]>;

/** 描画の口へ送る。応答が ok でなければ投げる */
const postToServer: RenderTransport = async (items) => {
  const response = await fetch(RENDER_DESCRIPTION_PATH, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ items }),
  });
  if (!response.ok) throw new Error(`render-description failed with ${response.status}`);
  return ((await response.json()) as { items: { html: string | null }[] }).items;
};

let transport: RenderTransport = postToServer;

/**
 * Storybook 用。描画の口の代わりに描く関数を差し込む（Storybook にはサーバの口が無い）。
 * 製品のコードからは呼ばない。引数を省くと口へ送る形に戻す
 */
export function setRenderTransport(next: RenderTransport = postToServer) {
  transport = next;
}

type Job = {
  item: RenderItem;
  key: string;
  bytes: number;
  resolve: (html: string | null) => void;
};

const cache = new Map<string, string | null>();
let queue: Job[] = [];

function remember(key: string, html: string | null) {
  if (cache.size >= CACHE_MAX) cache.delete(cache.keys().next().value as string);
  cache.set(key, html);
}

/** 件数・文字数・バイト数の上限に収まるように分ける */
function split(jobs: Job[]): Job[][] {
  const batches: Job[][] = [];
  let current: Job[] = [];
  let chars = 0;
  let bytes = ENVELOPE_BYTES;
  for (const job of jobs) {
    const length = codePointLength(job.item.description);
    const full =
      current.length === MAX_BATCH_ITEMS ||
      chars + length > MAX_BATCH_CHARS ||
      bytes + job.bytes + 1 > MAX_BATCH_BYTES;
    if (current.length && full) {
      batches.push(current);
      current = [];
      chars = 0;
      bytes = ENVELOPE_BYTES;
    }
    current.push(job);
    chars += length;
    bytes += job.bytes + 1;
  }
  if (current.length) batches.push(current);
  return batches;
}

async function send(batch: Job[]) {
  try {
    const items = await transport(batch.map((job) => job.item));
    batch.forEach((job, index) => {
      const html = items[index]?.html ?? null;
      remember(job.key, html);
      job.resolve(html);
    });
  } catch {
    // 一時的な不調も入力由来の拒否も素の文字へ倒す。覚えないので、次の mount で描き直す
    for (const job of batch) job.resolve(null);
  }
}

function flush() {
  const jobs = queue;
  queue = [];
  for (const batch of split(jobs)) void send(batch);
}

/** 覚えている描画結果。無ければ undefined */
function cachedComment(item: RenderItem): string | null | undefined {
  return cache.get(JSON.stringify(item));
}

/** 本文を描く。同じ tick に頼まれた本文はまとめて送る。失敗は null */
export function renderComment(item: RenderItem): Promise<string | null> {
  const key = JSON.stringify(item);
  const cached = cache.get(key);
  if (cached !== undefined) return Promise.resolve(cached);
  const bytes = new TextEncoder().encode(key).byteLength;
  // 1 件で上限を超える本文は送らない（その本文だけ素の文字で出す）
  if (
    codePointLength(item.description) > MAX_BATCH_CHARS ||
    bytes + ENVELOPE_BYTES > MAX_BATCH_BYTES
  ) {
    return Promise.resolve(null);
  }
  return new Promise((resolve) => {
    if (!queue.length) queueMicrotask(flush);
    queue.push({ item, key, bytes, resolve });
  });
}

/** 本文が使う印の分だけの表。一覧の表をそのまま送ると、本文ごとに大きな表を送ることになる */
export function mentionsUsedIn(body: string, table: MentionTable): MentionTable {
  const used: MentionTable = {};
  for (const { id } of findMarkers(body)) {
    const user = lookup(table, id);
    if (user) used[id] = user;
  }
  return used;
}

/** 試験用。覚えた結果と送る前の列を捨てる */
export function resetRenderedComments() {
  cache.clear();
  queue = [];
}

/**
 * `input` が返す本文の描画結果。描き終わるまでは前の結果（初めは null）のままにし、
 * 古い描画が後から終わっても新しい結果を上書きしない。SSR と `input` が null の時は null。
 */
export function useRenderedComment(input: () => RenderItem | null): Ref<string | null> {
  const html = ref<string | null>(null);
  let version = 0;
  watchEffect(() => {
    const current = ++version;
    const item = input();
    if (!item || typeof window === 'undefined') {
      html.value = null;
      return;
    }
    const cached = cachedComment(item);
    if (cached !== undefined) {
      html.value = cached;
      return;
    }
    void renderComment(item).then((rendered) => {
      if (current === version) html.value = rendered;
    });
  });
  onScopeDispose(() => {
    version += 1;
  });
  return html;
}
