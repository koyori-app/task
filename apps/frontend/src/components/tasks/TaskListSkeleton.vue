<script setup lang="ts">
/**
 * タスク一覧の読み込み中に置く仮の行。行と同じ 2 段（題・ID）と右の列（担当・期限・優先度）の形にして、
 * 読み込み後に並びが跳ねないようにする。形は飾りなので読み上げには「読み込み中」だけを伝える。
 */
withDefaults(defineProps<{ rows?: number }>(), { rows: 6 });

/** 行ごとに題の長さを変える（同じ長さが並ぶと表に見えない） */
const WIDTHS = [44, 58, 36, 50, 62, 40];
</script>

<template>
  <div role="status" data-task-list-skeleton>
    <span class="sr-only">タスクを読み込んでいます</span>
    <div aria-hidden="true" class="animate-pulse motion-reduce:animate-none">
      <div v-for="index in rows" :key="index" class="flex items-center gap-3 px-3 py-2.5">
        <div class="size-5 shrink-0 rounded-full bg-fill-strong" />
        <div class="grid min-w-0 flex-1 gap-2">
          <div
            class="h-3 rounded-md bg-fill-strong"
            :style="{ width: `${WIDTHS[(index - 1) % WIDTHS.length]}%` }"
          />
          <div
            class="h-2.5 rounded-md bg-fill-strong"
            :style="{ width: `${Math.round(WIDTHS[(index - 1) % WIDTHS.length]! * 0.55)}%` }"
          />
        </div>
        <div class="hidden size-6 shrink-0 rounded-full bg-fill-strong sm:block" />
        <div class="hidden h-3 w-18 shrink-0 rounded-md bg-fill-strong sm:block" />
        <div class="hidden h-3 w-10 shrink-0 rounded-md bg-fill-strong sm:block" />
      </div>
    </div>
  </div>
</template>
