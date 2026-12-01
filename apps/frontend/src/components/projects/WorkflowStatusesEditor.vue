<script setup lang="ts">
import { useQuery, useQueryClient } from '@tanstack/vue-query';
import { PhArrowDown, PhArrowUp, PhPlus, PhTrash } from '@phosphor-icons/vue';
import { computed, ref, watch } from 'vue';

import { Button, Checkbox, ConfirmDialog, Input } from '@koyori-app/ui-vue';
import type { components } from '@/generated/api';
import { apiClient } from '@/lib/api-vue-query';

type ProjectStatus = components['schemas']['ProjectStatusResponse'];

const STATUSES_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/statuses' as const;
const STATUS_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/statuses/{id}' as const;
const REORDER_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/statuses/reorder' as const;

const props = defineProps<{
  tenantId: string;
  projectId: string;
}>();

const queryClient = useQueryClient();
const operationError = ref<string | null>(null);
const operationInFlight = ref(false);
const newName = ref('');
const newColor = ref('#64748b');
const deleteTarget = ref<ProjectStatus | null>(null);
const drafts = ref<Record<string, { name: string; color: string }>>({});

const pathParams = computed(() => ({ tenant_id: props.tenantId, project_id: props.projectId }));
const statusesQuery = useQuery(
  computed(() => ({
    ...apiClient.queryOptions('get', STATUSES_PATH, { params: { path: pathParams.value } }),
    retry: false,
  })),
);

const createMutation = apiClient.useMutation('post', STATUSES_PATH);
const updateMutation = apiClient.useMutation('put', STATUS_PATH);
const deleteMutation = apiClient.useMutation('delete', STATUS_PATH);
const reorderMutation = apiClient.useMutation('put', REORDER_PATH);

const statuses = computed<ProjectStatus[]>(() => statusesQuery.data.value ?? []);
const isMutating = computed(
  () =>
    operationInFlight.value ||
    createMutation.isPending.value ||
    updateMutation.isPending.value ||
    deleteMutation.isPending.value ||
    reorderMutation.isPending.value,
);

watch(
  statuses,
  (items) => {
    drafts.value = Object.fromEntries(
      items.map((status) => [status.id, { name: status.name, color: status.color }]),
    );
  },
  { immediate: true },
);

async function refresh() {
  await queryClient.invalidateQueries({ queryKey: ['get', STATUSES_PATH] });
}

async function run(message: string, action: () => Promise<unknown>) {
  operationError.value = null;
  operationInFlight.value = true;
  try {
    await action();
  } catch {
    operationError.value = message;
  } finally {
    try {
      await refresh();
    } catch {
      operationError.value ??= message;
    }
    operationInFlight.value = false;
  }
}

function statusNameError(name: string) {
  const length = Array.from(name).length;
  return length < 1 || length > 100 ? 'ステータス名は1〜100文字で入力してください' : null;
}

async function createStatus() {
  const name = newName.value.trim();
  const nameError = statusNameError(name);
  if (nameError) {
    operationError.value = nameError;
    return;
  }
  await run('ステータスを追加できませんでした', async () => {
    await createMutation.mutateAsync({
      params: { path: pathParams.value },
      body: {
        name,
        color: newColor.value,
        position: statuses.value.length,
        is_default: statuses.value.length === 0,
        is_done_state: statuses.value.length === 0,
      },
    });
    newName.value = '';
  });
}

async function saveStatus(status: ProjectStatus) {
  const draft = drafts.value[status.id];
  const name = draft?.name.trim() ?? '';
  const nameError = statusNameError(name);
  if (nameError) {
    operationError.value = nameError;
    return;
  }
  await run('ステータスを更新できませんでした', () =>
    updateMutation.mutateAsync({
      params: { path: { ...pathParams.value, id: status.id } },
      body: { name, color: draft?.color ?? status.color },
    }),
  );
}

const doneStatuses = computed(() => statuses.value.filter((status) => status.is_done_state));

/** 「完了にする」操作の移動先。印が無いときはバックエンドと同じく最初の完了へ倒す。 */
const defaultDoneId = computed(
  () =>
    (doneStatuses.value.find((status) => status.is_default_done) ?? doneStatuses.value[0])?.id ??
    null,
);

async function setUniqueFlag(status: ProjectStatus, flag: 'is_default' | 'is_default_done') {
  const alreadySet = flag === 'is_default' ? status.is_default : defaultDoneId.value === status.id;
  if (alreadySet) {
    operationError.value =
      flag === 'is_default'
        ? 'Default は常に1つ必要です。別のステータスを選んでください'
        : '既定の完了は常に1つ必要です。別のステータスを選んでください';
    return;
  }

  await run('ステータスの種別を変更できませんでした', async () => {
    // Backend atomically clears the previous unique flag and sets this status.
    await updateMutation.mutateAsync({
      params: { path: { ...pathParams.value, id: status.id } },
      body: { [flag]: true },
    });
  });
}

