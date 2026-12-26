import { afterEach, describe, expect, it, vi } from 'vitest';
import { commands, page } from 'vitest/browser';
import { mount, type VueWrapper } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';

import TaskAttachments from '../TaskAttachments.vue';
import {
  asciiPdf,
  brokenMiddlePagePdf,
  fakePdf,
  firstPageBrokenPdf,
  japaneseCMapPdf,
  japaneseEmbeddedPdf,
  jpxPdf,
  manyPagesPdf,
  wideThenPortraitPdf,
  wideThenTallPdf,
  widePagesPdf,
} from './pdf-samples';

/** buildSrc/pdf-viewer-test-commands.ts の probeViewer が返す物（project が別なので型は写す） */
type ViewerProbe = {
  found: boolean;
  origin?: string;
  parentDom?: string;
  topLocation?: string;
  cookie?: string;
  storage?: string;
  apiFetch?: string;
  apiHits?: number;
  apiCookieHeaders?: (string | null)[];
  external?: string;
  externalHits?: number;
  inlineScript?: string;
  dataScript?: string;
};

/** buildSrc/pdf-viewer-test-commands.ts の inspectViewer が返す物 */
type ViewerPages = {
  found: boolean;
  canvases?: number;
  pixels?: number;
  frames?: number;
  pageErrors?: number;
  drawnPages?: number[];
  errorPages?: number[];
  onScreenPages?: number[];
};

declare module 'vitest/browser' {
  interface BrowserCommands {
    probeViewer: () => Promise<ViewerProbe>;
    inspectViewer: () => Promise<ViewerPages>;
    scrollViewer: (fraction: number) => Promise<boolean>;
    watchViewer: (action: 'start' | 'stop') => Promise<ViewerWatch | null>;
    stepViewer: (step: number) => Promise<number>;
  }
}

/** buildSrc/pdf-viewer-test-commands.ts の watchViewer が返す物 */
type ViewerWatch = {
  samples: number;
  white: number;
  whitePages: number[];
  replaced: number;
};

/** viewer が同時に canvas を持つ頁の数の上限（public/pdf-viewer/viewer.js の MAX_LIVE_CANVASES と同じ） */
const MAX_LIVE_CANVASES = 6;

/**
 * 実際のブラウザで、添付の PDF のプレビューを検める（`vp test --project pdf-browser --run`）。
 * 対象のブラウザは環境変数 PDF_PREVIEW_BROWSERS（コンマ区切り。既定は chromium）で選ぶ。
 *
 * - 本物の PDF（標準の字体・埋め込んだ日本語の字体・CMap に頼る日本語・JPEG2000 の画像）が、
 *   sandbox の iframe の中の viewer で描かれる
 * - PDF を名乗る HTML は、文書として開かれず、script が走らぬ
 * - viewer の中から、task の cookie・API・親の DOM・外の host に届かぬ
 */

let wrapper: VueWrapper | null = null;

/** 試験の頁には tailwind が無く、iframe が既定の 300 × 150 のままになる。画面の寸法の試験では、
 * プレビューの枠（ダイアログの幅と iframe の h-[75vh] w-full）を style でまねる */
let layoutStyle: HTMLStyleElement | null = null;
async function layoutLikeApp(width: number, height: number) {
  await page.viewport(width, height);
  layoutStyle = document.createElement('style');
  layoutStyle.textContent =
    'dialog { width: 90vw; max-width: 90vw; padding: 0; } dialog iframe { width: 100%; height: 75vh; }';
  document.head.append(layoutStyle);
}

afterEach(async () => {
  if (layoutStyle) {
    layoutStyle.remove();
    layoutStyle = null;
    await page.viewport(414, 896);
  }
  wrapper?.unmount();
  wrapper = null;
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  delete (window as unknown as Record<string, unknown>).__pdfPreviewScriptRan;
  document.cookie = 'task_session=; path=/; max-age=0';
});

