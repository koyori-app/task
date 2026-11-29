<script setup lang="ts">
import { IconPicker } from '@koyori-app/ui-vue';

import { TENANT_EMOJI_CHOICES } from '@/components/tenants/tenant-icon';

const props = defineProps<{
  /** 画像 URL。空なら絵文字を出す */
  imageUrl: string;
  /** 未設定は null */
  emoji: string | null;
  disabled?: boolean;
  onImageSelect: (file: File) => void;
  onImageRemove: () => void;
}>();

const emit = defineEmits<{
  'update:emoji': [value: string | null];
}>();

function selectEmoji(emoji: string) {
  props.onImageRemove();
  emit('update:emoji', emoji);
}

function clear() {
  props.onImageRemove();
  emit('update:emoji', null);
}
</script>

<template>
  <IconPicker
    label="テナントアイコンを変更"
    :image-url="props.imageUrl || undefined"
    :emoji="props.emoji ?? undefined"
    :emojis="TENANT_EMOJI_CHOICES"
    :disabled="props.disabled"
    :on-emoji-change="selectEmoji"
    :on-clear="clear"
    accept="image/png,image/jpeg"
    image-hint="PNG・JPEG、2 MiB まで"
    :on-image-select="props.onImageSelect"
    :on-image-remove="props.onImageRemove"
  />
</template>
