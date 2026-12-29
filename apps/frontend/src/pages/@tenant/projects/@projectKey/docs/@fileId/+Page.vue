<script setup lang="ts">
import { Loader2 } from '@lucide/vue';
import { computed, shallowRef, watchEffect } from 'vue';
import { useData } from 'vike-vue/useData';
import { usePageContext } from 'vike-vue/usePageContext';

import DocumentDetail from '@/components/documents/DocumentDetail.vue';
import { useResolvedProjectId } from '@/composables/useResolvedProjectId';
import { useResolvedTenantId } from '@/composables/useResolvedTenantId';
import { sessionRedirectHeld } from '@/lib/api-vue-query';
import type { Data } from './+data';

const pageContext = usePageContext();
// Storybook 等で data が無いときは undefined（本文はクライアントの再描画へ倒れる）
const data = useData<Data>() as Data | undefined;
const tenantDisplayId = computed(() => String(pageContext.routeParams.tenant ?? ''));
const projectKey = computed(() => String(pageContext.routeParams.projectKey ?? ''));
const fileId = computed(() => String(pageContext.routeParams.fileId ?? ''));

const {
  tenantId,
  isTenantNotFound,
  isResolving: isTenantResolving,
  isError: isTenantResolveError,
} = useResolvedTenantId(tenantDisplayId);
const {
  projectId,
  isProjectNotFound,
  isResolving: isProjectResolving,
  isError: isProjectError,
} = useResolvedProjectId(tenantId, projectKey);

// 最後に解決できた ID（解決したときの文書に限る）。別のアカウントへ替わると一覧の取り直しで解決できなくなる（not found）が、
// 共同編集が未保存を残して元のアカウントを待つ間は、この ID で編集中の画面を外さない
const lastResolved = shallowRef<{
  tenant: string;
  projectKey: string;
  fileId: string;
  tenantId: NonNullable<typeof tenantId.value>;
  projectId: NonNullable<typeof projectId.value>;
} | null>(null);
watchEffect(() => {
  if (tenantId.value && projectId.value) {
    lastResolved.value = {
      tenant: tenantDisplayId.value,
      projectKey: projectKey.value,
      fileId: fileId.value,
      tenantId: tenantId.value,
      projectId: projectId.value,
    };
  }
});
const ids = computed(() => {
  if (tenantId.value && projectId.value) {
    return { tenantId: tenantId.value, projectId: projectId.value };
  }
  const last = lastResolved.value;
  if (
    !last ||
    last.tenant !== tenantDisplayId.value ||
    last.projectKey !== projectKey.value ||
    last.fileId !== fileId.value
  ) {
    return null;
  }
  return sessionRedirectHeld() ? last : null;
});
</script>

<template>
  <div v-if="!ids && (isTenantResolving || isProjectResolving)" class="flex justify-center py-16">
    <Loader2 class="size-8 animate-spin text-muted-foreground" />
  </div>
  <!-- 解決済みの ID があれば、一覧の取り直しの失敗（セッション切れの 401 など）で編集中の画面を外さない -->
  <p
    v-else-if="!ids && ((isTenantResolveError && !tenantId) || (isProjectError && !projectId))"
    class="py-16 text-center text-sm text-destructive"
  >
    ページの読み込みに失敗しました
  </p>
  <p
    v-else-if="!ids && (isTenantNotFound || isProjectNotFound)"
    class="py-16 text-center text-sm text-muted-foreground"
  >
    プロジェクトが見つかりません
  </p>
  <!-- 別のドキュメントへのクライアント遷移で共同編集のセッションを持ち越さない -->
  <DocumentDetail
    v-else-if="ids"
    :key="fileId"
    :tenant-id="ids.tenantId"
    :tenant-slug="tenantDisplayId"
    :project-id="ids.projectId"
    :project-key="projectKey"
    :file-id="fileId"
    :initial-html="data?.descriptionHtml ?? null"
    :initial-source="data?.descriptionSource ?? null"
  />
</template>
