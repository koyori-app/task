<script setup lang="ts">
import { useTemplateRef } from 'vue';

import TaskRow from '@/components/tasks/TaskRow.vue';
import TaskRowHoverCard from '@/components/tasks/TaskRowHoverCard.vue';
import type { components } from '@/generated/api';

type TaskResponse = components['schemas']['TaskResponse'];
type StatusResponse = components['schemas']['ProjectStatusResponse'];

/**
 * 詳細の「似ているタスク」。サブタスクと同じ行（TaskRow）で並べ、ホバーでタスクのカードを出す。
 * 作成ダイアログの候補（SimilarTasksList）は ID と題だけの別の形のまま。
 */
defineProps<{
  tasks: components['schemas']['SimilarTaskHit'][];
  statuses: StatusResponse[];
  tenantDisplayId: string;
  projectKey: string;
  rowPending?: Record<string, unknown>;
  rowErrors?: Record<string, string | undefined>;
}>();

const emit = defineEmits<{
  open: [task: TaskResponse];
  'update:status': [task: TaskResponse, statusId: string];
}>();

const listEl = useTemplateRef<HTMLElement>('list');
</script>

<template>
  <section v-if="tasks.length" data-similar-tasks>
    <div class="mb-1.5 flex min-h-8 items-baseline gap-2">
      <h2 class="text-sm leading-8 font-semibold">似ているタスク</h2>
      <span class="text-xs text-muted-foreground">{{ tasks.length }} 件</span>
    </div>
    <ul ref="list" class="detail-rows @container grid gap-0.5">
      <li v-for="task in tasks" :key="task.id">
        <TaskRow
          :task="task"
          :project-key="projectKey"
          :tenant-display-id="tenantDisplayId"
          :statuses="statuses"
          :pending="!!rowPending?.[task.id]"
          :error="rowErrors?.[task.id]"
          @open="emit('open', $event)"
          @update:status="(row, statusId) => emit('update:status', row, statusId)"
        />
      </li>
    </ul>
    <TaskRowHoverCard
      :container="listEl"
      :tasks="tasks"
      :statuses="statuses"
      :project-key="projectKey"
      :tenant-display-id="tenantDisplayId"
    />
  </section>
</template>

<style scoped>
/*
 * TaskSubtaskPanel と同じ見た目。詳細の中の行は、一覧と同じ行（TaskRow）を静かにしたもの。行ごとに不透明な塗りを敷き、
 * ラベルはチップにせず色の点と文字で並べる（塗りの上に塗りを重ねない）
 */
.detail-rows > li {
  border-radius: 6px;
  background: var(--fill);
}
.detail-rows > li:first-child {
  border-top-left-radius: 16px;
  border-top-right-radius: 16px;
}
.detail-rows > li:last-child {
  border-bottom-left-radius: 16px;
  border-bottom-right-radius: 16px;
}
.detail-rows :deep([data-task-row]),
.detail-rows :deep([data-task-row] > div:first-child) {
  margin-inline: 0;
  border-radius: inherit;
}
.detail-rows :deep([data-task-row] > div:first-child),
.detail-rows :deep([data-task-row] > p) {
  padding-inline: 14px;
}
.detail-rows :deep([data-task-row-label]) {
  padding: 0;
  background: none;
}
.detail-rows :deep([data-task-row-assignees] > *) {
  border-color: var(--fill);
}
</style>
