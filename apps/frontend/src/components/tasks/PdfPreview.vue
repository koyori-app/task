<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from 'vue';

/**
 * PDF の中身（バイト列）を、`sandbox="allow-scripts"` の iframe の中の viewer（public/pdf-viewer/）に
 * 描かせる。viewer は pdf.js を動かす。
 *
 * - ファイルを文書として開かない。blob の URL も使わず、PDF のバイト列を postMessage で渡すだけなので、
 *   PDF を名乗る別の種類のファイルが、アプリと同じ origin の文書として開かれる筋は無い。
 * - iframe に `allow-same-origin` を付けない。viewer の origin は null になり、pdf.js の解析が
 *   将来の不具合で破られても、task の cookie・storage・API・この画面の DOM には届かない。
 * - ブラウザ組み込みの PDF の viewer に頼らぬので、Chromium が sandbox 付きの iframe の PDF を
 *   描かぬこと、ブラウザごとの viewer の違いに左右されない。
 *
 * viewer との約束（message の形）は public/pdf-viewer/viewer.js の頭に書く。
 */
const props = defineProps<{
  /** PDF のバイト列。viewer へ移す（transfer）ので、呼び出し側は使い回さぬこと */
  data: ArrayBuffer;
  /** iframe の title に使う名前 */
  name?: string;
}>();

const VIEWER_URL = '/pdf-viewer/viewer.html';
/** viewer からの「読み込めた」が来るまでの上限 */
const LOAD_TIMEOUT_MS = 30_000;

type ViewState = 'loading' | 'ready' | 'error';

const frame = ref<HTMLIFrameElement | null>(null);
const state = ref<ViewState>('loading');
const pages = ref(0);
const rendered = ref(0);
/** 描けなかった頁の数（その頁だけに断りが出る。他の頁は見える） */
const failedPages = ref(0);
/** viewer がいま canvas を持っておる頁の数と、その山（見えておる頁と前後だけを描く） */
const live = ref(0);
const maxLive = ref(0);
/** viewer が持つ canvas の画素の和と、その上限 */
const pixels = ref(0);
const budget = ref(0);
/** viewer の段（'loading' | 'rendering' | 'done' | 'error'）。描きが一巡したかを試験が見る */
const phase = ref('loading');
const truncatedAt = ref<number | null>(null);
const assets = ref<{
  requested: number;
  failed: number;
  cmaps: number;
  fonts: number;
  wasm: number;
  failedUrls: string[];
}>({ requested: 0, failed: 0, cmaps: 0, fonts: 0, wasm: 0, failedUrls: [] });
let sent = false;
let timer: ReturnType<typeof setTimeout> | undefined;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null;
}

function count(value: unknown): number {
  return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0 ? value : 0;
}

function sendPdf() {
  const target = frame.value?.contentWindow;
  if (sent || !target) return;
  sent = true;
  // 宛先の origin は null で指名できぬので '*'。渡すのは、利用者が開いた PDF の中身だけ。
  // バイト列は transfer で移す（コピーしない）
  target.postMessage({ type: 'open', data: props.data, name: props.name }, '*', [props.data]);
}

function onMessage(event: MessageEvent) {
  // viewer の iframe は sandbox で origin が null になる。origin では送り手を判じられぬので、
  // この iframe の window から来た message だけを受ける（event.source を比べる）
  if (event.source === null || event.source !== frame.value?.contentWindow) return;
  const body: unknown = event.data;
  if (!isRecord(body)) return;
  if (body.type === 'ready') {
    sendPdf();
    return;
  }
  if (body.type !== 'state') return;
  if (body.state === 'error') {
    state.value = 'error';
    phase.value = 'error';
    return;
  }
  if (body.state !== 'loading' && body.state !== 'rendering' && body.state !== 'done') return;
  state.value = body.state === 'loading' ? 'loading' : 'ready';
  phase.value = body.state;
  pages.value = count(body.pages);
  rendered.value = count(body.rendered);
  failedPages.value = count(body.failed);
  live.value = count(body.live);
  maxLive.value = count(body.maxLive);
  pixels.value = count(body.pixels);
  budget.value = count(body.budget);
  truncatedAt.value = body.truncatedAt === null ? null : count(body.truncatedAt) || null;
  if (isRecord(body.assets)) {
    assets.value = {
      requested: count(body.assets.requested),
      failed: count(body.assets.failed),
      cmaps: count(body.assets.cmaps),
      fonts: count(body.assets.fonts),
      wasm: count(body.assets.wasm),
      // 取り損ねた file の名（診断用）。文字列だけを、数と長さを絞って受ける
      failedUrls: Array.isArray(body.assets.failedUrls)
        ? body.assets.failedUrls
            .filter((url): url is string => typeof url === 'string')
            .slice(0, 5)
            .map((url) => url.slice(0, 200))
        : [],
    };
  }
}

onMounted(() => {
  window.addEventListener('message', onMessage);
  timer = setTimeout(() => {
    if (!sent) state.value = 'error';
  }, LOAD_TIMEOUT_MS);
});

onBeforeUnmount(() => {
  window.removeEventListener('message', onMessage);
  clearTimeout(timer);
});
</script>

<template>
  <div
    :data-pdf-state="state"
    :data-pdf-pages="pages"
    :data-pdf-rendered="rendered"
    :data-pdf-failed="failedPages"
    :data-pdf-live="live"
    :data-pdf-max-live="maxLive"
    :data-pdf-pixels="pixels"
    :data-pdf-budget="budget"
    :data-pdf-phase="phase"
    :data-pdf-assets="JSON.stringify(assets)"
  >
    <p v-if="state === 'loading'" class="py-3 text-center text-sm text-muted-foreground">
      PDF を読み込み中…
    </p>
    <p
      v-else-if="state === 'error'"
      role="alert"
      class="py-12 text-center text-sm text-destructive"
    >
      PDF を表示できませんでした
    </p>
    <iframe
      ref="frame"
      :src="VIEWER_URL"
      :title="name ?? 'PDF'"
      sandbox="allow-scripts"
      referrerpolicy="no-referrer"
      class="h-[75vh] w-full border-0 bg-white"
      :class="{ hidden: state === 'error' }"
    />
    <p v-if="failedPages > 0" class="pt-2 text-center text-xs text-muted-foreground">
      表示できなかったページがあります。全体はダウンロードで見られます。
    </p>
    <p v-if="truncatedAt" class="pt-2 text-center text-xs text-muted-foreground">
      先頭の {{ truncatedAt }} ページまで表示しています。全体はダウンロードで見られます。
    </p>
  </div>
</template>
