<script setup lang="ts">
import { IconPicker } from '@koyori-app/ui-vue';

/** 「おすすめ」に出す候補 */
const EMOJI_CHOICES = ['📁', '⚙️', '🎨', '🚀', '📊', '🧪', '📦', '🔧', '🌏', '💡', '🧭', '🗂️'];

/**
 * onImageSelect を渡したときだけ「画像」のタブを出す（作成フォームは画像を持たない）。
 * 画像を表示している間は絵文字を出さない。
 */
const props = defineProps<{
  modelValue: string | null;
  imageUrl?: string | null;
  disabled?: boolean;
  onImageSelect?: (file: File) => void;
  onImageRemove?: () => void;
}>();
const emit = defineEmits<{ 'update:modelValue': [value: string | null] }>();
</script>

<template>
  <IconPicker
    label="アイコンを選択"
    :image-url="props.imageUrl || undefined"
    :emoji="props.imageUrl ? undefined : (props.modelValue ?? undefined)"
    :emojis="EMOJI_CHOICES"
    :disabled="props.disabled"
    :on-emoji-change="(emoji: string) => emit('update:modelValue', emoji)"
    :on-clear="() => emit('update:modelValue', null)"
    :accept="props.onImageSelect ? 'image/png,image/jpeg' : undefined"
    :image-hint="props.onImageSelect ? 'PNG・JPEG、2 MiB まで' : undefined"
    :on-image-select="props.onImageSelect"
    :on-image-remove="props.onImageRemove"
  />
</template>
