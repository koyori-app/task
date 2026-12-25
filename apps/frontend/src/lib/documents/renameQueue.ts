import type { QueryClient } from '@tanstack/vue-query';

/** 文書ごとの改名の送信の列。画面を作り直しても、同じ QueryClient の中では同じ列に並ぶ */
const queues = new WeakMap<QueryClient, Map<string, Promise<void>>>();

/**
 * 同じ fileKey の job を、入れた順に 1 つずつ走らせる。job が失敗しても、後の job は走る。
 * 改名の入口を増やすときも、ここを通す。
 *
 * shortcut: 返らない PATCH の間は同じ文書の改名が待つ。実際に起きたら、サーバーで順序を決める仕組みと合わせて時間切れを足す
 */
export function enqueueRename(
  queryClient: QueryClient,
  fileKey: string,
  job: () => Promise<void>,
): void {
  const tails = queues.get(queryClient) ?? new Map<string, Promise<void>>();
  queues.set(queryClient, tails);
  // 失敗は job の中で知らせる。ここで受けるのは、後の job を続けるため
  const tail = (tails.get(fileKey) ?? Promise.resolve()).then(job).catch(() => {});
  tails.set(fileKey, tail);
  // 最後の job が済んだら、列を残さない
  void tail.then(() => {
    if (tails.get(fileKey) === tail) tails.delete(fileKey);
  });
}
