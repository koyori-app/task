/**
 * 添付の PDF を描く viewer。親（src/components/tasks/PdfPreview.vue）が
 * `sandbox="allow-scripts"`（`allow-same-origin` を付けない）の iframe に置く。
 * そのため、この文書の origin は null で、task の cookie・storage・API・親の DOM には届かない。
 * 配りの header（server/pdf-viewer-headers.ts）の CSP も、script と通信をこの下の file だけに絞る。
 *
 * 親との約束（message の形）:
 *   viewer → 親  { type: 'ready' }                  読み込めた。PDF を送ってよい
 *   親 → viewer  { type: 'open', data: ArrayBuffer, name?: string }
 *   viewer → 親  { type: 'state', state: 'loading' | 'rendering' | 'done' | 'error',
 *                  pages, rendered, truncatedAt, assets }
 *
 * origin が null なので、message の送り手を origin では判じられない。
 * 親から来た message だけを受けるよう、`event.source` が `window.parent` かを比べる。
 */
import * as pdfjs from './pdfjs/pdf.min.mjs';

/** 描く頁数の上限。それより後ろはダウンロードで見てもらう */
const MAX_PAGES = 100;
/** 受け取る PDF の大きさの上限（親の 25 MiB の上限と同じ） */
const MAX_BYTES = 25 * 1024 * 1024;

/** pdf.js の本体・worker・cMap・字体・wasm は、この viewer と同じ server から配る（外へは取りに行かない） */
const BASE = new URL('./pdfjs/', import.meta.url);

/** pdf.js が自前の file を取りに行った数。取り損ねを親が見つけられるように知らせる */
const assets = {
  requested: 0,
  failed: 0,
  cmaps: 0,
  fonts: 0,
  wasm: 0,
  failedUrls: /** @type {string[]} */ ([]),
};

/** 取り損ねを数え、どの file かを少しだけ残す（診断用） @param {string} url @param {string} why */
function noteFailure(url, why) {
  assets.failed += 1;
  if (assets.failedUrls.length < 5)
    assets.failedUrls.push(`${why} ${url.slice(BASE.href.length - 'pdfjs/'.length)}`);
}

const nativeFetch = globalThis.fetch.bind(globalThis);
globalThis.fetch = async (input, init) => {
  const url = String(input instanceof Request ? input.url : input);
  const tracked = url.startsWith(BASE.href);
  if (tracked) {
    assets.requested += 1;
    if (url.includes('/cmaps/')) assets.cmaps += 1;
    else if (url.includes('/standard_fonts/')) assets.fonts += 1;
    else if (url.includes('/wasm/')) assets.wasm += 1;
  }
  try {
    const response = await nativeFetch(input, init);
    if (tracked && !response.ok) noteFailure(url, String(response.status));
    return response;
  } catch (error) {
    if (tracked) noteFailure(url, error instanceof Error ? error.name : 'error');
    throw error;
  }
};

const pages = /** @type {HTMLElement} */ (document.getElementById('pages'));
const message = /** @type {HTMLElement} */ (document.getElementById('message'));
let opened = false;

/**
 * 親へ知らせる。親の origin は指名できない（この文書の origin が null で、親の origin を知る道が無い）ので
 * 宛先は '*'。送るのは頁数などの状態だけで、PDF の中身は送らない。
 * @param {Record<string, unknown>} body
 */
function send(body) {
  window.parent.postMessage(body, '*');
}

/** @param {string} state @param {Record<string, unknown>} [extra] */
function sendState(state, extra = {}) {
  send({ type: 'state', state, assets: { ...assets }, ...extra });
}

window.addEventListener('message', (event) => {
  // origin では送り手を判じられぬので、親の window から来た message だけを受ける
  if (event.source !== window.parent) return;
  const body = event.data;
  if (typeof body !== 'object' || body === null || body.type !== 'open') return;
  if (!(body.data instanceof ArrayBuffer)) return;
  if (body.data.byteLength === 0 || body.data.byteLength > MAX_BYTES) return;
  if (opened) return;
  opened = true;
  void render(body.data, typeof body.name === 'string' ? body.name.slice(0, 200) : 'PDF');
});

/** @param {ArrayBuffer} data @param {string} name */
async function render(data, name) {
  sendState('loading');
  try {
    pdfjs.GlobalWorkerOptions.workerSrc = new URL('pdf.worker.min.mjs', BASE).href;
    const task = pdfjs.getDocument({
      data: new Uint8Array(data),
      cMapUrl: new URL('cmaps/', BASE).href,
      cMapPacked: true,
      standardFontDataUrl: new URL('standard_fonts/', BASE).href,
      wasmUrl: new URL('wasm/', BASE).href,
      iccUrl: new URL('iccs/', BASE).href,
      // XFA の書式（script を含みうる）は描かない
      enableXfa: false,
    });
    const doc = await task.promise;
    const total = Math.min(doc.numPages, MAX_PAGES);
    const truncatedAt = doc.numPages > MAX_PAGES ? MAX_PAGES : null;
    const width = document.documentElement.clientWidth - 16 || 800;
    const ratio = Math.min(globalThis.devicePixelRatio || 1, 2);
    let rendered = 0;
    for (let n = 1; n <= total; n += 1) {
      const page = await doc.getPage(n);
      const base = page.getViewport({ scale: 1 });
      const viewport = page.getViewport({ scale: (width / base.width) * ratio });
      const canvas = document.createElement('canvas');
      canvas.width = Math.floor(viewport.width);
      canvas.height = Math.floor(viewport.height);
      canvas.setAttribute('role', 'img');
      canvas.setAttribute('aria-label', `${name} ${n} / ${doc.numPages} ページ`);
      pages.append(canvas);
      await page.render({ canvas, viewport }).promise;
      rendered = n;
      sendState('rendering', { pages: doc.numPages, rendered, truncatedAt });
    }
    sendState('done', { pages: doc.numPages, rendered, truncatedAt });
  } catch {
    message.textContent = 'PDF を表示できませんでした';
    sendState('error');
  }
}

// 読み込めたことを親へ知らせる。親が先に listener を付けていないと取りこぼすので、
// 開かれるまで少しの間くり返す
send({ type: 'ready' });
let retries = 0;
const timer = setInterval(() => {
  retries += 1;
  if (opened || retries > 20) {
    clearInterval(timer);
    return;
  }
  send({ type: 'ready' });
}, 500);
