<script setup lang="ts">
import { HoverCard } from '@koyori-app/ui-vue';
import { useQuery } from '@tanstack/vue-query';
import { computed, ref } from 'vue';

import { TASK_RELATIONS_PATH } from '@/composables/useTaskSubtasks';
import type { components } from '@/generated/api';
import { fetchClient } from '@/lib/api-vue-query';
import { taskDetailHref, taskSeqKey } from '@/lib/task-display';

type StatusResponse = components['schemas']['ProjectStatusResponse'];
type Trigger = { taskId: string; seqId: number; kind: 'blocked' | 'blocking' };

/**
 * 一覧の行のブロック関係のチップ（TaskBlockMark）のホバーカード（TASK-610）。
 * 一覧の容れ物に 1 つだけ置き、`data-task-block-mark` を起点に委譲で開く。
 * 相手の一覧は開いたときに relations から取る。signal を渡さないので、閉じても取得は続いて
 * キャッシュに残り、詳細のブロック関係とも共有する
 */
const props = defineProps<{
  container: HTMLElement | null;
  tenantId: string | null | undefined;
  projectId: string | null | undefined;
  projectKey: string;
  tenantDisplayId: string;
  statuses: StatusResponse[];
  disabled?: boolean;
}>();

const emit = defineEmits<{ editBlocking: [seqId: number]; openTask: [seqId: number] }>();

// 閉じても最後の起点を持ち続け、閉じる途中で中身を消さない
const trigger = ref<Trigger | null>(null);
function onOpenChange(open: boolean, el: HTMLElement) {
  if (!open) return;
  const taskId = el.dataset.taskId;
  const seqId = Number(el.dataset.taskSeqId);
  const kind = el.dataset.taskBlockMark;
  trigger.value =
    taskId && Number.isInteger(seqId) && (kind === 'blocked' || kind === 'blocking')
      ? { taskId, seqId, kind }
      : null;
}

const relationsQuery = useQuery(
  computed(() => ({
    queryKey: [
      'get',
      TASK_RELATIONS_PATH,
      {
        params: {
          path: {
            tenant_id: props.tenantId ?? '',
            project_id: props.projectId ?? '',
            id: trigger.value?.taskId ?? '',
          },
        },
      },
    ] as const,
    queryFn: async () => {
      const { data, error } = await fetchClient.GET(TASK_RELATIONS_PATH, {
        params: {
          path: {
            tenant_id: props.tenantId!,
            project_id: props.projectId!,
            id: trigger.value!.taskId,
          },
        },
      });
      if (error) throw error;
      return data;
    },
    enabled: !!props.tenantId && !!props.projectId && !!trigger.value,
    retry: false,
  })),
);

const statusById = computed(() => new Map(props.statuses.map((s) => [s.id, s])));
// 行のチップと同じ定義: 完了・アーカイブ済みの相手は数えない（並びは API が seq_id 順で返す）
const entries = computed(() => {
  const data = relationsQuery.data.value;
  if (!data || !trigger.value) return [];
  return (trigger.value.kind === 'blocked' ? data.blocked_by : data.blocks)
    .filter((entry) => !entry.is_archived && !statusById.value.get(entry.status_id)?.is_done_state)
    .map((entry) => ({ entry, status: statusById.value.get(entry.status_id) }));
});

const seqKey = computed(() =>
  trigger.value ? taskSeqKey(props.projectKey, trigger.value.seqId) : null,
);
const heading = computed(() =>
  !seqKey.value
    ? 'ブロック関係'
    : trigger.value!.kind === 'blocked'
      ? `${seqKey.value} が待っているタスク`
      : `${seqKey.value} が止めているタスク`,
);
const editHref = computed(() =>
  trigger.value
    ? `${taskDetailHref(props.tenantDisplayId, props.projectKey, trigger.value.seqId)}#blocking`
    : undefined,
);

/** 素の左クリックは一覧の中で詳細を開く。修飾付きのクリックはリンクのまま新しいタブなどへ任せる */
function onEditClick(event: MouseEvent) {
  if (!trigger.value) return;
  if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey)
    return;
  event.preventDefault();
  emit('editBlocking', trigger.value.seqId);
}
</script>

<template>
  <HoverCard
    :container="container"
    selector="[data-task-block-mark]"
    :label="heading"
    :disabled="disabled"
    :on-open-change="onOpenChange"
  >
    <template #content>
      <div class="flex w-80 max-w-full flex-col text-sm" data-task-block-card>
        <p class="px-3 pt-2 pb-1 text-xs font-medium text-muted-foreground">{{ heading }}</p>
        <p v-if="relationsQuery.isPending.value" class="px-3 py-2 text-xs text-muted-foreground">
          読み込み中…
        </p>
        <div
          v-else-if="relationsQuery.isError.value"
          role="alert"
          class="flex items-center gap-2 px-3 py-2 text-xs"
        >
          <span class="text-destructive">ブロック関係を取得できませんでした</span>
          <button type="button" class="underline" @click="relationsQuery.refetch()">再試行</button>
        </div>
        <ul v-else class="max-h-56 overflow-y-auto" data-task-block-card-list>
          <li v-for="{ entry, status } in entries" :key="entry.relation_id">
            <button
              type="button"
              class="flex w-full items-center gap-2 px-3 py-1.5 text-left hover:bg-accent focus-visible:bg-accent focus-visible:outline-none"
              @click="emit('openTask', entry.seq_id)"
            >
              <span
                class="size-2 shrink-0 rounded-full"
                :style="{ backgroundColor: status?.color ?? '#94a3b8' }"
                aria-hidden="true"
              />
              <span class="shrink-0 font-mono text-xs text-muted-foreground">{{
                taskSeqKey(projectKey, entry.seq_id)
              }}</span>
              <span class="min-w-0 flex-1 truncate">{{ entry.title }}</span>
              <span class="shrink-0 text-xs text-muted-foreground">{{ status?.name ?? '' }}</span>
            </button>
          </li>
          <li v-if="!entries.length" class="px-3 py-2 text-xs text-muted-foreground">
            未完了のタスクはありません
          </li>
        </ul>
        <a
          :href="editHref"
          class="border-t px-3 py-2 text-xs hover:bg-accent hover:underline focus-visible:bg-accent focus-visible:outline-none"
          data-task-block-edit
          @click="onEditClick"
          >ブロック関係を編集</a
        >
      </div>
    </template>
  </HoverCard>
</template>
