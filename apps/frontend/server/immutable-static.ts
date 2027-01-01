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
 * immutable は、誤って付けると、名前が変わらぬ限り直せぬ（手前の CDN の cache は purge に頼る）。
 * そのため、名前の形だけでなく、道も縛る。付ける道は次の二つだけ。
 * - vike（Vite）の build が組む出力の道。dist/client/assets/ の直の下の三つの dir で、名前の形も dir ごとに決まる。
 *   build.assetsDir は既定の `assets` のまま（vite.config.ts で変えておらぬ）。vike の
 *   pluginDistFileNames.js が、次の名を付ける。hash は 8 字の base64url。
 *     /assets/entries/<name>.<hash>.js
 *     /assets/chunks/chunk-<hash>.js
 *     /assets/static/<name>.<hash>.<拡張子>
 * - 同梱の字の道。/fonts/web/ の直の下の `<name>.<hash>.woff2`。hash は中身の sha256 の先頭 10 字の
 *   base64url。下の dir（/fonts/web/licenses/ など）には付けぬ。
 *
 * 道を固定する代わりに build の manifest を読む案もあったが、採らなかった。manifest（dist/assets.json）は
 * vike の内部の形で、起動時に読む処理が増え、読めぬ時の振る舞いも決めねばならぬ。道を固定すれば、
 * vike の出力の道は上の三つだけで、名も vike が決めるので、誤って付く恐れは手で置いた file だけになる。
 * public/ の file は dist/client の同じ相対の道に写されるので、public/assets/ に file を置くと、上の道に
 * 混ざりうる。server/__tests__/immutable-static.test.ts が、public/assets/ が無いことを縛る。
 *
 * 付けぬ物: HTML、/sw.js、favicon、manifest、/pdf-viewer/ の中、LICENSE.txt など、名前に hash が無い file。
 * 上の道の外に置いた file には、名前の形が似ていても付けぬ。
 */

/** vike の出力の道。dist/client/assets/ の直の下の entries・chunks・static だけ */
const VIKE_HASHED = new RegExp(
  '^/assets/(?:' +
    'entries/[^/]+\\.[A-Za-z0-9_-]{8}\\.js' +
    '|chunks/chunk-[A-Za-z0-9_-]{8}\\.js' +
    '|static/[^/]+\\.[A-Za-z0-9_-]{8}\\.[A-Za-z0-9]+' +
    ')$',
);

/** 同梱の字の道。/fonts/web/ の直の下の `<name>.<hash10>.woff2` */
const HASHED_FONT = /^\/fonts\/web\/[^/]+\.[A-Za-z0-9_-]{10}\.woff2$/;

export const IMMUTABLE_CACHE_CONTROL = 'public, max-age=31536000, immutable';

/** 道の名が、名前に hash を持つ静的な file を指すか */
export function isHashedStaticPath(pathname: string): boolean {
  return VIKE_HASHED.test(pathname) || HASHED_FONT.test(pathname);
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
