<script setup lang="ts">
import { computed, defineAsyncComponent, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { useQuery } from '@tanstack/vue-query';
import type { components } from '@/generated/api';
import type { ProjectUuid, TenantUuid } from '@/lib/api-ids';
import {
  fetchClient,
  useAssignableUsersQuery,
  projectLabelsQueryOptions,
  projectTaskTypesQueryOptions,
} from '@/lib/api-vue-query';
import { Button, Dialog } from '@koyori-app/ui-vue';
import { runWhenIdle } from '@/lib/run-when-idle';

type CreatedTask = components['schemas']['TaskDetailResponse'];
// 作成ダイアログはエディター（CodeMirror）を連れてくるので、初回の読み込みに入れず、
// 表示が落ち着いた後（idle）に先に読んでおく（TASK-625）
const loadCreateTaskDialog = () => import('@/components/tasks/CreateTaskDialog.vue');
const CreateTaskDialog = defineAsyncComponent(loadCreateTaskDialog);
let cancelPrefetch: (() => void) | undefined;
onMounted(() => {
  cancelPrefetch = runWhenIdle(() => {
    // 先読みの失敗は捨てる。「次へ」の時に読み直す
    loadCreateTaskDialog().catch(() => {});
  });
});
onBeforeUnmount(() => cancelPrefetch?.());
const props = defineProps<{
  open: boolean;
  tenantId: TenantUuid;
  projects: components['schemas']['ProjectResponse'][];
  /** 担当者の初期値にする利用者（ホームでは自分） */
  /** 開いたときに選んでおくプロジェクト。一覧に無ければ先頭を選ぶ */
  initialProjectId?: string;
}>();
const emit = defineEmits<{
  'update:open': [open: boolean];
  created: [
    task: CreatedTask,
    project: components['schemas']['ProjectResponse'],
    options: { keepOpen: boolean },
  ];
}>();
const selectedId = ref('');
const editing = ref(false);
const project = computed(() => props.projects.find((p) => p.id === selectedId.value));
const projectId = computed(() => project.value?.id as ProjectUuid | undefined);
const STATUSES_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/statuses' as const;
const statuses = useQuery({
  queryKey: computed(
    () =>
      [
        'get',
        STATUSES_PATH,
        {
          params: { path: { tenant_id: props.tenantId, project_id: projectId.value ?? '' } },
        },
      ] as const,
  ),
  queryFn: async ({ queryKey, signal }) => {
    const { data, error } = await fetchClient.GET(STATUSES_PATH, {
      params: queryKey[2].params,
      signal,
    });
    if (error) throw error;
    return data;
  },
  enabled: computed(() => props.open && !!projectId.value),
});
const labels = useQuery(
  computed(() => ({
    ...projectLabelsQueryOptions(props.tenantId, projectId.value),
    enabled: props.open && editing.value && !!projectId.value,
  })),
);
const taskTypes = useQuery(
  computed(() => ({
    ...projectTaskTypesQueryOptions(props.tenantId, projectId.value),
    enabled: props.open && editing.value && !!projectId.value,
  })),
);
const members = useAssignableUsersQuery(
  () => props.tenantId,
  () => (props.open && editing.value ? projectId.value : null),
);
watch(
  () => props.open,
  (open) => {
    if (open) {
      const initial = props.projects.find((p) => p.id === props.initialProjectId);
      selectedId.value = (initial ?? props.projects[0])?.id ?? '';
    } else {
      editing.value = false;
      selectedId.value = '';
    }
  },
  { immediate: true },
);
// 先読みが済む前に「次へ」が押されたら、読み終わるまで選ぶ段のダイアログを残す（何も出ない間を作らない）。
// 読み込みに失敗しても作成の段へ進む（非同期の部品が読み直す。先読みの前と同じ振る舞い）
let advancing = false;
async function goNext() {
  if (advancing) return;
  advancing = true;
  try {
    await loadCreateTaskDialog();
  } catch {
    // 上のとおり進む
  } finally {
    advancing = false;
  }
  // 読む間に閉じられたら進まない（次に開いた時に選ぶ段から始める）
  if (props.open && project.value) editing.value = true;
}
function close() {
  emit('update:open', false);
}
// close() で selectedId が空になるので、先にプロジェクトを捕まえる。
// 続けて作成するときは閉じない（created は毎回上げる）
function onCreated(task: CreatedTask, options: { keepOpen: boolean }) {
  const created = project.value;
  if (!options.keepOpen) close();
  if (created) emit('created', task, created, options);
}
</script>

<template>
  <Dialog
    :open="open && !editing"
    title="タスクを作成"
    description="タスクを追加するプロジェクトを選んでください。"
    :on-close="close"
  >
    <div class="grid gap-4">
      <label class="grid gap-2 text-sm">
        プロジェクト
        <select v-model="selectedId" class="h-10 rounded-md border bg-background px-3">
          <option v-for="p in projects" :key="p.id" :value="p.id">{{ p.name }}</option>
        </select>
      </label>
      <div v-if="statuses.isError.value" role="alert" class="text-sm text-destructive">
        ステータスを取得できませんでした。
        <Button variant="tertiary" label="再試行" @click="statuses.refetch()" />
      </div>
      <p
        v-else-if="statuses.isSuccess.value && !statuses.data.value?.length"
        class="text-sm text-muted-foreground"
      >
        このプロジェクトにはステータスがありません。プロジェクト設定で追加してください。
      </p>
    </div>
    <template #actions>
      <Button
        :disabled="!project || !statuses.isSuccess.value || !statuses.data.value?.length"
        :label="statuses.isLoading.value ? '読み込み中…' : '次へ'"
        @click="goNext"
      />
    </template>
  </Dialog>
  <CreateTaskDialog
    v-if="project && editing"
    :open="open"
    :tenant-id="tenantId"
    :project-id="project.id"
    :project-key="project.key"
    :statuses="statuses.data.value ?? []"
    :labels="labels.data.value"
    :labels-loading="labels.isLoading.value"
    :labels-error="labels.isError.value && !labels.data.value"
    :task-types="taskTypes.data.value"
    :task-types-loading="taskTypes.isLoading.value"
    :task-types-error="taskTypes.isError.value && !taskTypes.data.value"
    :members="members.data.value"
    :members-loading="members.isLoading.value"
    :members-error="members.isError.value && !members.data.value"
    @update:open="emit('update:open', $event)"
    @retry-labels="labels.refetch()"
    @retry-task-types="taskTypes.refetch()"
    @retry-members="members.refetch()"
    @created="onCreated"
  />
</template>
