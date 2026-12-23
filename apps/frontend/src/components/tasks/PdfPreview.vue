<script setup lang="ts">
import type { PDFDocumentLoadingTask } from 'pdfjs-dist';
import { onBeforeUnmount, onMounted, ref } from 'vue';

/**
 * PDF の中身（バイト列）を pdf.js で解いて canvas に描く。
 *
 * ファイルを文書として開かない。blob の URL も iframe も object も embed も使わぬので、
 * PDF を名乗る別の種類のファイルが、アプリと同じ origin の文書として開かれて script が走る筋は無い。
 * ブラウザ組み込みの PDF の viewer にも頼らぬので、Chromium が sandbox 付きの iframe の
 * PDF を描かぬこと、Safari や Firefox で viewer の扱いが違うことに左右されない。
 */
const props = defineProps<{
  /** PDF のバイト列。pdf.js の worker へ渡すと中身が移るので、呼び出し側は使い回さぬこと */
  data: ArrayBuffer;
  /** 頁の canvas の代替の文に使う名前 */
  name?: string;
}>();

/** 描く頁数の上限。それより後ろはダウンロードで見てもらう */
const MAX_PAGES = 100;

const pages = ref<HTMLDivElement | null>(null);
const status = ref<'loading' | 'ready' | 'error'>('loading');
const truncatedAt = ref<number | null>(null);
let task: PDFDocumentLoadingTask | null = null;
let disposed = false;

async function renderAll() {
  try {
    const [pdfjs, worker] = await Promise.all([
      import('pdfjs-dist'),
      import('pdfjs-dist/build/pdf.worker.min.mjs?url'),
    ]);
    if (disposed) return;
    pdfjs.GlobalWorkerOptions.workerSrc = worker.default;
    // 6.x の pdf.js には、PDF の中の関数や字体を文字列から実行する経路（旧 isEvalSupported）が無い。
    // XFA の書式（script を含みうる）も描かぬ
    task = pdfjs.getDocument({
      data: new Uint8Array(props.data),
      enableXfa: false,
    });
    const doc = await task.promise;
    if (disposed) return;
    const total = Math.min(doc.numPages, MAX_PAGES);
    if (doc.numPages > MAX_PAGES) truncatedAt.value = MAX_PAGES;
    const width = pages.value?.clientWidth || 800;
    const ratio = Math.min(globalThis.devicePixelRatio || 1, 2);
    status.value = 'ready';
    for (let n = 1; n <= total; n += 1) {
      const page = await doc.getPage(n);
      if (disposed || !pages.value) return;
      const base = page.getViewport({ scale: 1 });
      const scale = (width / base.width) * ratio;
      const viewport = page.getViewport({ scale });
      const canvas = document.createElement('canvas');
      canvas.width = Math.floor(viewport.width);
      canvas.height = Math.floor(viewport.height);
      canvas.className = 'mx-auto mb-3 block h-auto max-w-full bg-white shadow';
      canvas.setAttribute('role', 'img');
      canvas.setAttribute('aria-label', `${props.name ?? 'PDF'} ${n} / ${doc.numPages} ページ`);
      canvas.dataset.pdfPage = String(n);
      pages.value.append(canvas);
      await page.render({ canvas, viewport }).promise;
    }
  } catch {
    if (!disposed) status.value = 'error';
  }
}

onMounted(renderAll);

onBeforeUnmount(() => {
  disposed = true;
  // 読み込みを止め、worker も終わらせる
  void task?.destroy().catch(() => {});
  task = null;
});
</script>

<template>
  <div>
    <p v-if="status === 'loading'" class="py-12 text-center text-sm text-muted-foreground">
      PDF を読み込み中…
    </p>
    <p
      v-else-if="status === 'error'"
      role="alert"
      class="py-12 text-center text-sm text-destructive"
    >
      PDF を表示できませんでした
    </p>
    <div ref="pages" class="max-h-[75vh] overflow-auto" :class="{ hidden: status === 'error' }" />
    <p v-if="truncatedAt" class="pt-2 text-center text-xs text-muted-foreground">
      先頭の {{ truncatedAt }} ページまで表示しています。全体はダウンロードで見られます。
    </p>
  </div>
</template>
