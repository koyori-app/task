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

/** viewer の中の描きの様子（canvas の数とメモリの目安を、外から数える） */
type ViewerPages = {
  found: boolean;
  /** 寸法を持つ（放されておらぬ）canvas の数 */
  canvases?: number;
  /** その canvas の画素の和（RGBA なら × 4 byte がメモリの目安） */
  pixels?: number;
  /** 頁の枠の数 */
  frames?: number;
  /** 頁ごとの「表示できませんでした」の数 */
  pageErrors?: number;
  /** 寸法を持つ canvas がある頁の番号 */
  drawnPages?: number[];
  /** 断りが出ておる頁の番号 */
  errorPages?: number[];
  /** viewer の画面に実際に入っておる頁の番号 */
  onScreenPages?: number[];
};

function viewerFrame(context: Parameters<BrowserCommand<[]>>[0]) {
  if (context.provider.name !== 'playwright') {
    throw new Error(`provider ${context.provider.name} is not supported`);
  }
  const page = (context as unknown as { page: Page }).page;
  return page.frames().find((f) => f.url().endsWith('/pdf-viewer/viewer.html')) ?? null;
}

/** viewer の中の canvas を数える。viewer は origin が null で、試験の頁からは中を読めぬので、playwright の frame で読む */
export const inspectViewer: BrowserCommand<[]> = async (context) => {
  const frame = viewerFrame(context);
  if (!frame) return { found: false } satisfies ViewerPages;
  const inside = await frame.evaluate(() => {
    const canvases = Array.from(document.querySelectorAll('canvas')).filter(
      (canvas) => canvas.width > 0 && canvas.height > 0,
    );
    return {
      canvases: canvases.length,
      pixels: canvases.reduce((sum, canvas) => sum + canvas.width * canvas.height, 0),
      frames: document.querySelectorAll('.page').length,
      pageErrors: document.querySelectorAll('.page-error').length,
      drawnPages: canvases
        .map((canvas) => Number((canvas.closest('.page') as HTMLElement | null)?.dataset.page))
        .filter((n) => n > 0)
        .sort((a, b) => a - b),
      onScreenPages: Array.from(document.querySelectorAll<HTMLElement>('.page'))
        .filter((frame) => {
          const rect = frame.getBoundingClientRect();
          return rect.bottom > 0 && rect.top < window.innerHeight;
        })
        .map((frame) => Number(frame.dataset.page))
        .sort((a, b) => a - b),
      errorPages: Array.from(document.querySelectorAll('.page-error'))
        .map((note) => Number((note.closest('.page') as HTMLElement | null)?.dataset.page))
        .filter((n) => n > 0)
        .sort((a, b) => a - b),
    };
  });
  return { found: true, ...inside } satisfies ViewerPages;
};

/** viewer の中を、文書の高さに対する割合（0 は先頭、1 は末尾）の所まで送る */
export const scrollViewer: BrowserCommand<[fraction: number]> = async (context, fraction) => {
  const frame = viewerFrame(context);
  if (!frame) return false;
  await frame.evaluate((at) => {
    const max = document.documentElement.scrollHeight - window.innerHeight;
    window.scrollTo(0, Math.max(0, Math.round(max * at)));
  }, fraction);
  return true;
};

/** watchViewer が数えた物 */
type ViewerWatch = {
  /** 数えた画面の描き（requestAnimationFrame）の回数 */
  samples: number;
  /** 画面に入ったまま描けておった頁が、描けておらぬ（白い）姿で見えた回数 */
  white: number;
  /** 白く見えた頁の番号 */
  whitePages: number[];
  /** 画面に入ったまま描けておった頁の canvas が、別の canvas に替わった回数 */
  replaced: number;
};

/**
 * viewer の中で、画面の描きごとに頁を見張り始める（'start'）か、止めて数を返す（'stop'）。
 * 頁が描けておるかは、canvas の左上の画素が白く塗られておるかで見る（pdf.js は頁を白で塗ってから描く。
 * 作ったばかりの canvas は、透明か、不透明の context なら黒）。画面を出た頁は数え直す（遅れて描く頁を白と数えぬ）
 */
export const watchViewer: BrowserCommand<[action: 'start' | 'stop']> = async (context, action) => {
  const frame = viewerFrame(context);
  if (!frame) return null;
  return frame.evaluate((what) => {
    type Watch = ViewerWatch & { stop: () => void };
    const holder = window as unknown as { __viewerWatch?: Watch };
    if (what === 'stop') {
      const watch = holder.__viewerWatch;
      if (!watch) return null;
      watch.stop();
      delete holder.__viewerWatch;
      return {
        samples: watch.samples,
        white: watch.white,
        whitePages: watch.whitePages,
        replaced: watch.replaced,
      } satisfies ViewerWatch;
    }
    const drawnCanvas = (page: HTMLElement): HTMLCanvasElement | null => {
      const canvas = Array.from(page.querySelectorAll('canvas'))
        .filter((c) => c.width > 0 && c.height > 0)
        .at(-1);
      if (!canvas) return null;
      const pixel = canvas.getContext('2d')?.getImageData(0, 0, 1, 1).data;
      return pixel && pixel[0] > 200 && pixel[3] > 200 ? canvas : null;
    };
    const seen = new Map<number, HTMLCanvasElement>();
    const whitePages = new Set<number>();
    let running = true;
    const watch: Watch = {
      samples: 0,
      white: 0,
      whitePages: [],
      replaced: 0,
      stop: () => {
        running = false;
      },
    };
    const tick = () => {
      if (!running) return;
      watch.samples += 1;
      let white = false;
      for (const page of Array.from(document.querySelectorAll<HTMLElement>('.page'))) {
        const n = Number(page.dataset.page);
        const rect = page.getBoundingClientRect();
        if (!(rect.bottom > 0 && rect.top < window.innerHeight)) {
          seen.delete(n);
          continue;
        }
        const canvas = drawnCanvas(page);
        const before = seen.get(n);
        if (canvas) {
          if (before && before !== canvas) watch.replaced += 1;
          seen.set(n, canvas);
        } else if (before) {
          white = true;
          whitePages.add(n);
        }
      }
      if (white) watch.white += 1;
      watch.whitePages = [...whitePages].sort((a, b) => a - b);
      requestAnimationFrame(tick);
    };
    holder.__viewerWatch = watch;
    requestAnimationFrame(tick);
    return { samples: 0, white: 0, whitePages: [], replaced: 0 } satisfies ViewerWatch;
  }, action);
};

/** viewer の中を、先頭から末尾まで step px ずつ、画面の描きを二つ待ちながら送る。送った回数を返す */
export const stepViewer: BrowserCommand<[step: number]> = async (context, step) => {
  const frame = viewerFrame(context);
  if (!frame) return 0;
  return frame.evaluate(async (by) => {
    const nextFrame = () => new Promise((resolve) => requestAnimationFrame(resolve));
    window.scrollTo(0, 0);
    let steps = 0;
    while (window.scrollY < document.documentElement.scrollHeight - window.innerHeight - 1) {
      window.scrollBy(0, by);
      steps += 1;
      await nextFrame();
      await nextFrame();
      if (steps > 2000) break;
    }
    return steps;
  }, step);
};
