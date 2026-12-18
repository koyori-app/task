<script setup lang="ts">
import { computed } from 'vue';
import { PhLink, PhLock } from '@phosphor-icons/vue';

import { taskSeqKey } from '@/lib/task-display';

/**
 * 一覧の行のブロック関係のチップ（TASK-610）。待っている側は warning 系の色と錠、
 * 止めている側は info 系の色とリンクのアイコン。相手の一覧は TaskBlockHoverCard が
 * `data-task-block-mark` を起点に委譲で出す
 */
const props = defineProps<{
  taskId: string;
  seqId: number;
  projectKey: string;
  blockers?: readonly { id: string; seq_id: number }[];
  blockingCount?: number;
}>();

const emit = defineEmits<{ edit: [seqId: number] }>();

const waitingLabel = computed(() => {
  const first = props.blockers?.[0];
  if (!first) return null;
  const key = taskSeqKey(props.projectKey, first.seq_id);
  const rest = props.blockers!.length - 1;
  return rest > 0 ? `${key} ほか ${rest} 件待ち` : `${key} 待ち`;
});
const blockingLabel = computed(() =>
  props.blockingCount ? `${props.blockingCount} 件を止めている` : null,
);
// @mousedown.prevent: 押しても行へフォーカスを移さない（行はフォーカスで選択される）。
// @click.stop: 狭い幅で行全体に広げた「詳細を開く」の的へ伝えない
</script>

<template>
  <span v-if="waitingLabel || blockingLabel" class="inline-flex shrink-0 items-center gap-1">
    <button
      v-if="waitingLabel"
      type="button"
      class="inline-flex h-5 items-center gap-1 rounded-full bg-(--koyori-color-warning-subtle) px-2 text-[11px] font-medium whitespace-nowrap text-(--koyori-color-warning) focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
      data-task-block-mark="blocked"
      :data-task-id="taskId"
      :data-task-seq-id="seqId"
      @mousedown.prevent
      @click.stop="emit('edit', seqId)"
    >
      <PhLock class="size-3 shrink-0" aria-hidden="true" />{{ waitingLabel }}
    </button>
    <button
      v-if="blockingLabel"
      type="button"
      class="inline-flex h-5 items-center gap-1 rounded-full bg-(--koyori-color-info-subtle) px-2 text-[11px] font-medium whitespace-nowrap text-(--koyori-color-info) focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
      data-task-block-mark="blocking"
      :data-task-id="taskId"
      :data-task-seq-id="seqId"
      @mousedown.prevent
      @click.stop="emit('edit', seqId)"
    >
      <PhLink class="size-3 shrink-0" aria-hidden="true" />{{ blockingLabel }}
    </button>
  </span>
</template>
