/**
 * Office の文書のプレビュー（ibisOffice）を配る host の振り分けと header。
 *
 * ibisOffice の editor は task とは別の host（`office-viewer.<task の host>`、または
 * `OFFICE_VIEWER_HOST` で指す host）から配る。iframe の中の script が task の cookie・API・
 * 画面に届かぬよう、二つの host を分ける。
 *
 * - office の host: `/office-viewer/` の下の静的な file だけを返す。他の道は 404（SSR も API も通さぬ）。
 * - task の host: `/office-viewer/` の下を 404 にする（editor を task と同じ origin で開かせぬ）。
 *
 * editor の頁（index.html）には CSP を付ける。ibisOffice の文書（docs/web-embedding.md）の推す
 * `script-src 'self' 'wasm-unsafe-eval'` と、親を task の origin に限る `frame-ancestors`。
 * 通信は自分の host の file だけに限り、外にも task の API にも繋がせぬ。
 */

const PREFIX = '/office-viewer/';
const HOST_PREFIX = 'office-viewer.';
/** 版ごとの dir（`/office-viewer/0.8.13/`）。中の file は版が変われば dir ごと替わるので長く cache する */
const VERSIONED = /^\/office-viewer\/\d+\.\d+\.\d+\//;

/** Host の値として安全な形（CSP に混ぜるので、空白・`;`・`,`・引用符などは通さぬ） */
const SAFE_HOST = /^[A-Za-z0-9.-]+(:\d{1,5})?$/;

/** Host の名を小文字に揃え、末尾の `.` を落とす */
function normalizeHost(host: string | null | undefined): string | null {
  if (!host) return null;
  const value = host.trim().toLowerCase().replace(/\.$/, '');
  return SAFE_HOST.test(value) ? value : null;
}

/**
 * この要求の host が office の host か。`configured`（`OFFICE_VIEWER_HOST`）があればそれと比べ、
 * 無ければ名の頭が `office-viewer.` かで判じる。
 */
export function isOfficeViewerHost(
  host: string | null | undefined,
  configured: string | undefined = process.env.OFFICE_VIEWER_HOST,
): boolean {
  const value = normalizeHost(host);
  if (!value) return false;
  const want = normalizeHost(configured);
  if (want) return value === want;
  return value.startsWith(HOST_PREFIX) && value.length > HOST_PREFIX.length;
}

/**
 * office の host に対する task の host（`frame-ancestors` に入れる親）。
 * `OFFICE_VIEWER_PARENT_HOST` があればそれ、無ければ office の host から `office-viewer.` を外した物。
 */
export function parentHostOf(
  officeHost: string,
  configured: string | undefined = process.env.OFFICE_VIEWER_PARENT_HOST,
): string | null {
  const want = normalizeHost(configured);
  if (want) return want;
  const value = normalizeHost(officeHost);
  if (!value || !value.startsWith(HOST_PREFIX)) return null;
  return value.slice(HOST_PREFIX.length) || null;
}

/** editor の頁の CSP。parentHost は task の host（port を含む）。TLS を手前で終える配備のため http と https を並べる */
export function officeViewerCsp(parentHost: string | null): string {
  const ancestors = parentHost ? `http://${parentHost} https://${parentHost}` : "'none'";
  return [
    "default-src 'none'",
    // ibisOffice の wasm を組むのに要る。eval は許さぬ
    "script-src 'self' 'wasm-unsafe-eval'",
    // editor の index.html に inline の style が一つある
    "style-src 'self' 'unsafe-inline'",
    // wasm・言葉の表・字体と効果音の一覧の取得。自分の host だけ
    "connect-src 'self'",
    "img-src 'self' blob: data:",
    "font-src 'self' blob: data:",
    "worker-src 'self' blob:",
    "media-src 'self' blob:",
    "base-uri 'none'",
    "form-action 'none'",
    `frame-ancestors ${ancestors}`,
  ].join('; ');
}