async function toggleInProgressState(status: ProjectStatus) {
  await run('作業中を変更できませんでした', () =>
    updateMutation.mutateAsync({
      params: { path: { ...pathParams.value, id: status.id } },
      body: {
        is_in_progress_state: !status.is_in_progress_state,
        ...(!status.is_in_progress_state ? { is_review_state: false } : {}),
      },
    }),
  );
}

async function toggleReviewState(status: ProjectStatus) {
  await run('レビュー待ちを変更できませんでした', () =>
    updateMutation.mutateAsync({
      params: { path: { ...pathParams.value, id: status.id } },
      body: {
        is_review_state: !status.is_review_state,
        ...(!status.is_review_state ? { is_in_progress_state: false } : {}),
      },
    }),
  );
}

/** 完了ステータスは複数持てる。ただし 0 個にはできない。 */
async function toggleDoneState(status: ProjectStatus) {
  if (status.is_done_state && doneStatuses.value.length <= 1) {
    operationError.value = '完了ステータスは1つ以上必要です';
    return;
  }

  await run('ステータスの種別を変更できませんでした', async () => {
    await updateMutation.mutateAsync({
      params: { path: { ...pathParams.value, id: status.id } },
      body: {
        is_done_state: !status.is_done_state,
        ...(!status.is_done_state ? { is_review_state: false, is_in_progress_state: false } : {}),
      },
    });
  });
}

function deleteBlockReason(status: ProjectStatus) {
  if (statuses.value.length <= 1) return '最後のステータスは削除できません';
  if (status.is_default) return 'Default のステータスは削除できません';
  if (status.is_done_state && doneStatuses.value.length <= 1) {
    return '唯一の Done state は削除できません';
  }
  return null;
}

function requestDelete(status: ProjectStatus) {
  const reason = deleteBlockReason(status);
  if (reason) {
    operationError.value = reason;
    return;
  }
  operationError.value = null;
  deleteTarget.value = status;
}

async function confirmDelete() {
  const target = deleteTarget.value;
  // ConfirmDialog の確定ボタンは無効にできないので、二重送信はここで止める
  if (!target || isMutating.value) return;
  const migrationTarget = statuses.value.find((status) => status.is_default);
  await run('ステータスを削除できませんでした', () =>
    deleteMutation.mutateAsync({
      params: {
        path: { ...pathParams.value, id: target.id },
        query: { migrate_to_status_id: migrationTarget?.id },
      },
    }),
  );
  if (!operationError.value) deleteTarget.value = null;
}

function closeDeleteDialog() {
  if (isMutating.value) return;
  deleteTarget.value = null;
}

async function moveStatus(index: number, offset: -1 | 1) {
  const reordered = [...statuses.value];
  const target = index + offset;
  if (target < 0 || target >= reordered.length) return;
  [reordered[index], reordered[target]] = [reordered[target]!, reordered[index]!];
  await run('並び順を変更できませんでした', () =>
    reorderMutation.mutateAsync({
      params: { path: pathParams.value },
      body: { ids: reordered.map((status) => status.id) },
    }),
  );
}
</script>

