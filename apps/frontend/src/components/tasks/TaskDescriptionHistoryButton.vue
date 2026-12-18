<script setup lang="ts">
/**
 * 説明の見出しに置く「説明の変更履歴」ボタンと、その履歴ダイアログ。
 * ペインと詳細ページの両方の `description-actions` に置く。ダイアログは初めて開いたときに mount する。
 */
import { History } from '@lucide/vue';
import { Button } from '@koyori-app/ui-vue';
import { ref } from 'vue';

import TaskDescriptionHistory from '@/components/tasks/TaskDescriptionHistory.vue';
import { renderOnServer } from '@/composables/useRenderedDescription';
import type { components } from '@/generated/api';
import type { ProjectUuid, TenantUuid } from '@/lib/api-ids';

const props = defineProps<{
  tenantId?: TenantUuid | null;
  projectId?: ProjectUuid | null;
  taskId: string;
  tenantDisplayId: string;
  task: Pick<components['schemas']['TaskDetailResponse'], 'description' | 'mentions'>;
}>();

/** 戻す版の原文（空の版は空文字） */
const emit = defineEmits<{ restore: [body: string] }>();

const mounted = ref(false);
const open = ref(false);
function openHistory() {
  mounted.value = true;
  open.value = true;
}
function renderMarkdown(markdown: string) {
  return renderOnServer({
    description: markdown,
    scope: `task-history-${props.taskId}`,
    tenant: props.tenantDisplayId,
    mentions: props.task.mentions,
  }).then((rendered) => rendered.html);
}
function restore(body: string) {
  emit('restore', body);
  open.value = false;
}
</script>

<template>
  <Button type="button" variant="ghost" ariaLabel="説明の変更履歴" @click="openHistory">
    <template #icon><History class="size-4" aria-hidden="true" /></template>
  </Button>
  <TaskDescriptionHistory
    v-if="mounted && tenantId && projectId"
    v-model:open="open"
    :tenant-id="tenantId"
    :project-id="projectId"
    :task-id="taskId"
    :current="task.description ?? ''"
    :render-markdown="renderMarkdown"
    @restore="restore"
  />
</template>
