<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, watch } from 'vue';

/**
 * 面の下端に出す光（見た目の試作）。親の面いっぱいに 1 枚の canvas を敷き、大きな楕円の上の縁だけを
 * 帯として見せる。8px を 1 点として粗く描き、ブラウザのなめらかな拡大でぼかす（点や粒は見せない）。
 * 動きは「またたき」: 帯の形は動かさず、向きの違う 3 つの淡いむらが、その場で別々の拍で明るくなって戻る。
 *
 * 出し続けない。`state` が loading・empty の間と、`flare()`（面を開いた瞬間）だけ見え、idle では沈んで消える。
 * sheet は、ダイアログの背景にごく薄く出し続ける。
 *
 * 親は `relative isolate` にする（canvas は `-z-10` で親の地の上・中身の下に入る）。
 * 飾りなので読み上げからは隠し、操作も受けない。動きを減らす設定では、止まった 1 枚だけを描く。
 */
type State = 'idle' | 'loading' | 'empty' | 'sheet';
/** [中心 x, 中心 y, 半径 x, 半径 y, 色の強さ, 濃さ, 縁のぼかし幅]。位置と半径は面に対する割合 */
type Shape = readonly [number, number, number, number, number, number, number];

const props = withDefaults(
  defineProps<{
    state?: State;
    /** 置かれた瞬間に 1 度光らせる（面を開いたとき） */
    flareOnMount?: boolean;
    /** 色。rainbow は青から紫へ横に混ぜる。blue は青 1 色（一覧のように中身が主役の面で使う） */
    tone?: 'rainbow' | 'blue';
  }>(),
  { state: 'idle', flareOnMount: false, tone: 'rainbow' },
);

const TARGET: Record<State, Shape> = {
  idle: [0.5, 2, 3, 1.12, 0.35, 0, 0.1],
  loading: [0.5, 2, 3, 1.5, 0.85, 0.4, 0.32],
  empty: [0.5, 2, 3, 1.6, 0.8, 0.5, 0.36],
  sheet: [0.5, 2, 3, 1.7, 0.5, 0.14, 0.6],
};
// 開くたびに出るので、濃さは読み込み中より少し上に留める（見本の 0.85 は実物では濃すぎた）
const FLARE: Shape = [0.5, 2, 3, 1.5, 0.95, 0.5, 0.34];
const FLARE_SHEET: Shape = [0.5, 2, 3, 1.85, 0.6, 0.24, 0.6];

/** 描くときの 1 点の大きさ（px） */
const PIXEL = 8;
/** 帯の横方向に順に混ぜる 6 色（青から紫） */
const PALETTE = ['#3186ff', '#5b6dff', '#8f7bff', '#6f8dff', '#53c8ff', '#3aa0ff'].map((hex) =>
  [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16)),
);
/** 光らせたあと、沈み始めるまでそのまま見せる時間（ms） */
const HOLD_MS = 500;
const FRAME_MS = 33;

const canvas = ref<HTMLCanvasElement | null>(null);

let ctx: CanvasRenderingContext2D | null = null;
let image: ImageData | null = null;
let current: number[] = [...TARGET.idle];
let dark = true;
let hold = 0;
let startedAt = 0;
let lastFrame = 0;
let frameCount = 0;
let raf = 0;
let observer: ResizeObserver | null = null;
let calm: MediaQueryList | null = null;

