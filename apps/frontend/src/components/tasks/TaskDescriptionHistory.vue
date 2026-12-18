<script setup lang="ts">
/**
 * タスクの説明の変更履歴。ドキュメントと同じ履歴表示（DocumentHistory）をダイアログで出す。
 * 戻す操作は通常の説明の編集として親に返し、版の削除はここで確認して送る。
 */
import { ConfirmDialog, Dialog } from '@koyori-app/ui-vue';
import { useQuery, useQueryClient } from '@tanstack/vue-query';
import { computed, defineAsyncComponent, nextTick, ref, useTemplateRef } from 'vue';

import { ACTIVITIES_PATH } from '@/composables/useTaskActivities';
import type { components } from '@/generated/api';
import type { ProjectUuid, TenantUuid } from '@/lib/api-ids';
import {
  fetchClient,
  TASK_DESCRIPTION_REVISION_PATH,
  taskDescriptionRevisionQueryOptions,
  taskDescriptionRevisionsQueryOptions,
} from '@/lib/api-vue-query';

type Revision = components['schemas']['TaskDescriptionRevisionSummary'];

const DocumentHistory = defineAsyncComponent(
  () => import('@/components/documents/DocumentHistory.vue'),
);

const props = defineProps<{
  open: boolean;
  tenantId: TenantUuid;
  projectId: ProjectUuid;
  taskId: string;
  /** 今の説明文（無ければ空文字） */
  current: string;
  renderMarkdown?: (markdown: string) => Promise<string | null>;
}>();

const emit = defineEmits<{ 'update:open': [open: boolean]; restore: [body: string] }>();

const queryClient = useQueryClient();
const listOptions = computed(() =>
  taskDescriptionRevisionsQueryOptions(props.tenantId, props.projectId, props.taskId),
);
const listQuery = useQuery(computed(() => ({ ...listOptions.value, enabled: props.open })));
const revisions = computed(() =>
  ((listQuery.data.value?.revisions ?? []) as Revision[]).map((revision) => ({
    id: revision.id,
    at: revision.created_at,
    by: revision.editor?.username ?? '',
    canDelete: revision.can_delete,
  })),
);
const revisionOptions = (id: string) =>
  taskDescriptionRevisionQueryOptions(props.tenantId, props.projectId, props.taskId, id);

const body = useTemplateRef<HTMLElement>('body');
const deleteTarget = ref<string | null>(null);
const deleting = ref(false);
const deleteError = ref<string | null>(null);

function close() {
  emit('update:open', false);
}

function askDelete(id: string) {
  deleteError.value = null;
  deleteTarget.value = id;
}

/** 確認を閉じたら、フォーカスを履歴のダイアログへ戻す（押したボタンは消えていることがある） */
async function closeConfirm() {
  deleteTarget.value = null;
  await nextTick();
  body.value?.focus();
}

async function confirmDelete() {
  const id = deleteTarget.value;
  if (!id || deleting.value) return;
  deleting.value = true;
  try {
    const { error, response } = await fetchClient.DELETE(TASK_DESCRIPTION_REVISION_PATH, {
      params: {
        path: {
          tenant_id: props.tenantId,
          project_id: props.projectId,
          id: props.taskId,
          revision_id: id,
        },
      },
    });
    if (error) {
      deleteError.value =
        response.status === 403
          ? 'この版を削除できるのは、書いた人とプロジェクトを管理できる人だけです。'
          : response.status === 404
            ? 'この版は既に削除されています。'
            : (error.message ?? '版を削除できませんでした');
      // 他の人が先に消していれば一覧を取り直す
      if (response.status === 404)
        void queryClient.invalidateQueries({ queryKey: listOptions.value.queryKey });
      return;
    }
    await Promise.all([
      queryClient.invalidateQueries({ queryKey: listOptions.value.queryKey }),
      queryClient.invalidateQueries({ queryKey: ['get', ACTIVITIES_PATH] }),
    ]);
  } catch {
    deleteError.value = '版を削除できませんでした';
  } finally {
    deleting.value = false;
    await closeConfirm();
  }
}
</script>

<template>
  <div class="contents [--koyori-dialog-width:56rem]">
    <Dialog :open="open" title="説明の変更履歴" plain :on-close="close">
      <div v-if="open" ref="body" tabindex="-1" class="flex flex-col gap-2 p-4 outline-none">
        <p v-if="deleteError" role="alert" class="text-sm text-destructive">{{ deleteError }}</p>
        <DocumentHistory
          :revisions="revisions"
          :list-error="listQuery.isError.value"
          :revision-options="revisionOptions"
          :current="current"
          :can-restore="true"
          :render-markdown="renderMarkdown"
          @restore="emit('restore', $event)"
          @close="close"
          @delete="askDelete"
        />
      </div>
    </Dialog>
    <ConfirmDialog
      :open="deleteTarget !== null"
      title="この版を履歴から削除しますか？"
      message="削除すると元に戻せません。"
      confirm-label="削除する"
      destructive
      :on-confirm="confirmDelete"
      :on-cancel="closeConfirm"
    />
  </div>
</template>
