import { Elysia } from 'elysia';

import { MANIFEST_CONTENT_TYPE, MANIFEST_PATH, webAppManifest } from '@/lib/pwa/app-manifest';
import { SERVICE_WORKER_PATH } from '@/lib/pwa/register-service-worker';

const manifestBody = JSON.stringify(webAppManifest);

/**
 * /manifest.webmanifest を app-manifest.ts から組んで返す。
 *
 * public/ に置くと、本番の静的な配り（srvx の staticMiddleware）が `.webmanifest` を
 * 知らず application/octet-stream で返す。ここで返せば Content-Type を決められ、
 * 色や icon の置き場も app-manifest.ts の一つで済む。
 */
export const pwaManifestPlugin = new Elysia({ name: 'pwa-manifest' }).get(
  MANIFEST_PATH,
  () =>
    new Response(manifestBody, {
      headers: {
        'Content-Type': MANIFEST_CONTENT_TYPE,
        // 色や icon を差し替えた時にすぐ届くよう、毎回確かめさせる。
        'Cache-Control': 'no-cache',
      },
    }),
);

type Next = () => Response | Promise<Response>;

/**
 * 本番の server（@universal-deploy/node の srvx）の middleware。+server.ts の
 * `prod.middleware` に置く。静的な配りは Elysia より前で走るので、/sw.js の header は
 * Elysia の側では直せない。
 *
 * /sw.js に `Cache-Control: no-cache` を付け、Content-Type を JavaScript に揃える。
 * service worker の更新の確かめが、間の cache（proxy など）で古い版を掴まぬように。
 * 応答が HTML の時（/sw.js が無く SSR が返した時）は触らない。HTML を JavaScript と
 * 偽ると、壊れた service worker を据えることになる。
 *
 * header は応答に直に書き足し、body は包み直さぬ。静的な応答の body を `new Response(body)` で
 * 包み直すと、本番の server（undici）が「ReadableStream is already closed」の例外を log に
 * 残す（取得のたびに出る。応答の中身は無事）。header が書き換えられぬ応答（fetch の返した物など）の
 * 時だけ、包み直す。
 */
export async function pwaStaticHeaders(request: Request, next: Next): Promise<Response> {
  const response = await next();
  if (new URL(request.url).pathname !== SERVICE_WORKER_PATH) return response;
  // 304（ETag が合った時）は Content-Type を持たぬが、Cache-Control は揃えて返す。
  const notModified = response.status === 304;
  const type = response.headers.get('Content-Type') ?? '';
  if (!notModified && !type.includes('javascript')) return response;
  const entries: [string, string][] = [['Cache-Control', 'no-cache']];
  if (!notModified) entries.push(['Content-Type', 'text/javascript; charset=utf-8']);
  try {
    for (const [name, value] of entries) response.headers.set(name, value);
    return response;
  } catch {
    const headers = new Headers(response.headers);
    for (const [name, value] of entries) headers.set(name, value);
    return new Response(response.body, {
      status: response.status,
      statusText: response.statusText,
      headers,
    });
  }
}