/** 明るい面では色を白へ寄せる。面の色から明暗を決める（入れ子の data-theme にも従う） */
function readTheme() {
  const el = canvas.value;
  if (!el) return;
  const value = getComputedStyle(el).getPropertyValue('--pane').trim();
  if (!/^#[0-9a-f]{6}$/i.test(value)) return;
  const [r, g, b] = [1, 3, 5].map((i) => parseInt(value.slice(i, i + 2), 16));
  dark = (r * 299 + g * 587 + b * 114) / 1000 < 128;
}

function resize() {
  const el = canvas.value;
  if (!el || !ctx) return;
  el.width = Math.max(1, Math.round(el.clientWidth / PIXEL));
  el.height = Math.max(1, Math.round(el.clientHeight / PIXEL));
  image = ctx.createImageData(el.width, el.height);
}

function draw(t: number) {
  const el = canvas.value;
  if (!el || !ctx || !image) return;
  const W = el.width;
  const H = el.height;
  const data = image.data;
  const [cx, cy, rx, ry, rawColour, strength, soft] = current;
  const colour = props.tone === 'blue' ? 0 : rawColour;
  const base = PALETTE[0];
  const wash = dark ? 0 : 0.4;
  data.fill(0);
  for (let y = 0; y < H; y++) {
    const py = y / H;
    const dy = (py - cy) / ry;
    if (dy > 1.2 || dy < -1.2) continue;
    for (let x = 0, o = y * W * 4; x < W; x++, o += 4) {
      const px = x / W;
      const dx = (px - cx) / rx;
      const q = dx * dx + dy * dy;
      if (q > 1.44) continue;
      let a = (1 - Math.sqrt(q)) / soft;
      if (a <= 0) continue;
      if (a > 1) a = 1;
      const twinkle =
        1 +
        0.15 *
          (Math.sin(px * 19 + py * 7) * Math.sin(t * 1.3) +
            Math.sin(py * 17 - px * 11) * Math.sin(t * 0.9 + 2) +
            Math.sin(px * 29 - py * 5) * Math.sin(t * 1.7 + 4));
      a = Math.min(1, a * a * (3 - 2 * a) * twinkle * strength);
      let u = (((px - cx) * 0.9 + 0.1) % 1) * 6;
      if (u < 0) u += 6;
      const i = u | 0;
      const f = u - i;
      const mix = f * f * (3 - 2 * f);
      const from = PALETTE[i % 6];
      const to = PALETTE[(i + 1) % 6];
      for (let k = 0; k < 3; k++) {
        let c = from[k] + (to[k] - from[k]) * mix;
        c = base[k] + (c - base[k]) * colour;
        data[o + k] = c + (255 - c) * wash;
      }
      data[o + 3] = a * 255;
    }
  }
  ctx.putImageData(image, 0, 0);
}

/** 動きを減らす設定のとき: 目標の形を止まった 1 枚で描く */
function drawStill() {
  readTheme();
  current = [...TARGET[props.state]];
  draw(0);
}

function step(now: number) {
  raf = requestAnimationFrame(step);
  if (now - lastFrame < FRAME_MS) return;
  lastFrame = now;
  const el = canvas.value;
  if (!el || !ctx || el.width < 2) return;
  if (frameCount++ % 30 === 0) readTheme();
  const target = TARGET[props.state];
  if (now > hold) current = current.map((v, i) => v + (target[i] - v) * 0.07);
  // 沈みきったら描くのをやめる（idle の間は何も動かさない）
  if (target[5] === 0 && current[5] < 0.02) {
    ctx.clearRect(0, 0, el.width, el.height);
    cancelAnimationFrame(raf);
    raf = 0;
    return;
  }
  draw(now / 1000 - startedAt);
}

function run() {
  if (!ctx) return;
  if (calm?.matches) return drawStill();
  if (!raf) raf = requestAnimationFrame(step);
}

/** 面を開いた瞬間などに 1 度光らせる。少し見せてから、いまの state の形へ沈む */
function flare() {
  if (!ctx || calm?.matches) return;
  current = [...(props.state === 'sheet' ? FLARE_SHEET : FLARE)];
  hold = performance.now() + HOLD_MS;
  startedAt = performance.now() / 1000;
  run();
}

function onCalmChange() {
  cancelAnimationFrame(raf);
  raf = 0;
  run();
}

onMounted(() => {
  const el = canvas.value;
  // 単体テストの DOM など、canvas を描けない環境では何もしない
  ctx = el?.getContext?.('2d') ?? null;
  if (!el || !ctx) return;
  calm = window.matchMedia('(prefers-reduced-motion: reduce)');
  calm.addEventListener('change', onCalmChange);
  resize();
  readTheme();
  if (typeof ResizeObserver !== 'undefined') {
    observer = new ResizeObserver(() => {
      resize();
      if (calm?.matches) drawStill();
    });
    observer.observe(el);
  }
  if (props.flareOnMount) flare();
  run();
});

watch(() => props.state, run);

onBeforeUnmount(() => {
  cancelAnimationFrame(raf);
  observer?.disconnect();
  calm?.removeEventListener('change', onCalmChange);
});

defineExpose({ flare });
</script>

<template>
  <canvas
    ref="canvas"
    aria-hidden="true"
    class="pointer-events-none absolute inset-0 -z-10 size-full"
  />
</template>
