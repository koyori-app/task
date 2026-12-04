<script setup lang="ts">
/**
 * ドキュメントの目次。左の線の上に見出しを並べ、いま読んでいる見出しを線の色と太字で示す。
 * 字下げは文書でいちばん浅い見出しを基準にする。項目を押すと `select` を出す（移動は親が行う）
 */
import { TableOfContents } from '@lucide/vue';
import { computed } from 'vue';
import type { OutlineItem } from '@/lib/documents/outline';

const props = defineProps<{
  items: readonly OutlineItem[];
  /** いま読んでいる見出しの添字。無ければ -1 */
  active?: number;
}>();
const emit = defineEmits<{ select: [item: OutlineItem] }>();

const minLevel = computed(() => Math.min(...props.items.map((item) => item.level)));
</script>

<template>
  <nav v-if="items.length > 0" aria-labelledby="document-outline" class="flex flex-col gap-2">
    <h2
      id="document-outline"
      class="flex items-center gap-1.5 text-xs font-medium text-muted-foreground"
    >
      <TableOfContents :size="14" aria-hidden="true" />目次
    </h2>
    <ul class="flex flex-col border-l border-border text-sm">
      <li v-for="(item, index) in items" :key="`${index}:${item.pos}`">
        <button
          type="button"
          class="-ml-px block w-full truncate border-l-2 py-1 pr-2 text-left leading-5 transition-colors"
          :class="
            index === active
              ? 'border-primary font-medium text-foreground'
              : 'border-transparent text-muted-foreground hover:border-muted-foreground/40 hover:text-foreground'
          "
          :style="{ paddingInlineStart: `${0.75 + (item.level - minLevel) * 0.75}rem` }"
          :title="item.text"
          :aria-current="index === active ? 'location' : undefined"
          @click="emit('select', item)"
        >
          {{ item.text }}
        </button>
      </li>
    </ul>
  </nav>
</template>
