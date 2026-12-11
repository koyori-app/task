/**
 * 表示が落ち着いた後（ブラウザの idle）に一度だけ走らせる。取り消しの関数を返す。
 * requestIdleCallback の無い環境（一部のブラウザ）は setTimeout で代え、初回の描画と hydration の後に回す。
 * idle が来ないまま待たされ続けないよう、timeout で上限を置く。
 */
export function runWhenIdle(task: () => void, timeoutMs = 2000): () => void {
  if (typeof window === 'undefined') return () => {};
  // 予約した時の組で取り消す（後から差し替わっても対にならない取り消しを呼ばない）
  if (
    typeof window.requestIdleCallback === 'function' &&
    typeof window.cancelIdleCallback === 'function'
  ) {
    const cancel = window.cancelIdleCallback.bind(window);
    const id = window.requestIdleCallback(() => task(), { timeout: timeoutMs });
    return () => cancel(id);
  }
  const id = window.setTimeout(task, 200);
  return () => window.clearTimeout(id);
}