const CONTENT_TYPES: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json',
  '.wasm': 'application/wasm',
  '.tsv': 'text/tab-separated-values; charset=utf-8',
  '.txt': 'text/plain; charset=utf-8',
  '.md': 'text/plain; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.ttf': 'font/ttf',
  '.otf': 'font/otf',
  '.woff2': 'font/woff2',
  '.ogg': 'audio/ogg',
};

export function officeViewerContentType(pathname: string): string | undefined {
  const dot = pathname.lastIndexOf('.');
  return dot < 0 ? undefined : CONTENT_TYPES[pathname.slice(dot).toLowerCase()];
}

export type OfficeViewerDecision =
  | { kind: 'pass' }
  | { kind: 'reject' }
  | { kind: 'serve'; headers: Record<string, string> };

/**
 * 要求の host と道から、通すか（task の普段の頁）・断るか（404）・配るか（header 付き）を決める。
 */
export function officeViewerDecision(host: string | null, pathname: string): OfficeViewerDecision {
  const office = isOfficeViewerHost(host);
  const underPrefix = pathname.startsWith(PREFIX);
  if (!office) return underPrefix ? { kind: 'reject' } : { kind: 'pass' };
  if (!underPrefix || pathname.includes('..')) return { kind: 'reject' };
  const headers: Record<string, string> = {
    'X-Content-Type-Options': 'nosniff',
    'Cross-Origin-Resource-Policy': 'same-site',
    'Referrer-Policy': 'no-referrer',
    'Cache-Control': VERSIONED.test(pathname) ? 'public, max-age=31536000, immutable' : 'no-cache',
  };
  const type = officeViewerContentType(pathname);
  if (type) headers['Content-Type'] = type;
  if (VERSIONED.test(pathname) && pathname.endsWith('/index.html')) {
    headers['Content-Security-Policy'] = officeViewerCsp(parentHostOf(normalizeHost(host) ?? ''));
  }
  return { kind: 'serve', headers };
}

type Next = () => Response | Promise<Response>;

/**
 * 本番の server（srvx）の middleware。+server.ts の `prod.middleware` に置く。
 * office の host では `/office-viewer/` の外を 404 にし、task の host では `/office-viewer/` を 404 にする。
 * 配る file には header を足す（静的な配りは Elysia より前で走るので、ここで付ける）。
 */
export async function officeViewerStaticHeaders(request: Request, next: Next): Promise<Response> {
  const url = new URL(request.url);
  const decision = officeViewerDecision(request.headers.get('host') ?? url.host, url.pathname);
  if (decision.kind === 'pass') return next();
  if (decision.kind === 'reject') {
    return new Response('Not Found', {
      status: 404,
      headers: { 'Content-Type': 'text/plain; charset=utf-8', 'X-Content-Type-Options': 'nosniff' },
    });
  }
  const response = await next();
  if (response.status !== 200 && response.status !== 304) {
    // 無い file に SSR の画面を返させぬ
    return new Response('Not Found', { status: 404 });
  }
  const replied = response.headers.get('Content-Type') ?? '';
  if (replied.includes('text/html') && !url.pathname.endsWith('.html')) {
    return new Response('Not Found', { status: 404 });
  }
  const entries = Object.entries(decision.headers).filter(
    ([name]) => !(name === 'Content-Type' && response.status === 304),
  );
  try {
    for (const [name, value] of entries) response.headers.set(name, value);
    // 静的な配りが付けた cookie は無い見込みだが、office の host からは決して出さぬ
    response.headers.delete('Set-Cookie');
    return response;
  } catch {
    const merged = new Headers(response.headers);
    for (const [name, value] of entries) merged.set(name, value);
    merged.delete('Set-Cookie');
    return new Response(response.body, {
      status: response.status,
      statusText: response.statusText,
      headers: merged,
    });
  }
}
