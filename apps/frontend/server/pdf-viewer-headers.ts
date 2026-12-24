/**
 * 添付の PDF の viewer（public/pdf-viewer/）の配りの header。
 *
 * viewer は `sandbox="allow-scripts"` の iframe の中で動き、origin が null になる。
 * null の origin から module の script・worker・cMap・字体・wasm を読むには、CORS の許し
 * （Access-Control-Allow-Origin）が要る。配るのは公開の静的な file だけで、cookie などの資格は
 * 要らず、`*` で足りる。
 *
 * viewer の頁には CSP も付ける。iframe の sandbox 属性が外れて開かれても、CSP の sandbox
 * 指示が origin を null に保つ。script と通信は、この server の file だけに絞る。
 */

const PDF_VIEWER_PREFIX = '/pdf-viewer/';
export const PDF_VIEWER_PAGE = '/pdf-viewer/viewer.html';

/** viewer が読む file の置き場（path の接頭辞）。connect-src をここに限る */
const ASSET_PATH = `${PDF_VIEWER_PREFIX}pdfjs/`;

/** Host の値として安全な形（CSP に混ぜるので、空白・`;`・`,`・引用符などは通さぬ） */
const SAFE_HOST = /^[A-Za-z0-9.-]+(:\d{1,5})?$|^\[[0-9A-Fa-f:.]+\](:\d{1,5})?$/;

/**
 * viewer の頁の CSP。host はこの応答を返す server の Host（port を含む）。
 *
 * connect-src は、この server の pdfjs の置き場だけに限る。`'self'` は使わない:
 * WebKit は origin が null の文書（sandbox の iframe）で `'self'` を自分の server に合致させず、
 * cMap や wasm の取得を止める。scheme を付けぬ host の指名も、WebKit は合致させぬ（実機で確かめた）。
 * scheme と host と path を明示すれば、Chromium・Firefox・WebKit のどれでも合致する。
 * TLS を手前で終える配備では、この server が見る scheme が実際の scheme と違うことがあるので、
 * http と https の両方を並べる。host が安全な形でなければ `'self'` に戻す。
 */
export function pdfViewerCsp(host: string | null): string {
  const connect =
    host && SAFE_HOST.test(host)
      ? `http://${host}${ASSET_PATH} https://${host}${ASSET_PATH}`
      : "'self'";
  return [
    "default-src 'none'",
    // pdf.js の wasm（JPEG2000 などの復号）を組むのに要る
    "script-src 'self' 'wasm-unsafe-eval'",
    "worker-src 'self' blob:",
    // cMap・字体・wasm の取得だけ。task の API を含め、外へは接続させぬ
    `connect-src ${connect}`,
    'img-src blob: data:',
    "style-src 'self'",
    'font-src blob: data:',
    "base-uri 'none'",
    "form-action 'none'",
    "frame-ancestors 'self'",
    // 直に開かれても origin を null に保つ。allow-same-origin は付けない
    'sandbox allow-scripts',
  ].join('; ');
}

const CONTENT_TYPES: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  // streaming の組みに要る
  '.wasm': 'application/wasm',
  '.bcmap': 'application/octet-stream',
  '.pfb': 'application/octet-stream',
  '.ttf': 'font/ttf',
  '.icc': 'application/octet-stream',
};

function contentTypeOf(pathname: string): string | undefined {
  const dot = pathname.lastIndexOf('.');
  return dot < 0 ? undefined : CONTENT_TYPES[pathname.slice(dot)];
}

/** viewer の下の file に付ける header。viewer の外の道には null。host は応答を返す server の Host */
export function pdfViewerHeaders(
  pathname: string,
  host: string | null = null,
): Record<string, string> | null {
  if (!pathname.startsWith(PDF_VIEWER_PREFIX)) return null;
  const headers: Record<string, string> = {
    'Access-Control-Allow-Origin': '*',
    'Cross-Origin-Resource-Policy': 'cross-origin',
    'X-Content-Type-Options': 'nosniff',
  };
  const type = contentTypeOf(pathname);
  if (type) headers['Content-Type'] = type;
  if (pathname === PDF_VIEWER_PAGE) headers['Content-Security-Policy'] = pdfViewerCsp(host);
  return headers;
}

type Next = () => Response | Promise<Response>;

/**
 * 本番の server（srvx）の middleware。+server.ts の `prod.middleware` に置く。
 * 静的な配りは Elysia より前で走るので、header はここで付ける。
 *
 * 応答が見つかった時（200 と 304）だけ触る。無い file に SSR が返した画面の HTML に、
 * JavaScript や wasm の Content-Type を付けぬように。
 */
export async function pdfViewerStaticHeaders(request: Request, next: Next): Promise<Response> {
  const response = await next();
  const pathname = new URL(request.url).pathname;
  const headers = pdfViewerHeaders(
    pathname,
    request.headers.get('host') ?? new URL(request.url).host,
  );
  if (!headers) return response;
  if (response.status !== 200 && response.status !== 304) return response;
  const replied = response.headers.get('Content-Type') ?? '';
  if (replied.includes('text/html') && !pathname.endsWith('.html')) return response;
  const entries = Object.entries(headers).filter(
    // 304 は Content-Type を持たぬ
    ([name]) => !(name === 'Content-Type' && response.status === 304),
  );
  // 応答の header を直に書き足す。body は包み直さぬ: 静的な応答の body を `new Response(body)` で
  // 包み直すと、本番の server（undici）が「ReadableStream is already closed」の例外を log に残す。
  // header が書き換えられぬ応答（fetch の返した物など）の時だけ、包み直す。
  try {
    for (const [name, value] of entries) response.headers.set(name, value);
    return response;
  } catch {
    const merged = new Headers(response.headers);
    for (const [name, value] of entries) merged.set(name, value);
    return new Response(response.body, {
      status: response.status,
      statusText: response.statusText,
      headers: merged,
    });
  }
}
