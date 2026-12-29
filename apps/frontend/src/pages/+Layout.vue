<!-- https://vike.dev/Layout -->

<script setup lang="ts">
import { computed, onBeforeUnmount, watch } from 'vue';
import { usePageContext } from 'vike-vue/usePageContext';
import AppLayout from '@/components/AppLayout.vue';
import ExternalLinkGuard from '@/components/ExternalLinkGuard.vue';
import PublicTaskPage from '@/components/tasks/PublicTaskPage.vue';
import { cancelSessionExpiredRedirect, publicViewActive } from '@/lib/api-vue-query';
import { useDiscardOperationsOnTenantSwitch } from '@/composables/useOperationStates';
import { useTenantStore } from '@/stores/tenant';

const pageContext = usePageContext();

// 公開画面を挟んでも見張りを切らさないよう、通常のレイアウトではなくここで持つ
const tenantStore = useTenantStore();
useDiscardOperationsOnTenantSwitch(() => tenantStore.selectedTenantId);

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

// 前の画面で予約した 401 のサインイン転送を、公開画面へ移ったら解除する
watch(
  publicData,
  (data) => {
    publicViewActive.value = !!data;
    if (data) cancelSessionExpiredRedirect();
  },
  { immediate: true },
);

onBeforeUnmount(() => {
  publicViewActive.value = false;
});
</script>

<template>
  <PublicTaskPage v-if="publicData" :data="publicData as never" />
  <AppLayout v-else>
    <slot />
  </AppLayout>
  <!-- 公開の画面の説明のリンクも確認を通すよう、両方の画面で 1 つを使う -->
  <ExternalLinkGuard />
</template>
