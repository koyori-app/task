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
 *                  pages, rendered, failed, live, maxLive, pixels, budget, truncatedAt, assets }
 *     rendered: 一度でも描けた頁の数。failed: 描けなかった頁の数。
 *     live: いま canvas を持っておる頁の数。maxLive: その山。pixels: 持つ canvas の画素の和。budget: その上限。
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
/** 窓の大きさが変わってから、描きの幅を取り直すまで待つ時間（変化が落ち着くのを待ち、描き直しを暴走させぬ） */
const RESIZE_SETTLE_MS = 150;
/** 画素の和が上限を超える時に下げる倍率の刻み（倍率は、この刻みの段でだけ動く） */
const SHRINK_STEP = 0.05;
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
 *   pending: HTMLCanvasElement | null,
 *   aspect: number,
 *   aspectKnown: boolean,
 *   key: string,
 * }} PageSlot
 * pending: 今と違う解像度の canvas を差し替える時に、裏で描いておる新しい canvas（描き終えるまで DOM に入れぬ）。
 * aspect: 頁の縦横の比（高さ / 幅）。aspectKnown が false の間は、1 頁目の比の目安。
 * key: 見せておる canvas を描いた時の解像度（描きの幅と縮めの倍率）。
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
  const measureWidth = () => document.documentElement.clientWidth - 16 || 800;
  /** 描きの幅（CSS の px）。窓の大きさが変われば取り直す */
  let width = measureWidth();
  const ratio = Math.min(globalThis.devicePixelRatio || 1, 2);
  /**
   * 画素の和が上限を超える時に、描く倍率に掛ける数（1 は下げぬ）。画面の頁が上限を超える時にだけ下がり、
   * 窓の幅が変わった時にだけ 1 に戻す（スクロールでは上がらぬ。上げ下げで描き直しが続かぬよう）
   */
  let shrink = 1;
  const resolutionKey = () => `${width}:${shrink}`;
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
    slots.push({
      n,
      frame,
      canvas: null,
      task: null,
      page: null,
      state: 'idle',
      pending: null,
      aspect,
      aspectKnown: n === 1,
      key: '',
    });
  }

  /**
   * 頁を、今の幅と倍率 factor で描く時の canvas の寸法。見積もり（choose）と実の描き（draw）は、
   * この一つの関数で寸法を出す（見積もりと実の画素が食い違わぬよう）。縮めてから一枚の上限を当てる。
   * @param {number} pageAspect @param {number} factor
   */
  function canvasSize(pageAspect, factor) {
    let w = width * ratio * factor;
    let h = w * pageAspect;
    if (w * h > MAX_CANVAS_PIXELS) {
      const k = Math.sqrt(MAX_CANVAS_PIXELS / (w * h));
      w *= k;
      h *= k;
    }
    const cssWidth = w;
    return { cssWidth, width: Math.max(1, Math.floor(w)), height: Math.max(1, Math.floor(h)) };
  }
  /** @param {number} pageAspect @param {number} factor */
  const sizePixels = (pageAspect, factor) => {
    const size = canvasSize(pageAspect, factor);
    return size.width * size.height;
  };
  /** 頁を今の幅で縮めずに描いた時の画素（上限の目安に使う） @param {number} pageAspect */
  const estimatePixels = (pageAspect) => sizePixels(pageAspect, 1);
  /**
   * 持つ canvas の画素の和の上限。開いた時の幅で、1 頁目の比の頁を MAX_LIVE_CANVASES 枚描いた分。
   * 窓を縮めて画面に入る頁が増えても、広げて一枚が大きくなっても、canvas のメモリはこの内に収める
   * （画面に入る頁の数の上限を、数ではなく画素で保つ）
   */
  const pixelBudget = MAX_LIVE_CANVASES * estimatePixels(aspect);

  const liveCount = () => slots.filter((slot) => slot.canvas !== null).length;
  const report = (state) =>
    sendState(state, {
      pages: doc.numPages,
      rendered: drawnOnce.size,
      failed: failed.size,
      live: liveCount(),
      maxLive,
      pixels: slots.reduce(
        (sum, slot) =>
          sum +
          (slot.canvas ? slot.canvas.width * slot.canvas.height : 0) +
          (slot.pending ? slot.pending.width * slot.pending.height : 0),
        0,
      ),
      budget: Math.round(pixelBudget),
      truncatedAt,
    });

  /** 頁の canvas を放す（描きかけなら止める） @param {PageSlot} slot */
  /** @param {HTMLCanvasElement} canvas */
  const discard = (canvas) => {
    canvas.width = 0;
    canvas.height = 0;
    canvas.remove();
  };

  function release(slot) {
    slot.task?.cancel();
    slot.task = null;
    if (slot.pending) {
      discard(slot.pending);
      slot.pending = null;
    }
    if (slot.canvas) {
      discard(slot.canvas);
      slot.canvas = null;
    }
    slot.page?.cleanup();
    slot.page = null;
    if (slot.state === 'drawing' || slot.state === 'drawn') slot.state = 'idle';
  }

  /**
   * 一頁を今の解像度で描く。失敗はその頁だけに出す。
   * 既に canvas を見せておる頁（解像度が違う）は、新しい canvas を裏で描き終えてから差し替え、
   * 古い canvas はそれまで見せたままにする（描き直しの間に白い枠にせぬ）。
   * @param {PageSlot} slot
   */
  async function draw(slot) {
    slot.state = 'drawing';
    try {
      const page = slot.page ?? (await doc.getPage(slot.n));
      if (slot.state !== 'drawing') return;
      slot.page = page;
      const base = page.getViewport({ scale: 1 });
      if (!slot.aspectKnown) {
        const known = base.height / base.width;
        slot.aspectKnown = true;
        slot.frame.style.aspectRatio = `${base.width} / ${base.height}`;
        if (Math.abs(known - slot.aspect) > slot.aspect * 0.01) {
          // 目安の比と違う頁は、本当の比で画素の和を見積もり直してから描く（選び直す）
          slot.aspect = known;
          slot.state = 'idle';
          again = true;
          return;
        }
        slot.aspect = known;
      }
      const key = resolutionKey();
      const size = canvasSize(slot.aspect, shrink);
      const viewport = page.getViewport({ scale: size.cssWidth / base.width });
      const canvas = document.createElement('canvas');
      canvas.width = size.width;
      canvas.height = size.height;
      const swapping = slot.canvas !== null;
      if (swapping) {
        slot.pending = canvas;
      } else {
        slot.canvas = canvas;
        slot.key = key;
        slot.frame.append(canvas);
      }
      maxLive = Math.max(maxLive, liveCount());
      const task = page.render({ canvas, viewport });
      slot.task = task;
      await task.promise;
      slot.task = null;
      if (slot.state !== 'drawing') return;
      if (swapping && slot.canvas) {
        discard(slot.canvas);
        slot.pending = null;
        slot.canvas = canvas;
        slot.key = key;
        slot.frame.append(canvas);
      }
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

  /*
   * 描きの不変条件（試験で縛る）:
   * 1. 画面に入っておる頁の、描けた canvas は、新しい canvas を描き終えるまで放さぬ（白い枠にせぬ）。
   * 2. 描き終えて落ち着いた時の、持つ canvas の画素の和は pixelBudget の内。和が上限を超えるのは、
   *    画面の頁を差し替える間の、今の解像度の一枚分だけ。
   * 3. 倍率（shrink）が動くのは、画面の頁が上限を超える時（下げる）と、窓の幅が変わった時（1 に戻す）だけ。
   *    スクロールだけでは上がらぬので、画面の頁の数が行き来しても描き直しは続かぬ。
   * 4. 見積もりと実の描きは、同じ canvasSize で寸法を出す。頁の比が目安と違えば、描く前に選び直す。
   */
  /** 実際に画面に入っておる頁（先読みの幅を含まぬ） */
  const onScreen = new Set();
  /** 今の枠の位置で、画面に入っておるか（observer の報せを待たぬ） @param {PageSlot} slot */
  const visibleNow = (slot) => {
    const rect = slot.frame.getBoundingClientRect();
    return rect.bottom > 0 && rect.top < window.innerHeight;
  };
  /** 先読みの幅（PRELOAD_MARGIN）を含めて近い頁 */
  const nearby = new Set();
  let running = false;
  let again = false;

  /**
   * 描く頁を選ぶ。画面に入っておる頁は必ず描き、残りの枠を、画面の中ほどに近い先読みの頁で埋める。
   * - 倍率（shrink）は、画面の頁を今の倍率で描いた画素の和が上限を超える時にだけ、和が上限の内に
   *   収まる段まで下げる。ここでは上げぬ（窓の幅が変わった時にだけ 1 に戻す）。
   * - 先読みの頁は、数（MAX_LIVE_CANVASES）と画素の和（pixelBudget）の両方の内に収まる分だけ。
   * 寸法は canvasSize で出すので、選んだ頁を今の解像度で描き終えた時の実の画素の和は、上限の内に収まる。
   */
  function choose() {
    const shown = slots.filter((slot) => onScreen.has(slot.n) && slot.state !== 'failed');
    const anchor = [...(onScreen.size ? onScreen : nearby)].sort((a, b) => a - b);
    const center = anchor.length ? anchor[Math.floor(anchor.length / 2)] : 1;
    const byDistance = (a, b) => Math.abs(a.n - center) - Math.abs(b.n - center);
    const sumAt = (/** @type {PageSlot[]} */ list, /** @type {number} */ factor) =>
      list.reduce((sum, slot) => sum + sizePixels(slot.aspect, factor), 0);
    while (shrink > SHRINK_STEP && sumAt(shown, shrink) > pixelBudget) {
      shrink = Math.max(
        SHRINK_STEP,
        Math.round((shrink - SHRINK_STEP) / SHRINK_STEP) * SHRINK_STEP,
      );
    }
    let total = sumAt(shown, shrink);
    const picked = shown.sort(byDistance);
    const ahead = slots
      .filter((slot) => nearby.has(slot.n) && !onScreen.has(slot.n) && slot.state !== 'failed')
      .sort(byDistance);
    for (const slot of ahead) {
      if (picked.length >= MAX_LIVE_CANVASES) break;
      const pixels = sizePixels(slot.aspect, shrink);
      if (total + pixels > pixelBudget) break;
      total += pixels;
      picked.push(slot);
    }
    return picked;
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
        const key = resolutionKey();
        const stale = (/** @type {PageSlot} */ slot) =>
          slot.canvas !== null && slot.key !== key && slot.state !== 'drawing';
        for (const slot of slots) {
          // 選ばれなかった頁と、画面の外で今と違う解像度の頁は、先に放す（画面の外ゆえ白は見えぬ）。
          // 画面に入っておる頁は放さず、下で裏に描いて差し替える。observer の報せは一拍遅れうるので、
          // 今の枠の位置でも画面に入っておらぬ事を確かめてから放す
          if (!slot.canvas && !slot.pending) continue;
          if (onScreen.has(slot.n) || visibleNow(slot)) continue;
          if (!keep.has(slot.n) || stale(slot)) release(slot);
        }
        report('rendering');
        // 差し替え（古い canvas を見せたまま裏で描く）を先に済ませてから、新しい頁を描く。
        // 持つ画素は、差し替えのたびに減るので、和が上限を超えるのは差し替えの一枚の間だけ
        const order = [...wanted.filter(stale), ...wanted.filter((slot) => !stale(slot))];
        for (const slot of order) {
          if (slot.state === 'idle' || stale(slot)) await draw(slot);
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

  // 窓の大きさが変われば、描きの幅を取り直す。変化が落ち着くのを待ってから一度だけ選び直し、
  // 違う解像度の canvas を放して今の幅で描き直す（描きの競合と取り消しは update の仕掛けに乗る）
  /** @type {ReturnType<typeof setTimeout> | undefined} */
  let resizeTimer;
  new ResizeObserver(() => {
    clearTimeout(resizeTimer);
    resizeTimer = setTimeout(() => {
      const next = measureWidth();
      if (Math.abs(next - width) < 1) return;
      width = next;
      // 倍率を上げ直すのは、窓の幅が変わった時だけ（choose が、上限を超える分だけ下げ直す）
      shrink = 1;
      void update();
    }, RESIZE_SETTLE_MS);
  }).observe(document.documentElement);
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