async function openPreview(content: Uint8Array) {
  vi.stubGlobal('fetch', async (request: Request | string) => {
    const url = typeof request === 'string' ? request : request.url;
    if (url.endsWith('/attachments')) {
      return Response.json({
        attachments: [
          {
            id: 'attachment-1',
            drive_file_id: 'file-1',
            name: 'spec.pdf',
            mime_type: 'application/pdf',
            size: content.byteLength,
            url: '/v1/drive/files/file-1/content',
            created_at: '2026-10-01T00:00:00Z',
          },
        ],
      });
    }
    return new Response(content as BodyInit);
  });
  wrapper = mount(TaskAttachments, {
    attachTo: document.body,
    props: { tenantId: 'tenant-1', projectId: 'project-1', taskId: 'TASK-1' },
    global: { plugins: [[VueQueryPlugin, { queryClient: new QueryClient() }]] },
  });
  const view = wrapper;
  // 一覧の取得は実ブラウザの時間で進むので、ボタンが出るまで待つ
  await vi.waitFor(
    () => expect(view.find('button[title="spec.pdf をプレビュー"]').exists()).toBe(true),
    { timeout: 10_000 },
  );
  await view.get('button[title="spec.pdf をプレビュー"]').trigger('click');
  return view;
}

const stateOf = (view: VueWrapper) =>
  view.find('dialog [data-pdf-state]').attributes('data-pdf-state');
const assetsOf = (view: VueWrapper) =>
  JSON.parse(view.get('dialog [data-pdf-state]').attributes('data-pdf-assets') ?? '{}') as {
    requested: number;
    failed: number;
    cmaps: number;
    fonts: number;
    wasm: number;
    failedUrls: string[];
  };

/** viewer の描き終わりを待つ。viewer は origin が null で、中を直には読めぬ。message の状態で見る */
async function waitForDone(view: VueWrapper) {
  await vi.waitFor(() => expect(['done-ready', 'error']).toContain(finished(view)), {
    timeout: 30_000,
  });
}

/**
 * viewer は見えておる頁と前後だけを描く。描きが一巡して止まった（phase が done）と、一頁でも
 * 描けたか描けなかったかが揃えば、描き終わりと見る
 */
function finished(view: VueWrapper): string {
  const root = view.find('dialog [data-pdf-state]');
  if (!root.exists()) return 'none';
  if (root.attributes('data-pdf-state') === 'error') return 'error';
  const pages = Number(root.attributes('data-pdf-pages'));
  const rendered = Number(root.attributes('data-pdf-rendered'));
  const failed = Number(root.attributes('data-pdf-failed'));
  return root.attributes('data-pdf-phase') === 'done' && pages > 0 && rendered + failed > 0
    ? 'done-ready'
    : 'pending';
}

const numberOf = (view: VueWrapper, name: string) =>
  Number(view.get('dialog [data-pdf-state]').attributes(name));

/** iframe の範囲の画面に、背景（明るい色）でない画素がどれだけあるか。viewer の canvas の中身は、画面で見る */
async function inkInViewer(view: VueWrapper): Promise<number> {
  const iframe = view.get('dialog iframe').element as HTMLIFrameElement;
  // 描いた後の再描画を待つ
  await new Promise((resolve) => setTimeout(resolve, 300));
  const rect = iframe.getBoundingClientRect();
  const shot: unknown = await page.screenshot({ base64: true, save: false });
  const base64 = typeof shot === 'string' ? shot : (shot as { base64: string }).base64;
  const image = new Image();
  image.src = `data:image/png;base64,${base64}`;
  await image.decode();
  const canvas = document.createElement('canvas');
  canvas.width = image.width;
  canvas.height = image.height;
  const context = canvas.getContext('2d')!;
  context.drawImage(image, 0, 0);
  const ratio = image.width / window.innerWidth;
  const left = Math.max(0, Math.floor(rect.left * ratio));
  const top = Math.max(0, Math.floor(rect.top * ratio));
  const width = Math.min(image.width - left, Math.floor(rect.width * ratio));
  const height = Math.min(image.height - top, Math.floor(rect.height * ratio));
  const { data } = context.getImageData(left, top, width, height);
  let ink = 0;
  for (let i = 0; i < data.length; i += 4) {
    if (data[i]! < 200 && data[i + 1]! < 200 && data[i + 2]! < 200) ink += 1;
  }
  return ink;
}

