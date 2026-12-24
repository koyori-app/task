<script setup lang="ts">
import type { IbisOfficeEvent, IbisOfficeHandle } from '@ibisjp/ibis-office';
import { nextTick, onBeforeUnmount, onMounted, ref } from 'vue';

import {
  OFFICE_VIEWER_DOWNLOAD_HINT,
  OFFICE_VIEWER_NARROW_QUERY,
  OFFICE_VIEWER_TIMEOUT_MS,
  officeViewerOptions,
  officeViewerOrigin,
  officeViewerPageUrl,
} from '@/lib/office-viewer';

/**
 * Office の文書（docx・xlsx・pptx・csv・tsv）の中身（バイト列）を、別の host から配る ibisOffice の
 * iframe に読むだけで開かせる。
 *
 * - バイト列は呼び出し側が今の権限の口で取って渡す。この部品は URL も file の id も持たない。
 * - iframe は task とは別の host（server/office-viewer-headers.ts）。task の cookie は送られず、
 *   中の script は task の API・storage・この画面の DOM に届かない。
 * - `sandbox="allow-scripts allow-same-origin"`: ibisOffice は自分の origin を要る（null の origin では
 *   橋が繋がらない）。別の origin なので、iframe が自分の sandbox を外す筋は無く、親の画面の遷移・
 *   popup・form・download は sandbox が止める。
 * - 「描けた」が来なければ（読めない・WebGPU が無い・時間切れ）、`failed` を出す。呼び出し側は
 *   download へ逃がす。
 */
const props = defineProps<{
  /** 文書のバイト列。ibisOffice へ移す（transfer）ので、呼び出し側は使い回さぬこと */
  data: ArrayBuffer;
  /** file の名（拡張子で形式が決まる） */
  name: string;
  /** 中身の版（ETag や更新の時刻）。読むだけの間は使われぬが、後で保存を足す時の鍵になる */
  version?: string;
}>();

const emit = defineEmits<{
  failed: [reason: string];
}>();

type ViewState = 'idle' | 'loading' | 'ready' | 'error';

const frame = ref<HTMLIFrameElement | null>(null);
const state = ref<ViewState>('idle');
const message = ref('');
/** 狭い画面では、利用者が押すまで読み込まない（初めは約 30 MB を読む） */
const deferred = ref(false);
const src = ref<string | null>(null);

let handle: IbisOfficeHandle | null = null;
let timer: ReturnType<typeof setTimeout> | undefined;
let finished = false;

function fail(reason: string) {
  if (finished) return;
  finished = true;
  clearTimeout(timer);
  state.value = 'error';
  message.value = reason;
  emit('failed', reason);
}

function succeed() {
  if (finished) return;
  finished = true;
  clearTimeout(timer);
  state.value = 'ready';
}

async function start() {
  deferred.value = false;
  state.value = 'loading';
  const officeOrigin = officeViewerOrigin();
  src.value = officeViewerPageUrl(officeOrigin, window.location.origin);
  timer = setTimeout(() => fail('時間内に表示できませんでした'), OFFICE_VIEWER_TIMEOUT_MS);
  // iframe が DOM に入るのを待つ
  await nextTick();
  const iframe = frame.value;
  if (!iframe) return fail('表示の枠を作れませんでした');
  try {
    // 橋は配っておる editor と同じ版の物（package の中の物）を、この頁の bundle から使う
    const { attachIframe } = await import('@ibisjp/ibis-office');
    const attached = await attachIframe(iframe, {
      officeOrigin,
      options: officeViewerOptions(officeOrigin),
      host: {},
      onEvent: (event: IbisOfficeEvent) => {
        if (event.type === 'rendered') succeed();
        else if (event.type === 'openFailed') fail('この文書は読めませんでした');
        // WebGPU の無いブラウザでは、ここに来る（wasm を読み込む前に断られる）
        else if (event.type === 'error') fail(event.message || '表示できませんでした');
      },
    });
    handle = attached;
    if (finished) return;
    // load は、編集器が止まると返らぬことがある。待たずに event と時間切れで抜ける
    void attached
      .load({
        name: props.name,
        bytes: props.data,
        version: props.version ?? '0',
        readOnly: true,
        readOnlyMessage: '読むだけで開いています',
      })
      .catch(() => fail('この文書は読めませんでした'));
  } catch {
    fail('表示の部品に繋がりませんでした');
  }
}

onMounted(() => {
  deferred.value = window.matchMedia?.(OFFICE_VIEWER_NARROW_QUERY).matches ?? false;
  if (!deferred.value) void start();
});

onBeforeUnmount(() => {
  clearTimeout(timer);
  finished = true;
  try {
    handle?.destroy();
  } catch {
    // 繋がる前に閉じた時は destroy が投げうる。閉じるだけなので捨てる
  }
});
</script>

<template>
  <div class="relative" :data-office-state="state">
    <div v-if="deferred" class="py-12 text-center">
      <p class="text-sm text-muted-foreground">
        プレビューには初めに{{ OFFICE_VIEWER_DOWNLOAD_HINT }}を読み込みます。
      </p>
      <button
        type="button"
        class="mt-3 rounded border px-3 py-1.5 text-sm"
        data-office-start
        @click="start"
      >
        プレビューを読み込む
      </button>
    </div>
    <template v-else>
      <p v-if="state === 'loading'" class="py-3 text-center text-sm text-muted-foreground">
        文書を読み込み中…（初めは{{ OFFICE_VIEWER_DOWNLOAD_HINT }}を読み込みます）
      </p>
      <p
        v-else-if="state === 'error'"
        role="alert"
        class="py-12 text-center text-sm text-destructive"
      >
        プレビューを表示できませんでした（{{ message }}）。ダウンロードしてご覧ください。
      </p>
      <iframe
        v-if="src"
        ref="frame"
        :src="src"
        :title="name"
        sandbox="allow-scripts allow-same-origin"
        referrerpolicy="no-referrer"
        class="h-[75vh] w-full border-0 bg-white"
        :class="{ hidden: state === 'error' }"
      />
    </template>
    <a
      href="https://github.com/ibisjp/ibis-office"
      target="_blank"
      rel="noopener noreferrer"
      class="absolute bottom-1 right-2 rounded bg-white/80 px-1.5 text-[11px] text-muted-foreground underline"
      data-office-attribution
      >Powered by ibisOffice</a
    >
  </div>
</template>
