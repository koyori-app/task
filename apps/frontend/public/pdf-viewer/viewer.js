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
 *                  pages, rendered, failed, live, maxLive, truncatedAt, assets }
 *     rendered: 一度でも描けた頁の数。failed: 描けなかった頁の数。
 *     live: いま canvas を持っておる頁の数。maxLive: その山。
 *     'done' は、見えておる頁の描きが一巡して止まった時（頁を送れば、また 'rendering' から始まる）。
 *     'error' は、文書を開けぬ時と、全ての頁を試して一頁も描けなかった時だけ。
 *
 * 描き方: 頁ごとに寸法だけの枠を先に並べ、画面に入っておる頁（必ず）と前後の先読みの頁に canvas を作って描く。
 * 離れた頁の canvas は放す（寸法を 0 にして外し、pdf.js の頁の資源も cleanup する）。
 * 同時に持つ canvas の数と、一枚の canvas の画素の数に上限を置く。
 *
 * origin が null なので、message の送り手を origin では判じられない。
 * 親から来た message だけを受けるよう、`event.source` が `window.parent` かを比べる。
 */
import * as pdfjs from './pdfjs/pdf.min.mjs';

/** 描く頁数の上限。それより後ろはダウンロードで見てもらう */
const MAX_PAGES = 100;
/** 受け取る PDF の大きさの上限（親の 25 MiB の上限と同じ） */
const MAX_BYTES = 25 * 1024 * 1024;
/**
 * 同時に canvas を持つ頁の数の上限。画面に入っておる頁は必ず描き、残りを前後の先読みの頁で埋める。
 * 画面に入る頁がこれより多い時は、画面の頁の数まで広げる（choose の注釈）
 */
export const MAX_LIVE_CANVASES = 6;
/** 一枚の canvas の画素の数の上限（4096 × 4096）。超える頁は倍率を下げて描く */
const MAX_CANVAS_PIXELS = 4096 * 4096;
/** 見えておる範囲の上下に、先に描いておく幅（iframe の高さに対する割合） */
const PRELOAD_MARGIN = '100% 0px';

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

/**
 * 頁の枠（寸法だけの要素）。見えてきたら canvas を作って描き、離れたら放す。
 * @typedef {{
 *   n: number,
 *   frame: HTMLElement,
 *   canvas: HTMLCanvasElement | null,
 *   task: { cancel: () => void, promise: Promise<void> } | null,
 *   page: { cleanup: () => void } | null,
 *   state: 'idle' | 'drawing' | 'drawn' | 'failed',
 * }} PageSlot
 */

