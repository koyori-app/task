<script setup lang="ts">
/** ドキュメントの目次。項目を押すと `select` を出す（移動は親が行う） */
import type { OutlineItem } from '@/lib/documents/outline';

defineProps<{ items: readonly OutlineItem[] }>();
const emit = defineEmits<{ select: [item: OutlineItem] }>();
</script>

<template>
  <nav v-if="items.length > 0" aria-labelledby="document-outline" class="flex flex-col gap-2">
    <h2 id="document-outline" class="text-sm font-semibold">目次</h2>
    <ul class="flex flex-col gap-0.5 text-sm">
      <li
        v-for="(item, index) in items"
        :key="`${index}:${item.pos}`"
        :style="{ paddingInlineStart: `${(item.level - 1) * 0.75}rem` }"
      >
        <button
          type="button"
          class="w-full truncate rounded px-1 py-0.5 text-left text-muted-foreground hover:bg-accent hover:text-foreground"
          @click="emit('select', item)"
        >
          {{ item.text }}
        </button>
      </li>
    </ul>
  </nav>
</template>
