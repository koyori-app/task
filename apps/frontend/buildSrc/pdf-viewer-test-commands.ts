// frame.evaluate に渡す関数は browser の中で動くので、DOM の型を使う
/// <reference lib="dom" />
import type { Page } from 'playwright';
import type { BrowserCommand } from 'vitest/node';

/** viewer の iframe の中から、外の何に届くか（届かぬ事を試験で縛る） */
type ViewerProbe = {
  found: boolean;
  /** viewer の文書の origin。sandbox で 'null' になる */
  origin?: string;
  /** 親（この画面）の DOM に触れた時の結果。届かねば 'blocked:SecurityError' */
  parentDom?: string;
  /** 最上位の window の location を読んだ時の結果 */
  topLocation?: string;
  cookie?: string;
  storage?: string;
  /** task の API（CORS の許しを返す）に fetch した結果 */
  apiFetch?: string;
  /** その API に届いた要求の数と、運んだ Cookie の header */
  apiHits?: number;
  apiCookieHeaders?: (string | null)[];
  /** 外の host へ fetch した結果と、その host に届いた数 */
  external?: string;
  externalHits?: number;
  /** viewer の文書に挿した inline の script と、data: の script が走ったか（CSP が止める） */
  inlineScript?: string;
  dataScript?: string;
};

/**
 * viewer の frame（URL が /pdf-viewer/viewer.html で終わる物）の中で、外へ届く道を試す。
 * playwright の provider だけで動く。親の画面で Cookie を立てておく前提で、通信は route で受ける。
 */
export const probeViewer: BrowserCommand<[]> = async (context) => {
  if (context.provider.name !== 'playwright') {
    throw new Error(`provider ${context.provider.name} is not supported`);
  }
  const page = (context as unknown as { page: Page }).page;
  const frame = page.frames().find((f) => f.url().endsWith('/pdf-viewer/viewer.html'));
  if (!frame) return { found: false } satisfies ViewerProbe;

  const apiCookieHeaders: (string | null)[] = [];
  let externalHits = 0;
  await page.route('**/api/probe-cookie', async (route) => {
    const headers = await route.request().allHeaders();
    apiCookieHeaders.push(headers['cookie'] ?? null);
    await route.fulfill({
      status: 200,
      headers: { 'access-control-allow-origin': '*', 'content-type': 'text/plain' },
      body: 'ok',
    });
  });
  await page.route('https://probe.invalid/**', async (route) => {
    externalHits += 1;
    await route.fulfill({
      status: 200,
      headers: { 'access-control-allow-origin': '*', 'content-type': 'text/plain' },
      body: 'ok',
    });
  });
  try {
    const inside = await frame.evaluate(async () => {
      const attempt = (fn: () => unknown): string => {
        try {
          const value = fn();
          return `reached:${String(value).slice(0, 40)}`;
        } catch (error) {
          return `blocked:${(error as Error).name}`;
        }
      };
      const fetched = async (url: string): Promise<string> => {
        try {
          const response = await fetch(url);
          return `resolved:${response.status}`;
        } catch (error) {
          return `rejected:${(error as Error).name}`;
        }
      };
      return {
        origin: self.origin,
        parentDom: attempt(() => window.parent.document.body.tagName),
        topLocation: attempt(() => window.top?.location.href),
        cookie: attempt(() => document.cookie),
        storage: attempt(() => localStorage.length),
        apiFetch: await fetched('/api/probe-cookie'),
        external: await fetched('https://probe.invalid/x'),
        inlineScript: (() => {
          const script = document.createElement('script');
          script.textContent = 'window.__probeInline = 1';
          document.head.append(script);
          return (window as unknown as Record<string, unknown>).__probeInline === 1
            ? 'ran'
            : 'blocked';
        })(),
        dataScript: await new Promise<string>((resolve) => {
          const script = document.createElement('script');
          script.src = 'data:text/javascript,window.__probeData=1';
          script.onload = () => resolve('ran');
          script.onerror = () => resolve('blocked');
          document.head.append(script);
          setTimeout(() => resolve('timeout'), 3000);
        }),
      };
    });
    return {
      found: true,
      ...inside,
      apiHits: apiCookieHeaders.length,
      apiCookieHeaders,
      externalHits,
    } satisfies ViewerProbe;
  } finally {
    await page.unroute('**/api/probe-cookie');
    await page.unroute('https://probe.invalid/**');
  }
};