/** @param {ArrayBuffer} data @param {string} name */
async function render(data, name) {
  sendState('loading');
  /** @type {any} */
  let doc;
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
    doc = await task.promise;
  } catch {
    message.textContent = 'PDF を表示できませんでした';
    sendState('error');
    return;
  }

  const total = Math.min(doc.numPages, MAX_PAGES);
  const truncatedAt = doc.numPages > MAX_PAGES ? MAX_PAGES : null;
  const width = document.documentElement.clientWidth - 16 || 800;
  const ratio = Math.min(globalThis.devicePixelRatio || 1, 2);
  /** 一度でも描けた頁と、描けなかった頁 */
  const drawnOnce = new Set();
  const failed = new Set();
  let maxLive = 0;

  // 枠の高さの目安は、1 頁目の縦横の比（頁を描く時に、その頁の比に直す）
  let aspect = 1.414;
  try {
    const first = await doc.getPage(1);
    const base = first.getViewport({ scale: 1 });
    aspect = base.height / base.width;
  } catch {
    // 1 頁目が読めぬ時も、枠は目安の比で並べ、頁ごとの描きで断る
  }

  /** @type {PageSlot[]} */
  const slots = [];
  for (let n = 1; n <= total; n += 1) {
    const frame = document.createElement('div');
    frame.className = 'page';
    frame.dataset.page = String(n);
    frame.style.aspectRatio = `1 / ${aspect}`;
    frame.setAttribute('role', 'img');
    frame.setAttribute('aria-label', `${name} ${n} / ${doc.numPages} ページ`);
    pages.append(frame);
    slots.push({ n, frame, canvas: null, task: null, page: null, state: 'idle' });
  }

  const liveCount = () => slots.filter((slot) => slot.canvas !== null).length;
  const report = (state) =>
    sendState(state, {
      pages: doc.numPages,
      rendered: drawnOnce.size,
      failed: failed.size,
      live: liveCount(),
      maxLive,
      truncatedAt,
    });

  /** 頁の canvas を放す（描きかけなら止める） @param {PageSlot} slot */
  function release(slot) {
    slot.task?.cancel();
    slot.task = null;
    if (slot.canvas) {
      slot.canvas.width = 0;
      slot.canvas.height = 0;
      slot.canvas.remove();
      slot.canvas = null;
    }
    slot.page?.cleanup();
    slot.page = null;
    if (slot.state === 'drawing' || slot.state === 'drawn') slot.state = 'idle';
  }

  /** 一頁を描く。失敗はその頁だけに出す @param {PageSlot} slot */
  async function draw(slot) {
    slot.state = 'drawing';
    try {
      const page = await doc.getPage(slot.n);
      if (slot.state !== 'drawing') return;
      slot.page = page;
      const base = page.getViewport({ scale: 1 });
      slot.frame.style.aspectRatio = `${base.width} / ${base.height}`;
      let scale = (width / base.width) * ratio;
      // 一枚の canvas の画素を上限の内に収める（縦に長い頁・大きな頁）
      const pixels = base.width * base.height * scale * scale;
      if (pixels > MAX_CANVAS_PIXELS) scale *= Math.sqrt(MAX_CANVAS_PIXELS / pixels);
      const viewport = page.getViewport({ scale });
      const canvas = document.createElement('canvas');
      canvas.width = Math.floor(viewport.width);
      canvas.height = Math.floor(viewport.height);
      slot.canvas = canvas;
      slot.frame.append(canvas);
      maxLive = Math.max(maxLive, liveCount());
      const task = page.render({ canvas, viewport });
      slot.task = task;
      await task.promise;
      slot.task = null;
      if (slot.state !== 'drawing') return;
      slot.state = 'drawn';
      drawnOnce.add(slot.n);
    } catch (error) {
      // 離れて止めた描きは、失敗ではない
      if (error && /** @type {{ name?: string }} */ (error).name === 'RenderingCancelledException')
        return;
      if (slot.state !== 'drawing') return;
      release(slot);
      slot.state = 'failed';
      failed.add(slot.n);
      const note = document.createElement('p');
      note.className = 'page-error';
      note.textContent = `${slot.n} ページ目を表示できませんでした`;
      slot.frame.append(note);
    }
  }

  /** 実際に画面に入っておる頁（先読みの幅を含まぬ） */
  const onScreen = new Set();
  /** 先読みの幅（PRELOAD_MARGIN）を含めて近い頁 */
  const nearby = new Set();
  let running = false;
  let again = false;

  /**
   * 描く頁を選ぶ。画面に入っておる頁は必ず描き、残りの枠を、画面の中ほどに近い先読みの頁で埋める。
   * 枠の数は MAX_LIVE_CANVASES だが、画面に入る頁がそれより多い時は、画面の頁の数まで広げる
   * （その時は先読みをせぬ）。画面に入る頁の canvas の画素の和は、画面の面積でおおよそ抑えられる
   * （頁が小さいほど一枚の canvas も小さい）ので、広げてもメモリの上限の意味は損なわぬ。
   */
  function choose() {
    const shown = slots.filter((slot) => onScreen.has(slot.n) && slot.state !== 'failed');
    const anchor = [...(onScreen.size ? onScreen : nearby)].sort((a, b) => a - b);
    const center = anchor.length ? anchor[Math.floor(anchor.length / 2)] : 1;
    const byDistance = (a, b) => Math.abs(a.n - center) - Math.abs(b.n - center);
    const limit = Math.max(MAX_LIVE_CANVASES, shown.length);
    const ahead = slots
      .filter((slot) => nearby.has(slot.n) && !onScreen.has(slot.n) && slot.state !== 'failed')
      .sort(byDistance);
    return [...shown.sort(byDistance), ...ahead].slice(0, limit);
  }

  /**
   * まだ一頁も描けておらぬ時に、範囲の外の頁を頭から順に一頁ずつ試す（描けた頁は次の選びで放す）。
   * 画面の寸法で、同じ PDF の結果（error か否か）が変わらぬように
   * @returns {Promise<boolean>} 試した頁があれば true
   */
  async function probeUntried() {
    if (drawnOnce.size > 0) return false;
    const next = slots.find((slot) => slot.state === 'idle');
    if (!next) return false;
    await draw(next);
    return true;
  }

  /** 選んだ頁を、画面に入っておる頁から順に描き、選ばれなかった頁は放す */
  async function update() {
    if (running) {
      again = true;
      return;
    }
    running = true;
    try {
      do {
        again = false;
        const wanted = choose();
        const keep = new Set(wanted.map((slot) => slot.n));
        for (const slot of slots) {
          if (!keep.has(slot.n) && slot.canvas) release(slot);
        }
        report('rendering');
        for (const slot of wanted) {
          if (slot.state === 'idle') await draw(slot);
          if (again) break;
        }
        // 選んだ頁が一頁も描けておらぬなら、範囲の外の頁を試し、選び直す
        if (!again && (await probeUntried())) again = true;
      } while (again);
    } finally {
      running = false;
    }
    if (
      drawnOnce.size === 0 &&
      slots.length > 0 &&
      slots.every((slot) => slot.state === 'failed')
    ) {
      // 全ての頁を試して、一頁も描けなかった。文書そのものを描けぬと見て、親に知らせる
      message.textContent = 'PDF を表示できませんでした';
      report('error');
      return;
    }
    report('done');
  }

  /** @param {Set<number>} into */
  const track = (into) => (/** @type {IntersectionObserverEntry[]} */ entries) => {
    for (const entry of entries) {
      const n = Number(/** @type {HTMLElement} */ (entry.target).dataset.page);
      if (entry.isIntersecting) into.add(n);
      else into.delete(n);
    }
    void update();
  };
  // 根はこの文書（iframe の中の画面）に名指す。省くと最上位の画面が根になり、この iframe は
  // 別の origin（null）ゆえ、前後に先に描く幅（rootMargin）が効かぬ
  const screenObserver = new IntersectionObserver(track(onScreen), { root: document });
  const nearbyObserver = new IntersectionObserver(track(nearby), {
    root: document,
    rootMargin: PRELOAD_MARGIN,
  });
  for (const slot of slots) {
    screenObserver.observe(slot.frame);
    nearbyObserver.observe(slot.frame);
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