describe('添付の PDF のプレビュー（実ブラウザ）', () => {
  it('標準の字体の PDF を、sandbox の iframe の中で描く', async () => {
    const view = await openPreview(asciiPdf());
    await waitForDone(view);
    expect(stateOf(view)).toBe('ready');
    expect(assetsOf(view).failed, JSON.stringify(assetsOf(view))).toBe(0);
    expect(view.get('dialog iframe').attributes('sandbox')).toBe('allow-scripts');
    expect(await inkInViewer(view)).toBeGreaterThan(300);
    // 「ダウンロード」の口が preview の傍にある
    expect(view.get('dialog a').attributes('href')).toBe('/api/v1/drive/files/file-1/content');
  });

  it('字体を埋め込んだ日本語の PDF を描く（システムの字体に頼らぬ）', async () => {
    const view = await openPreview(japaneseEmbeddedPdf());
    await waitForDone(view);
    expect(stateOf(view)).toBe('ready');
    expect(assetsOf(view).failed, JSON.stringify(assetsOf(view))).toBe(0);
    expect(await inkInViewer(view)).toBeGreaterThan(1500);
  });

  it('字体を埋め込まぬ日本語の PDF を、自前で配る CMap で読む', async () => {
    const view = await openPreview(japaneseCMapPdf());
    await waitForDone(view);
    expect(stateOf(view)).toBe('ready');
    const assets = assetsOf(view);
    expect(assets.failed, JSON.stringify(assets)).toBe(0);
    // CMap（90ms-RKSJ-H）を、この server の file から取った
    expect(assets.cmaps).toBeGreaterThan(0);
  });

  it('JPEG2000 の画像を含む PDF を描く（自前で配る wasm で復号する）', async () => {
    const view = await openPreview(jpxPdf());
    await waitForDone(view);
    expect(stateOf(view)).toBe('ready');
    const assets = assetsOf(view);
    expect(assets.failed, JSON.stringify(assets)).toBe(0);
    expect(assets.wasm).toBeGreaterThan(0);
    expect(await inkInViewer(view)).toBeGreaterThan(5000);
  });

  it('頁の多い PDF（100 頁）でも、同時に持つ canvas は上限の内に収まる', async () => {
    const view = await openPreview(manyPagesPdf(100));
    await waitForDone(view);
    expect(stateOf(view)).toBe('ready');
    expect(numberOf(view, 'data-pdf-pages')).toBe(100);
    const first = await commands.inspectViewer();
    expect(first.found).toBe(true);
    // canvas は見えておる頁と前後の分だけ（頁の枠は 100 頁ぶん並ぶ）
    expect(first.canvases).toBeGreaterThan(0);
    expect(first.canvases).toBeLessThanOrEqual(MAX_LIVE_CANVASES);
    expect(first.frames).toBe(100);
    expect(await inkInViewer(view)).toBeGreaterThan(300);
    const renderedAtTop = numberOf(view, 'data-pdf-rendered');

    // 中ほどと末尾へ送っても、canvas は上限の内のまま。送った先の頁が描かれる
    for (const fraction of [0.5, 1]) {
      expect(await commands.scrollViewer(fraction)).toBe(true);
      await vi.waitFor(
        async () => {
          const now = await commands.inspectViewer();
          expect(now.canvases).toBeGreaterThan(0);
          expect(finished(view)).toBe('done-ready');
        },
        { timeout: 30_000 },
      );
      const moved = await commands.inspectViewer();
      expect(moved.canvases).toBeLessThanOrEqual(MAX_LIVE_CANVASES);
    }
    expect(numberOf(view, 'data-pdf-rendered')).toBeGreaterThan(renderedAtTop);
    expect(numberOf(view, 'data-pdf-max-live')).toBeLessThanOrEqual(MAX_LIVE_CANVASES);
    expect(numberOf(view, 'data-pdf-failed')).toBe(0);
  });

  it('途中の頁が描けなくても、他の頁は残り、その頁だけに断りが出る', async () => {
    const view = await openPreview(brokenMiddlePagePdf());
    await waitForDone(view);
    // 見えておる頁から描くので、末尾まで送って 2 頁目と 3 頁目にも手を付けさせる
    expect(await commands.scrollViewer(1)).toBe(true);
    await vi.waitFor(
      () => {
        expect(numberOf(view, 'data-pdf-failed')).toBeGreaterThanOrEqual(1);
        expect(numberOf(view, 'data-pdf-rendered')).toBeGreaterThanOrEqual(2);
      },
      { timeout: 30_000 },
    );
    // 文書ごとの失敗にはせぬ（iframe を隠さぬ）
    expect(stateOf(view)).toBe('ready');
    // 描けなかった頁の枠に断りが出て、見えておる頁（末尾の 3 頁目）は描かれておる。
    // 離れた 1 頁目は放されうるので、canvas は一枚以上とだけ見る（描けた頁の数は上の rendered で見た）
    const inside = await commands.inspectViewer();
    expect(inside.pageErrors).toBeGreaterThanOrEqual(1);
    expect(inside.canvases).toBeGreaterThanOrEqual(1);
    expect(await inkInViewer(view)).toBeGreaterThan(300);
    expect(view.get('dialog').text()).toContain('表示できなかったページがあります');
  });

  it('頁の背が低い PDF をスマホの縦で開いても、先頭で 1 頁目、末尾で最後の頁が描かれる', async () => {
    await layoutLikeApp(412, 915);
    const view = await openPreview(widePagesPdf(30));
    await waitForDone(view);
    expect(stateOf(view)).toBe('ready');
    const top = await commands.inspectViewer();
    // 画面に入っておる頁は必ず描く（先読みの範囲の中ほどに寄せて、端の頁を落とさぬ）
    expect(top.drawnPages).toContain(1);
    expect(top.canvases).toBeLessThanOrEqual(MAX_LIVE_CANVASES);

    expect(await commands.scrollViewer(1)).toBe(true);
    await vi.waitFor(
      async () => {
        const end = await commands.inspectViewer();
        expect(end.drawnPages).toContain(30);
        expect(finished(view)).toBe('done-ready');
      },
      { timeout: 10_000 },
    );
    const end = await commands.inspectViewer();
    expect(end.canvases).toBeLessThanOrEqual(MAX_LIVE_CANVASES);
    expect(numberOf(view, 'data-pdf-failed')).toBe(0);
  });

  it('1 頁目だけ描けない PDF を、初めの範囲に 1 頁目しか入らぬ画面で開いても、他の頁が見られる', async () => {
    await layoutLikeApp(1280, 800);
    const view = await openPreview(firstPageBrokenPdf());
    await waitForDone(view);
    // 範囲の外の頁も試すので、文書ごとの失敗にはならぬ
    expect(stateOf(view)).toBe('ready');
    expect(numberOf(view, 'data-pdf-failed')).toBeGreaterThanOrEqual(1);
    expect(numberOf(view, 'data-pdf-rendered')).toBeGreaterThanOrEqual(1);
    const top = await commands.inspectViewer();
    expect(top.errorPages).toContain(1);

    // 送れば 2 頁目から後が描かれる
    expect(await commands.scrollViewer(1)).toBe(true);
    await vi.waitFor(
      async () => {
        const end = await commands.inspectViewer();
        expect((end.drawnPages ?? []).some((n) => n >= 2)).toBe(true);
      },
      { timeout: 10_000 },
    );
    expect(view.get('dialog').text()).toContain('表示できなかったページがあります');
  });

  it('窓の幅を縮めて画面に入る頁が増えても、canvas の画素の和は上限の内で、画面の頁は描かれる', async () => {
    await layoutLikeApp(1280, 1400);
    const view = await openPreview(widePagesPdf(30));
    await waitForDone(view);
    // 上限は、viewer の報せに頼らず、開いた時の描きの幅から求める（viewer の MAX_LIVE_CANVASES 枚分。
    // 16:9 の頁、一枚の canvas は 4096 × 4096 まで）
    const iframe = view.get('dialog iframe').element as HTMLIFrameElement;
    const drawWidth = (iframe.clientWidth - 16) * Math.min(window.devicePixelRatio || 1, 2);
    const budget = MAX_LIVE_CANVASES * Math.min(4096 * 4096, drawWidth * drawWidth * (540 / 960));
    expect((await commands.inspectViewer()).pixels).toBeLessThanOrEqual(budget * 1.01);

    // 幅を縮めて画面に入る頁を増やし、また広げ直す
    for (const [width, height] of [
      [300, 1400],
      [1280, 1400],
    ] as const) {
      await page.viewport(width, height);
      await vi.waitFor(
        async () => {
          const now = await commands.inspectViewer();
          const shown = now.onScreenPages ?? [];
          expect(shown.length).toBeGreaterThan(0);
          // 画面に入っておる頁は、全て描かれておる
          for (const n of shown) expect(now.drawnPages).toContain(n);
          expect(finished(view)).toBe('done-ready');
        },
        { timeout: 15_000 },
      );
      const now = await commands.inspectViewer();
      if (width === 300) expect(now.onScreenPages!.length).toBeGreaterThanOrEqual(7);
      // 持つ canvas の画素の和は、上限の内
      expect(now.pixels).toBeLessThanOrEqual(budget * 1.01);
    }
  }, 60_000);

  describe('1 頁目が横長で後ろが縦長の PDF を送っても、描けた画面の頁は白くならぬ', () => {
    /** 画面に入っておる頁が全て描け、描きが落ち着くのを待つ */
    async function settled(view: VueWrapper) {
      await vi.waitFor(
        async () => {
          const now = await commands.inspectViewer();
          const shown = now.onScreenPages ?? [];
          expect(shown.length).toBeGreaterThan(0);
          for (const n of shown) expect(now.drawnPages).toContain(n);
          expect(finished(view)).toBe('done-ready');
        },
        { timeout: 15_000 },
      );
    }

    for (const [label, open, then] of [
      ['スマホの縦で開いたまま', [390, 844], null],
      ['スマホの縦で開いて横に回す', [390, 844], [844, 390]],
      ['狭い窓で開いて広げる', [700, 800], [1280, 800]],
    ] as const) {
      it(
        label,
        async () => {
          await layoutLikeApp(open[0], open[1]);
          const view = await openPreview(wideThenPortraitPdf());
          await waitForDone(view);
          await settled(view);
          await commands.watchViewer('start');
          if (then) {
            await page.viewport(then[0], then[1]);
            await settled(view);
          }
          const steps = await commands.stepViewer(40);
          const watch = await commands.watchViewer('stop');
          expect(steps).toBeGreaterThan(10);
          expect(watch?.samples).toBeGreaterThan(steps);
          // 描けておった画面の頁が、描き直しの間に白い枠で見えた事は一度も無い
          expect(watch?.whitePages).toEqual([]);
          expect(watch?.white).toBe(0);
          await settled(view);
        },
        90_000,
      );
    }
  });

  it('極端に縦長の頁だけが見える時も、canvas の画素の和は上限の内', async () => {
    await layoutLikeApp(2000, 900);
    const view = await openPreview(wideThenTallPdf());
    await waitForDone(view);
    // 上限は、viewer の報せに頼らず、開いた時の描きの幅から求める（1 頁目は横 4 : 縦 1 の
    // MAX_LIVE_CANVASES 枚分。一枚の canvas は 4096 × 4096 まで）
    const iframe = view.get('dialog iframe').element as HTMLIFrameElement;
    const drawWidth = (iframe.clientWidth - 16) * Math.min(window.devicePixelRatio || 1, 2);
    const budget = MAX_LIVE_CANVASES * Math.min(4096 * 4096, drawWidth * drawWidth * (200 / 800));
    // 2 頁目の中ほどへ送り、2 頁目だけを画面に入れる
    expect(await commands.scrollViewer(0.5)).toBe(true);
    await vi.waitFor(
      async () => {
        const now = await commands.inspectViewer();
        expect(now.onScreenPages).toEqual([2]);
        expect(now.drawnPages).toContain(2);
        expect(finished(view)).toBe('done-ready');
      },
      { timeout: 15_000 },
    );
    expect((await commands.inspectViewer()).pixels).toBeLessThanOrEqual(budget);
  }, 60_000);

  it('PDF を名乗る HTML は、文書として開かれず script も走らぬ', async () => {
    const createObjectURL = vi.spyOn(URL, 'createObjectURL');
    const view = await openPreview(fakePdf());
    await vi.waitFor(() => expect(stateOf(view)).toBe('error'), { timeout: 30_000 });
    expect(view.get('dialog [role="alert"]').text()).toContain('PDF を表示できませんでした');
    for (const tag of ['object', 'embed', 'script']) {
      expect(view.find(`dialog ${tag}`).exists()).toBe(false);
    }
    expect(createObjectURL).not.toHaveBeenCalled();
    await new Promise((resolve) => setTimeout(resolve, 500));
    expect((window as unknown as Record<string, unknown>).__pdfPreviewScriptRan).toBeUndefined();
  });

  it('viewer は、親でない window から来た open を受けぬ', async () => {
    const states: unknown[] = [];
    const listener = (event: MessageEvent) => {
      if (event.data?.type === 'state') states.push(event.data);
    };
    window.addEventListener('message', listener);
    const viewer = document.createElement('iframe');
    viewer.setAttribute('sandbox', 'allow-scripts');
    viewer.src = '/pdf-viewer/viewer.html';
    document.body.append(viewer);
    // viewer が読み込めるまで待つ（ready が届く）
    await new Promise<void>((resolve) => {
      const ready = (event: MessageEvent) => {
        if (event.source === viewer.contentWindow && event.data?.type === 'ready') {
          window.removeEventListener('message', ready);
          resolve();
        }
      };
      window.addEventListener('message', ready);
    });
    // 兄弟の iframe（親ではない window）から、viewer へ有効な PDF を送らせる
    const index = Array.from({ length: window.length }, (_, i) => window[i]).indexOf(
      viewer.contentWindow as Window,
    );
    const bytes = asciiPdf();
    const attacker = document.createElement('iframe');
    attacker.setAttribute('sandbox', 'allow-scripts');
    attacker.srcdoc = `<script>
      const data = new Uint8Array([${Array.from(bytes).join(',')}]).buffer;
      window.parent.frames[${index}].postMessage({ type: 'open', data }, '*', [data]);
    </script>`;
    document.body.append(attacker);
    await new Promise((resolve) => setTimeout(resolve, 1500));
    // 親でない window の open では、描き始めぬ（state が一つも来ぬ）
    expect(index).toBeGreaterThanOrEqual(0);
    expect(states).toEqual([]);
    // 親からの open は受ける
    const copy = asciiPdf().buffer.slice(0) as ArrayBuffer;
    viewer.contentWindow!.postMessage({ type: 'open', data: copy }, '*', [copy]);
    await vi.waitFor(() => expect(states.length).toBeGreaterThan(0), { timeout: 20_000 });
    window.removeEventListener('message', listener);
    viewer.remove();
    attacker.remove();
  });

  it('viewer の中から、親の DOM・cookie・task の API・外の host に届かぬ', async () => {
    document.cookie = 'task_session=secret; path=/';
    const view = await openPreview(asciiPdf());
    await waitForDone(view);
    const probe = await commands.probeViewer();
    expect(probe.found).toBe(true);
    // origin が null（sandbox に allow-same-origin が無い）
    expect(probe.origin).toBe('null');
    // 親の DOM と、最上位の window の location に触れぬ
    expect(probe.parentDom).toMatch(/^blocked:/);
    expect(probe.topLocation).toMatch(/^blocked:/);
    // 自分の cookie と storage にも触れぬ
    expect(probe.cookie).toMatch(/^blocked:/);
    expect(probe.storage).toMatch(/^blocked:/);
    // task の API へは、接続させぬ（CSP の connect-src が pdfjs の置き場だけ）。要求自体が出ず、cookie も運ばれぬ
    expect(probe.apiFetch).toMatch(/^rejected:/);
    expect(probe.apiHits).toBe(0);
    // 外の host へは CSP で出られぬ（取りに行く先が無い）
    expect(probe.external).toMatch(/^rejected:/);
    expect(probe.externalHits).toBe(0);
    // viewer の文書に script を挿しても、CSP が止める（inline も data: も）
    expect(probe.inlineScript).toBe('blocked');
    expect(probe.dataScript).toBe('blocked');
  });
});
