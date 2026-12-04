<script setup lang="ts">
/**
 * `/` の挿入メニュー。キー操作はエディタ（Suggestion の onKeyDown）が受け、ここは出すだけ。
 * 位置は入力した `/` の矩形に @floating-ui/dom で合わせる。
 */
import { autoUpdate, computePosition, flip, offset, shift } from '@floating-ui/dom';
import { onBeforeUnmount, useTemplateRef, watch } from 'vue';

import type { SlashItem } from '@/lib/documents/editor/slash-items';

const props = defineProps<{
  items: readonly SlashItem[];
  selected: number;
  clientRect: (() => DOMRect | null) | null;
}>();

const emit = defineEmits<{ select: [item: SlashItem] }>();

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
    class="fixed z-50 max-h-72 w-60 overflow-y-auto rounded-md border bg-popover p-1 text-sm text-popover-foreground shadow-md"
    role="listbox"
    aria-label="挿入するブロック"
    data-slash-menu
  >
    <p v-if="items.length === 0" class="px-2 py-1.5 text-muted-foreground">該当なし</p>
    <button
      v-for="(item, index) in items"
      :key="item.id"
      type="button"
      role="option"
      :aria-selected="index === selected"
      class="block w-full rounded px-2 py-1.5 text-left"
      :class="index === selected ? 'bg-accent text-accent-foreground' : 'hover:bg-accent/60'"
      @mousedown.prevent
      @click="emit('select', item)"
    >
      {{ item.label }}
    </button>
  </div>
</template>
