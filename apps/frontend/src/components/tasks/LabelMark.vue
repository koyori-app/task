<script setup lang="ts">
import { computed, ref } from 'vue';

const props = defineProps<{
  label: { color: string; icon_url?: string | null; icon_emoji?: string | null };
}>();
const failedSrc = ref('');
const showImage = computed(
  () => !!props.label.icon_url && failedSrc.value !== props.label.icon_url,
);
</script>

<template>
  <img
    v-if="showImage"
    :src="label.icon_url!"
    alt=""
    decoding="async"
    loading="lazy"
    referrerpolicy="no-referrer"
    aria-hidden="true"
    class="size-3.5 shrink-0 rounded-xs object-cover"
    @error="failedSrc = label.icon_url ?? ''"
  />
  <span v-else-if="label.icon_emoji" aria-hidden="true" class="shrink-0 leading-none">{{
    label.icon_emoji
  }}</span>
  <span
    v-else
    class="inline-block size-2 shrink-0 rounded-full"
    :style="{ backgroundColor: label.color }"
    aria-hidden="true"
  />
</template>
