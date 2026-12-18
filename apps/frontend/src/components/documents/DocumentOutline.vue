<script setup lang="ts">
/**
 * ドキュメントの目次。左の線の上に見出しを並べ、いま読んでいる見出しを線の色と太字で示す。
 * 字下げは文書でいちばん浅い見出しを基準にする。項目を押すと `select` を出す（移動は親が行う）。
 * `collapsible` では折りたたみ（details）にし、項目を押したら閉じる（狭い画面で本文の上に置く）
 */
import { ChevronDown, TableOfContents } from '@lucide/vue';
import { computed, useId, useTemplateRef } from 'vue';
import type { OutlineItem } from '@/lib/documents/outline';

const props = defineProps<{
  items: readonly OutlineItem[];
  /** いま読んでいる見出しの添字。無ければ -1 */
  active?: number;
  collapsible?: boolean;
}>();
const emit = defineEmits<{ select: [item: OutlineItem] }>();

const headingId = useId();
const wrapper = useTemplateRef<HTMLElement>('wrapper');
function select(item: OutlineItem) {
  if (wrapper.value instanceof HTMLDetailsElement) wrapper.value.open = false;
  emit('select', item);
}

const minLevel = computed(() => Math.min(...props.items.map((item) => item.level)));
</script>

<template>
  <nav v-if="items.length > 0" :aria-labelledby="headingId">
    <component
      :is="collapsible ? 'details' : 'div'"
      ref="wrapper"
      :class="collapsible ? 'group rounded-md border bg-card' : 'flex flex-col gap-2'"
    >
      <component
        :is="collapsible ? 'summary' : 'div'"
        :class="
          collapsible &&
          'flex cursor-pointer list-none items-center justify-between px-3 py-2 [&::-webkit-details-marker]:hidden'
        "
      >
        <h2
          :id="headingId"
          class="flex items-center gap-1.5 text-xs font-medium text-muted-foreground"
        >
          <TableOfContents :size="14" aria-hidden="true" />目次
        </h2>
        <ChevronDown
          v-if="collapsible"
          :size="16"
          class="text-muted-foreground transition-transform group-open:rotate-180"
          aria-hidden="true"
        />
      </component>
      <ul class="flex flex-col text-sm" :class="collapsible && 'px-3 pb-2'">
        <li v-for="(item, index) in items" :key="`${index}:${item.pos}`">
          <button
            type="button"
            class="block w-full truncate border-l-2 py-1 pr-2 text-left leading-5 transition-colors"
            :class="
              index === active
                ? 'border-primary font-medium text-foreground'
                : 'border-muted-foreground/40 text-muted-foreground hover:border-muted-foreground/70 hover:text-foreground'
            "
            :style="{ paddingInlineStart: `${0.75 + (item.level - minLevel) * 0.75}rem` }"
            :title="item.text"
            :aria-current="index === active ? 'location' : undefined"
            @click="select(item)"
          >
            {{ item.text }}
          </button>
        </li>
      </ul>
    </component>
  </nav>
</template>
