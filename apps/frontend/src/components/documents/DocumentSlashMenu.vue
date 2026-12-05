<script setup lang="ts" generic="T extends { id: string; label: string; icon?: Component }">
/**
 * `/` の挿入メニューと、埋め込める URL を貼ったときのメニュー。キー操作はエディタが受け、
 * ここは出すだけ。位置は渡された矩形（入力した `/` や貼ったリンク）に @floating-ui/dom で合わせる。
 */
import { autoUpdate, computePosition, flip, offset, shift } from '@floating-ui/dom';
import { onBeforeUnmount, useTemplateRef, watch, type Component } from 'vue';

const props = defineProps<{
  items: readonly T[];
  /** 一覧の名前（読み上げ） */
  label?: string;
  selected: number;
  clientRect: (() => DOMRect | null) | null;
}>();

const emit = defineEmits<{ select: [item: T] }>();

const menu = useTemplateRef<HTMLElement>('menu');
let stop: (() => void) | undefined;

watch(
  [menu, () => props.clientRect],
  ([element, rect]) => {
    stop?.();
    stop = undefined;
    if (!element || !rect) return;
    const reference = { getBoundingClientRect: () => rect() ?? new DOMRect() };
    stop = autoUpdate(reference, element, () => {
      void computePosition(reference, element, {
        placement: 'bottom-start',
        strategy: 'fixed',
        middleware: [offset(4), flip(), shift({ padding: 8 })],
      }).then(({ x, y }) => {
        Object.assign(element.style, { left: `${x}px`, top: `${y}px` });
      });
    });
  },
  { flush: 'post' },
);

watch(
  () => props.selected,
  (index) => {
    menu.value?.querySelectorAll('[role="option"]')[index]?.scrollIntoView?.({ block: 'nearest' });
  },
);

onBeforeUnmount(() => stop?.());
</script>

<template>
  <div
    ref="menu"
    class="fixed z-50 doc-slash-menu max-h-72 w-60 overflow-y-auto rounded-md border bg-popover p-1 text-sm text-popover-foreground shadow-md"
    role="listbox"
    :aria-label="label ?? '挿入するブロック'"
    data-slash-menu
  >
    <p v-if="items.length === 0" class="px-2 py-1.5 text-muted-foreground">該当なし</p>
    <button
      v-for="(item, index) in items"
      :key="item.id"
      type="button"
      role="option"
      :aria-selected="index === selected"
      class="flex w-full items-center gap-2 rounded px-2 py-1.5 text-left"
      :class="index === selected ? 'bg-accent text-accent-foreground' : 'hover:bg-accent/60'"
      @mousedown.prevent
      @click="emit('select', item)"
    >
      <component
        :is="item.icon"
        v-if="item.icon"
        :size="16"
        class="shrink-0 opacity-70"
        aria-hidden="true"
      />
      {{ item.label }}
    </button>
  </div>
</template>

<style scoped>
/* 項目はキーで選ぶので、スクロールバーは出さない（ホイールとタッチでは動く） */
.doc-slash-menu {
  scrollbar-width: none;
}
.doc-slash-menu::-webkit-scrollbar {
  display: none;
}
</style>
