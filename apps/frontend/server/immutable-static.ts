/**
 * 名前に hash を持つ静的な file に、長い cache を付ける。
 *
 * 本番の静的な配り（srvx の staticMiddleware）は maxAge を渡さなければ Cache-Control を付けず、
 * ETag と Last-Modified だけを返す。それでは、ブラウザも手前の CDN も、毎回 If-None-Match で
 * 問い合わせる。中身が変わると名前も変わる file は、問い合わせずに 1 年持たせてよい。
 *
 * srvx の maxAge / immutable は全ての静的な file に付く。favicon や manifest、添付の PDF の viewer
 * のように、名前が変わらず中身が変わる file にまで 1 年が付いてしまう。そのため、道ごとに決められる
 * この middleware で付ける。
 *
 * 付ける道は、名前に hash を持つ次の二つの形だけ。
 * - `/assets/` の下で、名前の終わりが `.<hash>.<拡張子>` か `-<hash>.<拡張子>` の形（Vite の出力。
 *   hash は 8 字の base64url。entries は `name.hash.js`、chunks は `chunk-hash.js`、static は `name.hash.css`）。
 * - どこにあっても、名前の終わりが `.<hash>.woff2` の形（本文の字。hash は中身の sha256 の先頭 10 字の
 *   base64url）。道の名は書かず、名前の形だけで決める。
 *
 * 付けぬ物: HTML、/sw.js、favicon、manifest、/pdf-viewer/ の中、LICENSE.txt など、名前に hash が無い file。
 */

/** `/assets/` の下の、Vite が名前に hash を入れた file */
const VITE_HASHED = /^\/assets\/(?:[^/]+\/)*[^/]+[.-][A-Za-z0-9_-]{8}\.[A-Za-z0-9]+$/;

/** 中身の hash を名前に入れた字（`<name>.<hash10>.woff2`） */
const HASHED_FONT = /\/[^/]+\.[A-Za-z0-9_-]{10}\.woff2$/;

export const IMMUTABLE_CACHE_CONTROL = 'public, max-age=31536000, immutable';

/** 道の名が、名前に hash を持つ静的な file を指すか */
export function isHashedStaticPath(pathname: string): boolean {
  return VITE_HASHED.test(pathname) || HASHED_FONT.test(pathname);
}

type Next = () => Response | Promise<Response>;

/**
 * 本番の server（srvx）の middleware。+server.ts の `prod.middleware` に置く。
 * dev の応答には付かぬ（`prod` の下だけ）。
 *
 * 付けるのは、GET か HEAD で、応答が 200・206・304 の時だけ。見つからぬ file を SSR が返す 404 に付けると、
 * 後でその名の file が置かれても、古い 404 が残る。応答が HTML の時（無い file に SSR が画面を返した時）にも付けぬ。
 * 応答に Cache-Control が既にあれば、それを残す。
 *
 * 付けるのは Cache-Control だけで、Content-Encoding・Vary・Content-Range・ETag には触れぬ。
 * 圧縮の違い（br・gzip）は Vary: Accept-Encoding のまま、別の応答として持たれる。
 *
 * header は応答に直に書き足し、body は包み直さぬ（包み直すと、本番の server が
 * 「ReadableStream is already closed」の例外を log に残す）。header が書き換えられぬ応答の時だけ包み直す。
 */
export async function immutableStaticHeaders(request: Request, next: Next): Promise<Response> {
  const response = await next();
  if (request.method !== 'GET' && request.method !== 'HEAD') return response;
  if (response.status !== 200 && response.status !== 206 && response.status !== 304)
    return response;
  if (!isHashedStaticPath(new URL(request.url).pathname)) return response;
  if (response.headers.has('Cache-Control')) return response;
  if ((response.headers.get('Content-Type') ?? '').includes('text/html')) return response;
  try {
    response.headers.set('Cache-Control', IMMUTABLE_CACHE_CONTROL);
    return response;
  } catch {
    const headers = new Headers(response.headers);
    headers.set('Cache-Control', IMMUTABLE_CACHE_CONTROL);
    return new Response(response.body, {
      status: response.status,
      statusText: response.statusText,
      headers,
    });
  }
}
