<!-- https://vike.dev/Layout -->

<script setup lang="ts">
import { computed } from 'vue';
import { usePageContext } from 'vike-vue/usePageContext';
import AppLayout from '@/components/AppLayout.vue';
import PublicTaskPage from '@/components/tasks/PublicTaskPage.vue';

const pageContext = usePageContext();

// タスク詳細の公開・拒否ページは通常のレイアウトを組まず、読み取り専用の画面を直接描画する。
// 下位のレイアウトや通常の +Page.vue を起動しないよう、ルートと全パラメーターが一致するときだけ切り替える
const publicData = computed(() => {
  const data = pageContext.data as { mode?: string; route?: Record<string, string> } | undefined;
  if (!data?.route || (data.mode !== 'public' && data.mode !== 'error')) return null;
  const params = (pageContext.routeParams ?? {}) as Record<string, string | undefined>;
  const keys = ['tenant', 'projectKey', 'taskId'] as const;
  if (!keys.every((key) => String(params[key] ?? '') === data.route![key])) return null;
  return data;
});
</script>

<template>
  <PublicTaskPage v-if="publicData" :data="publicData as never" />
  <AppLayout v-else>
    <slot />
  </AppLayout>
</template>
