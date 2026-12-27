/**
 * `X-Next-Cursor` で続く一覧を、最後のページまで取得してまとめる。
 * 元の引数・signal・順序を保ち、反復した cursor や後続の失敗は成功にしない。
 */
export async function collectPages<T>(
  fetchPage: (cursor?: string) => Promise<{ data: T; response: Response }>,
  signal: AbortSignal,
): Promise<T[]> {
  const pages: T[] = [];
  const seen = new Set<string>();
  let cursor: string | undefined;
  for (;;) {
    if (signal.aborted) {
      throw signal.reason ?? new DOMException('Aborted', 'AbortError');
    }
    const { data, response } = await fetchPage(cursor);
    if (signal.aborted) {
      throw signal.reason ?? new DOMException('Aborted', 'AbortError');
    }
    pages.push(data);
    const next = response.headers.get('X-Next-Cursor')?.trim();
    if (!next) break;
    if (next === cursor || seen.has(next)) {
      throw new Error('cursor repeated');
    }
    seen.add(next);
    cursor = next;
  }
  return pages;
}
