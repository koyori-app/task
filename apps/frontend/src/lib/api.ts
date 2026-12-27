import createClient from 'openapi-fetch';
import type { paths } from '@/generated/api';

export const apiClient = createClient<paths>({
  baseUrl: import.meta.env.VITE_API_BASE ?? '/api',
  fetch: (req: Request) => globalThis.fetch(req),
});

/**
 * 公開の読み取り専用クライアント。セッション切れの 401 転送（`sessionExpiredMiddleware`）を
 * 通さず、キャッシュも使わない。公開画面の補足取得だけに使う。
 */
export const publicClient = createClient<paths>({
  baseUrl: import.meta.env.VITE_API_BASE ?? '/api',
  credentials: 'include',
  cache: 'no-store',
  fetch: (req: Request) => globalThis.fetch(req),
});
