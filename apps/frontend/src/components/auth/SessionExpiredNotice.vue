<script setup lang="ts">
import { Alert } from '@koyori-app/ui-vue';

/**
 * セッション切れの帯。`onHold` は、未保存を持つ画面（共同編集）が /signin への自動の移動を
 * 止めている間。別のタブでサインインし直せば、そのタブの送り直しが通って保存できる
 */
defineProps<{ onHold: boolean }>();
</script>

<template>
  <div v-if="onHold" class="flex flex-wrap items-center gap-2">
    <Alert
      class="min-w-0 flex-1"
      message="セッションが切れました。別のタブでサインインし直すと、未保存の変更を保存します。"
    />
    <a
      href="/signin"
      target="_blank"
      rel="noopener"
      class="rounded-md bg-background px-3 py-2 text-sm underline"
    >
      サインイン画面を開く
    </a>
  </div>
  <Alert v-else message="セッションが切れました。サインイン画面へ移動します。" />
</template>
