<script setup lang="ts">
/**
 * タスク詳細のプロパティ 1 行（名前 → 値）。
 *
 * 左に薄い名前、右に操作できる値を並べる。行ごとにカードを積むと縦に伸びて一覧性が落ちるため、
 * この 1 行を単位にして 2 列へ並べる。値の 1 行目は高さ 36px の中央に置き、名前とそろえる
 * （値の側は min-h-9 items-center にする。値が複数行でも 1 行目で合う）。
 */
defineProps<{
  label: string;
}>();
</script>

<template>
  <div class="grid min-w-0 grid-cols-[88px_minmax(0,1fr)] items-start">
    <!-- 値の側が読み上げ名を持つので、名前は読み上げない -->
    <span class="truncate text-[13px] leading-9 text-muted-foreground" aria-hidden="true">
      {{ label }}
    </span>
    <div class="min-w-0 text-sm">
      <slot />
    </div>
  </div>
</template>