<template>
  <section aria-labelledby="workflow-statuses-heading">
    <div class="mb-5 border-b pb-4">
      <h2 id="workflow-statuses-heading" class="text-xl font-semibold">ワークフローステータス</h2>
      <p class="text-sm text-muted-foreground">
        作業中を指定すると、ドラフトPRの作成時に実装対象のタスクを自動で移します。
      </p>
      <p class="text-sm text-muted-foreground">
        レビュー待ちを指定すると、PR
        のドラフト解除・非ドラフトでの作成時に実装対象のタスクを自動で移します。指定は1つまでで、外すと自動移動を停止します。
      </p>
      <p class="mt-1 text-sm text-muted-foreground">
        タスクの進行段階、色、既定値、完了状態を管理します。完了状態は複数のステータスに付けられ、「完了にする」操作では「既定の完了」に印を付けたものへ移ります。
      </p>
    </div>

    <div
      v-if="statusesQuery.isLoading.value"
      role="status"
      class="py-12 text-center text-sm text-muted-foreground"
    >
      ステータスを読み込み中…
    </div>
    <div
      v-else-if="statusesQuery.isError.value"
      role="alert"
      class="rounded-md border border-destructive/30 bg-destructive/10 p-4 text-sm text-destructive"
    >
      ステータスを読み込めませんでした
      <Button
        type="button"
        variant="tertiary"
        class="ml-3"
        label="再試行"
        @click="statusesQuery.refetch()"
      />
    </div>
    <div v-else>
      <p
        v-if="operationError"
        role="alert"
        class="mb-4 rounded-md bg-destructive/10 p-3 text-sm text-destructive"
      >
        {{ operationError }}
      </p>

      <div
        v-if="statuses.length === 0"
        class="mb-4 rounded-lg border border-dashed p-8 text-center text-sm text-muted-foreground"
      >
        ステータスがありません。最初のステータスを追加してください。
      </div>

      <ul v-else aria-label="ステータス一覧" class="mb-4 space-y-2">
        <li v-for="(status, index) in statuses" :key="status.id" class="rounded-lg border p-3">
          <div class="flex flex-col gap-3 sm:flex-row sm:items-center">
            <!-- 名前欄を潰さず、右の Checkbox 群を折り返させるため min-w-0 を付けない -->
            <div class="flex flex-1 items-center gap-2">
              <!-- 色は koyori に無いので素の input -->
              <input
                :aria-label="`${status.name}の色`"
                type="color"
                class="h-9 w-12 shrink-0 cursor-pointer rounded-md border border-input bg-transparent p-1"
                :value="drafts[status.id]?.color ?? status.color"
                @input="
                  (event) => {
                    if (drafts[status.id])
                      drafts[status.id]!.color = (event.target as HTMLInputElement).value;
                  }
                "
              />
              <Input
                :aria-label="`${status.name}の名前`"
                :value="drafts[status.id]?.name ?? status.name"
                :on-value-change="
                  (value: string) => {
                    if (drafts[status.id]) drafts[status.id]!.name = value;
                  }
                "
              />
              <Button
                type="button"
                variant="tertiary"
                :disabled="isMutating"
                :ariaLabel="`${status.name}を保存`"
                label="保存"
                @click="saveStatus(status)"
              />
            </div>

            <div class="flex flex-wrap items-center gap-3">
              <Checkbox
                label="Default"
                :checked="status.is_default"
                :disabled="isMutating"
                :on-checked-change="() => setUniqueFlag(status, 'is_default')"
              />
              <Checkbox
                label="Done state"
                :checked="status.is_done_state"
                :disabled="isMutating"
                :on-checked-change="() => toggleDoneState(status)"
              />
              <Checkbox
                v-if="!status.is_done_state"
                label="作業中"
                :checked="status.is_in_progress_state"
                :disabled="isMutating"
                :on-checked-change="() => toggleInProgressState(status)"
              />
              <Checkbox
                v-if="!status.is_done_state"
                label="レビュー待ち"
                :checked="status.is_review_state"
                :disabled="isMutating"
                :on-checked-change="() => toggleReviewState(status)"
              />
              <Checkbox
                v-if="status.is_done_state"
                label="既定の完了"
                :checked="defaultDoneId === status.id"
                :disabled="isMutating"
                :on-checked-change="() => setUniqueFlag(status, 'is_default_done')"
              />
              <div class="flex">
                <Button
                  type="button"
                  variant="ghost"
                  :disabled="index === 0 || isMutating"
                  :ariaLabel="`${status.name}を上へ`"
                  @click="moveStatus(Number(index), -1)"
                >
                  <template #icon><PhArrowUp class="size-4" /></template>
                </Button>
                <Button
                  type="button"
                  variant="ghost"
                  :disabled="index === statuses.length - 1 || isMutating"
                  :ariaLabel="`${status.name}を下へ`"
                  @click="moveStatus(Number(index), 1)"
                >
                  <template #icon><PhArrowDown class="size-4" /></template>
                </Button>
                <Button
                  type="button"
                  variant="ghost"
                  class="enabled:text-(--koyori-color-danger)"
                  :disabled="isMutating"
                  :ariaLabel="`${status.name}を削除`"
                  @click="requestDelete(status)"
                >
                  <template #icon><PhTrash class="size-4" /></template>
                </Button>
              </div>
            </div>
          </div>
        </li>
      </ul>

      <form class="rounded-lg border border-dashed p-3" @submit.prevent="createStatus">
        <p class="mb-2 text-sm font-medium">ステータスを追加</p>
        <div class="flex flex-col gap-2 sm:flex-row">
          <input
            v-model="newColor"
            aria-label="新しいステータスの色"
            type="color"
            class="h-9 w-12 shrink-0 cursor-pointer rounded-md border border-input bg-transparent p-1"
          />
          <Input
            aria-label="新しいステータス名"
            placeholder="例: レビュー中"
            :value="newName"
            :on-value-change="(v: string) => (newName = v)"
          />
          <Button type="submit" :disabled="isMutating" label="追加">
            <template #icon><PhPlus class="size-4" /></template>
          </Button>
        </div>
      </form>
    </div>
  </section>

  <ConfirmDialog
    :open="!!deleteTarget"
    title="ステータスを削除しますか？"
    :message="`「${deleteTarget?.name}」を削除します。この操作は取り消せません。`"
    confirm-label="削除する"
    destructive
    :on-confirm="confirmDelete"
    :on-cancel="closeDeleteDialog"
  />
</template>
