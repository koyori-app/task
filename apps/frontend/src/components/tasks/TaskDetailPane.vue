<script setup lang="ts">
import { Paperclip, X } from '@lucide/vue';
import { computed, nextTick, ref, useTemplateRef, watch } from 'vue';

import TaskActivityFilter from '@/components/tasks/TaskActivityFilter.vue';
import TaskAttachments from '@/components/tasks/TaskAttachments.vue';
import TaskComments from '@/components/tasks/TaskComments.vue';
import TaskDescriptionHistoryButton from '@/components/tasks/TaskDescriptionHistoryButton.vue';
import TaskDetailHub from '@/components/tasks/TaskDetailHub.vue';
import TaskForgeSection from '@/components/tasks/TaskForgeSection.vue';
import TaskImplementationPullRequests from '@/components/tasks/TaskImplementationPullRequests.vue';
import TaskSimilarRows from '@/components/tasks/TaskSimilarRows.vue';
import TaskBlockingPanel from '@/components/tasks/TaskBlockingPanel.vue';
import TaskSubtaskPanel from '@/components/tasks/TaskSubtaskPanel.vue';
import { Alert, Button } from '@koyori-app/ui-vue';
import type { ActivityFilter, ActivityLookups } from '@/lib/activity-timeline';
import { useAssignableUsersQuery } from '@/lib/api-vue-query';
import { useTaskCompletion } from '@/composables/useTaskCompletion';
import { useTaskRowMutations } from '@/composables/useTaskRowMutations';
import { useTaskActivities } from '@/composables/useTaskActivities';
import { useReactions } from '@/composables/useReactions';
import { useTaskComments } from '@/composables/useTaskComments';
import { useRenderedDescription } from '@/composables/useRenderedDescription';
import { useTaskDetail } from '@/composables/useTaskDetail';
import { useSimilarTasks } from '@/composables/useSimilarTasks';
import { useMeQuery } from '@/lib/api-vue-query';
import { userProfileHref } from '@/lib/task-display';
import type { components } from '@/generated/api';

type TaskResponse = components['schemas']['TaskResponse'];
/** 説明の KEY-N リンク（remark-kfm-task-ref）が指すタスク */
export type TaskRefLink = { projectKey: string; seqKey: string; href: string };

const props = defineProps<{
  /** ルートの tenant セグメント（表示ID） */
  tenantDisplayId: string;
  /** プロジェクトの key */
  projectKey: string;
  /** タスク識別子（URL と同じ seq key 形式。例: "ENG-42"） */
  taskId: string;
  /** 正の値で、読み込み後にブロック関係の欄へ送る。値を進めるたびに送り直す */
  focusBlockingNonce?: number;
}>();

const profileHref = (userId: string) => userProfileHref(props.tenantDisplayId, userId);
const paneRoot = ref<HTMLElement | null>(null);

const emit = defineEmits<{
  close: [];
  'open-task': [task: TaskResponse];
  'open-task-ref': [ref: TaskRefLink];
}>();

/**
 * 説明の KEY-N（v-html の素のリンク）を、ページ遷移させず器の側で開かせる。
 * 修飾キー付き・中クリック（新しいタブ）はブラウザの既定に任せる。
 */
function onTaskRefClick(event: MouseEvent) {
  if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey)
    return;
  const href = (event.target as Element | null)?.closest?.('a.kfm-task-ref')?.getAttribute('href');
  // href は /{tenant}/projects/{KEY}/tasks/{KEY-N}
  const [, tenant, projects, projectKey, tasks, seqKey] = href?.split('/') ?? [];
  if (!href || tenant !== props.tenantDisplayId || projects !== 'projects' || tasks !== 'tasks')
    return;
  if (!projectKey || !seqKey) return;
  // vike は document の click でリンクを横取りし defaultPrevented を見ないので、伝播も止める
  event.preventDefault();
  event.stopPropagation();
  emit('open-task-ref', { projectKey, seqKey, href });
}

const deleteDialogRef = ref<HTMLDialogElement | null>(null);
/** 確認を開いている間は、削除の失敗を確認の中だけに出す */
const deleteDialogOpen = ref(false);
// 開いたまま詳細の描画が替わると、dialog は close を発火せずに消える
watch(deleteDialogRef, (dialog) => {
  if (!dialog) deleteDialogOpen.value = false;
});

function closeDeleteDialog() {
  deleteDialogRef.value?.close();
}
// 開いたまま移ると確認の対象が移った先のタスクに替わり、別のタスクを消してしまう
// taskId は別のテナントに同じ値がありうるので 3 つで見る
watch([() => props.tenantDisplayId, () => props.projectKey, () => props.taskId], closeDeleteDialog);

const {
  tenantId,
  projectId,
  isTenantAdmin,
  displayTask,
  statuses,
  projectLabels,
  projectLabelsLoading,
  projectLabelsError,
  selectedStatusId,
  statusUpdating,
  statusError,
  priorityUpdating,
  priorityError,
  projectTaskTypes,
  taskTypeUpdating,
  taskTypeError,
  labelsUpdating,
  labelsError,
  parentUpdating,
  parentError,
  fieldUpdating,
  fieldErrors,
  savedField,
  isLoading,
  isNotFound,
  isError,
  onStatusChange,
  onPriorityChange,
  onTaskTypeChange,
  onSaveTitle,
  onSaveDescription,
  onSaveProgressPct,
  onSavePlannedStartOn,
  onSaveSoftDeadline,
  onSaveHardDeadline,
  onSaveLabels,
  onChangeParent,
  deleteError,
  dismissDeleteError,
  deletePending,
  confirmDelete,
  saveFailures,
  dismissSaveFailure,
  canManageVisibility,
  visibilityPending,
  visibilityError,
  dismissVisibilityError,
  setTaskVisibility,
} = useTaskDetail({
  tenantDisplayId: () => props.tenantDisplayId,
  projectKey: () => props.projectKey,
  taskId: () => props.taskId,
  // 削除成功時はペインを閉じる。一覧は useTaskDetail 側の invalidate で自動更新される。
  onAfterDelete: () => {
    closeDeleteDialog();
    emit('close');
  },
});

// 一覧のブロック関係のチップから開いたとき、読み込みを待ってブロック関係の欄へ送る
watch(
  [() => !!displayTask.value, () => props.focusBlockingNonce],
  async ([loaded, nonce]) => {
    if (!loaded || !nonce) return;
    await nextTick();
    paneRoot.value?.querySelector('[data-task-blocking]')?.scrollIntoView({ block: 'start' });
  },
  { immediate: true },
);

// アクティビティ（コメント）。詳細ページと同じ composable を使い、
// オーバーレイでも本文と同じ画面でやり取りできるようにする
const {
  threads,
  mentions,
  commentsLoading,
  commentsError,
  refetchComments,
  submitPending,
  submitError,
  replyErrors,
  commentOperations,
  dismissSubmitError,
  dismissReplyError,
  clearUpdateError,
  clearDeleteError,
  clearVisibilityError,
  submitComment,
  updateComment,
  deleteComment,
  setCommentVisibility,
} = useTaskComments({
  tenantId,
  projectId,
  taskId: computed(() => props.taskId),
});

// 履歴はコメントと別の口。片方が落ちてももう片方は読み書きできる
const {
  activities,
  activitiesLoading,
  activitiesError,
  hasMoreActivities,
  activitiesFetchingMore,
  loadMoreActivities,
  refetchActivities,
} = useTaskActivities({
  tenantId,
  projectId,
  taskId: computed(() => props.taskId),
});

// 担当者の割り当て。詳細でも一覧の行と同じ口（専用の POST/DELETE）を使う
const membersQuery = useAssignableUsersQuery(tenantId, projectId);
const members = computed(() => membersQuery.data.value ?? []);

// 列の見出しの絞り込み。スレッドの中は絞り込まないので、開いている間は出さない
const activityFilter = ref<ActivityFilter>('all');
const activityThreadId = ref<string | null>(null);
const activityLookups = computed<ActivityLookups>(() => ({
  statuses: statuses.value,
  members: members.value,
  labels: projectLabels.value,
}));

// 候補の取得状態はピッカーへ渡す（取得中・失敗を「候補 0 人」と混ぜない）
const membersState = computed(() => ({
  loading: membersQuery.isLoading.value,
  error: membersQuery.isError.value,
  onRetry: () => void membersQuery.refetch(),
}));
const rowMutations = useTaskRowMutations({ tenantId, projectId });

// サブタスクと似ているタスクの行のステータスは、一覧の行と同じ口で変える（飛行中と失敗は行に出る）
function onRowStatusChange(task: TaskResponse, statusId: string) {
  void rowMutations.setStatus(task, statusId);
}
/** 添付ファイルの欄。説明の見出しの 📎 からファイルの選択を開く */
const attachmentsRef = useTemplateRef<InstanceType<typeof TaskAttachments>>('attachments');

function onToggleAssignee(userId: string, checked: boolean) {
  const task = displayTask.value;
  if (!task) return;
  void rowMutations.toggleAssignee(task, userId, checked);
}

// 担当者の更新は行と同じ口を使うので、飛行中と失敗をこの画面にも出す
// （出さないと失敗が無表示、送信中も押せて 2 回目が無言で捨てられる）
const assigneeUpdating = computed(() => {
  const id = displayTask.value?.id;
  return !!id && rowMutations.pending.value[id] === 'assignees';
});
const assigneeError = computed(() => {
  const id = displayTask.value?.id;
  return id ? (rowMutations.errors.value[id] ?? null) : null;
});

// 完了条件（担当者ごとの完了）。切り替えと自分の分の完了・取り消し
const completion = useTaskCompletion({ tenantId, projectId });
const completionUpdating = computed(() => {
  const id = displayTask.value?.id;
  return !!id && !!completion.pending.value[id];
});
const completionError = computed(() => {
  const id = displayTask.value?.id;
  return id ? (completion.errors.value[id] ?? null) : null;
});

function onUpdateRequireAll(value: boolean) {
  const task = displayTask.value;
  if (!task) return;
  void completion.setRequireAll(task, value);
}

function onCompleteMine() {
  const task = displayTask.value;
  if (!task || !currentUserId.value) return;
  void completion.completeMine(task, currentUserId.value);
}

function onReopenMine() {
  const task = displayTask.value;
  if (!task || !currentUserId.value) return;
  void completion.reopenMine(task, currentUserId.value);
}

const meQuery = useMeQuery();
const currentUserId = computed(() => meQuery.data.value?.id ?? null);
const reactionController = useReactions({
  tenantId,
  projectId,
  taskId: () => props.taskId,
  currentUser: computed(() => {
    const me = meQuery.data.value;
    return me ? { id: me.id, name: me.username, avatar_url: me.avatar_url ?? null } : null;
  }),
});
/**
 * 説明の KFM 描画。詳細ページは server data hook が HTML を渡してくれるが、
 * このペインは選択がクライアント操作なので data hook が追従できない。描画は
 * サーバへ置いたまま（クライアントへ載せると +417.5 KB）結果だけを取る。
 *
 * 本文が変わればクエリキーも変わるので、保存後は自動で描き直しになる。
 * 取得中・失敗時は html が null のまま = Hub がプレーン表示へ倒す。
 */
const renderedDescription = useRenderedDescription(
  () => props.tenantDisplayId,
  () => displayTask.value?.id,
  () => displayTask.value?.description,
  () => displayTask.value?.mentions,
);

/** 版の原文をそのまま保存する（空の版は clear_description になる） */
function restoreDescription(body: string) {
  onSaveDescription(body || null, { preserveWhitespace: true });
}

const similarQuery = useSimilarTasks({
  tenantId,
  projectId,
  title: () => displayTask.value?.title ?? '',
  excludeTaskId: () => displayTask.value?.id,
});

function openDeleteDialog() {
  deleteDialogRef.value?.showModal();
  deleteDialogOpen.value = true;
}

/** 利用者が確認を閉じる。中に出ていた失敗は見終えたので消す（移ったときの closeDeleteDialog では消さない） */
function cancelDelete() {
  dismissDeleteError();
  closeDeleteDialog();
}

function onDeleteDialogCancel(event: Event) {
  event.preventDefault();
  if (deletePending.value) return;
  cancelDelete();
}
</script>

<template>
  <div ref="paneRoot" class="flex h-full min-h-0 flex-col" @click="onTaskRefClick">
    <!--
      横の余白はここで付けない。アクティビティ列の境界線と入力欄の帯を
      器の端まで通すため、余白は本文・列のそれぞれが持つ（TaskDetailHub）。
    -->
    <div class="flex min-h-0 flex-1 flex-col overflow-hidden">
      <TaskDetailHub
        :reaction-controller="reactionController"
        :current-user-id="currentUserId"
        :profile-href="profileHref"
        :tenant-id="tenantId"
        :mention-tenant="tenantDisplayId"
        :task="displayTask"
        :project-key="projectKey"
        :statuses="statuses"
        :project-labels="projectLabels"
        :project-labels-loading="projectLabelsLoading"
        :project-labels-error="projectLabelsError"
        :status-id="selectedStatusId"
        :status-updating="statusUpdating"
        :status-error="statusError"
        :priority-updating="priorityUpdating"
        :priority-error="priorityError"
        :project-task-types="projectTaskTypes"
        :task-type-updating="taskTypeUpdating"
        :task-type-error="taskTypeError"
        :labels-updating="labelsUpdating"
        :labels-error="labelsError"
        :field-updating="fieldUpdating"
        :field-errors="fieldErrors"
        :saved-field="savedField"
        :description-html="renderedDescription.data.value?.html ?? null"
        :description-source="renderedDescription.data.value?.source ?? null"
        :loading="isLoading"
        :not-found="isNotFound"
        :error="isError"
        @update:status-id="onStatusChange"
        @change:priority="onPriorityChange"
        @change:task_type="onTaskTypeChange"
        @save:title="onSaveTitle"
        @save:description="onSaveDescription"
        @save:progress_pct="onSaveProgressPct"
        @save:planned_start_on="onSavePlannedStartOn"
        @save:soft_deadline="onSaveSoftDeadline"
        @save:hard_deadline="onSaveHardDeadline"
        @save:label_ids="onSaveLabels"
        :members="members"
        :assignee-updating="assigneeUpdating"
        :assignee-error="assigneeError"
        :members-state="membersState"
        @toggle:assignee="onToggleAssignee"
        :completion-updating="completionUpdating"
        :completion-error="completionError"
        @update:require-all="onUpdateRequireAll"
        @complete:mine="onCompleteMine"
        @reopen:mine="onReopenMine"
        :delete-disabled="deletePending"
        @delete-request="openDeleteDialog"
      >
        <template v-if="displayTask" #main>
          <TaskSubtaskPanel
            :tenant-id="tenantId"
            :project-id="projectId"
            :task-id="taskId"
            :task-uuid="displayTask.id"
            :parent-task-id="displayTask.parent_task_id ?? null"
            :status-id="selectedStatusId"
            :status-updating="statusUpdating"
            :parent-updating="parentUpdating"
            :parent-error="parentError"
            :parent-saved="savedField === 'parent_task_id'"
            :statuses="statuses"
            :project-key="projectKey"
            :tenant-display-id="tenantDisplayId"
            :row-pending="rowMutations.pending.value"
            :row-errors="rowMutations.errors.value"
            @open="emit('open-task', $event)"
            @change-parent="onChangeParent"
            @update:status="onRowStatusChange"
          />
          <TaskBlockingPanel
            :tenant-id="tenantId"
            :project-id="projectId"
            :task-id="taskId"
            :task-uuid="displayTask.id"
            :task="displayTask"
            :statuses="statuses"
            :project-key="projectKey"
            :tenant-display-id="tenantDisplayId"
            @open="emit('open-task', $event)"
          />
          <TaskSimilarRows
            :tasks="similarQuery.data.value?.tasks ?? []"
            :statuses="statuses"
            :tenant-display-id="tenantDisplayId"
            :project-key="projectKey"
            :row-pending="rowMutations.pending.value"
            :row-errors="rowMutations.errors.value"
            @open="emit('open-task', $event)"
            @update:status="onRowStatusChange"
          />
          <TaskForgeSection
            :tenant-id="tenantId"
            :project-id="projectId"
            :task-id="taskId"
            :tenant-display-id="tenantDisplayId"
            :project-key="projectKey"
            :task-title="displayTask.title"
            :task-updated-at="displayTask.updated_at"
          />
        </template>
        <!-- 題の上の行: このタスクを実装する PR（リポジトリ欄には出さない） -->
        <template v-if="displayTask" #meta>
          <TaskImplementationPullRequests
            :tenant-id="tenantId"
            :project-id="projectId"
            :task-id="taskId"
            :tenant-display-id="tenantDisplayId"
            :project-key="projectKey"
          />
        </template>
        <template v-if="displayTask" #description-actions>
          <Button
            type="button"
            variant="ghost"
            ariaLabel="ファイルを添付"
            :disabled="attachmentsRef?.uploading"
            @click="attachmentsRef?.openPicker()"
          >
            <template #icon><Paperclip class="size-4" aria-hidden="true" /></template>
          </Button>
          <TaskDescriptionHistoryButton
            :tenant-id="tenantId"
            :project-id="projectId"
            :task-id="taskId"
            :tenant-display-id="tenantDisplayId"
            :task="displayTask"
            @restore="restoreDescription"
          />
        </template>
        <template v-if="displayTask" #attachments>
          <TaskAttachments
            ref="attachments"
            :tenant-id="tenantId"
            :project-id="projectId"
            :task-id="taskId"
            :current-user-id="currentUserId"
            :is-tenant-admin="isTenantAdmin"
            :members="members"
          />
        </template>
        <template #sidebar-actions>
          <label
            v-if="canManageVisibility"
            class="flex items-center gap-1 text-xs text-muted-foreground"
          >
            <input
              type="checkbox"
              :checked="displayTask?.members_only ?? false"
              :disabled="visibilityPending"
              aria-label="このタスクをメンバーのみにする"
              @change="setTaskVisibility(!(displayTask?.members_only ?? false))"
            />
            メンバーのみ
          </label>
          <span
            v-else-if="displayTask?.members_only"
            class="rounded border px-1 text-xs text-muted-foreground"
            >メンバーのみ</span
          >
          <TaskActivityFilter v-if="!activityThreadId" v-model="activityFilter" />
        </template>
        <template #sidebar>
          <TaskComments
            :reaction-controller="reactionController"
            :task-id="taskId"
            :tenant-id="tenantId"
            :project-id="projectId"
            :threads="threads"
            v-model:open-thread-id="activityThreadId"
            :activities="activities"
            :activities-loading="activitiesLoading"
            :activities-error="activitiesError"
            :on-retry-activities="refetchActivities"
            :has-more-activities="hasMoreActivities"
            :activities-fetching-more="activitiesFetchingMore"
            :on-load-more-activities="loadMoreActivities"
            :filter="activityFilter"
            :lookups="activityLookups"
            :mentions="mentions"
            :mention-candidates="members"
            :loading="commentsLoading"
            :list-error="commentsError"
            :on-retry="refetchComments"
            :current-user-id="currentUserId"
            :is-tenant-admin="isTenantAdmin"
            :profile-href="profileHref"
            :mention-tenant="tenantDisplayId"
            :submit-pending="submitPending"
            :submit-error="submitError"
            :reply-errors="replyErrors"
            :comment-operations="commentOperations"
            :on-submit="submitComment"
            :on-update="updateComment"
            :on-delete="deleteComment"
            :on-dismiss-submit-error="dismissSubmitError"
            :on-dismiss-reply-error="dismissReplyError"
            :on-clear-update-error="clearUpdateError"
            :on-clear-delete-error="clearDeleteError"
            :on-set-comment-visibility="setCommentVisibility"
            :on-clear-visibility-error="clearVisibilityError"
          >
          </TaskComments>
        </template>
        <template #header-actions>
          <dialog
            ref="deleteDialogRef"
            class="fixed top-1/2 left-1/2 w-[calc(100%-2rem)] max-w-md -translate-x-1/2 -translate-y-1/2 rounded-lg border border-(--koyori-color-border-raised) bg-background p-6 shadow-lg backdrop:bg-black/50 open:flex open:flex-col open:gap-4"
            aria-labelledby="delete-task-pane-dialog-title"
            @cancel="onDeleteDialogCancel"
            @close="deleteDialogOpen = false"
          >
            <h2 id="delete-task-pane-dialog-title" class="text-lg font-semibold">
              タスクを削除しますか？
            </h2>
            <p class="text-sm text-muted-foreground">
              「{{ displayTask?.title }}」を削除します。この操作は取り消せません。
            </p>
            <p v-if="deleteError" class="text-sm text-destructive">{{ deleteError }}</p>
            <div class="flex justify-end gap-2">
              <Button
                type="button"
                variant="tertiary"
                :disabled="deletePending"
                label="キャンセル"
                @click="cancelDelete"
              />
              <Button
                type="button"
                variant="danger"
                :disabled="deletePending"
                :label="deletePending ? '削除中…' : '削除する'"
                @click="confirmDelete"
              />
            </div>
          </dialog>
        </template>
        <template #notice>
          <Alert
            v-if="deleteError && !deleteDialogOpen"
            class="mx-4 lg:mx-6"
            :message="deleteError"
            dismiss-label="削除の失敗を閉じる"
            :on-dismiss="dismissDeleteError"
          />
          <Alert
            v-if="visibilityError"
            class="mx-4 lg:mx-6"
            :message="visibilityError"
            dismiss-label="表示制限の変更の失敗を閉じる"
            :on-dismiss="dismissVisibilityError"
          />
          <Alert
            v-for="failure in saveFailures"
            :key="failure.field"
            class="mx-4 lg:mx-6"
            :message="failure.message"
            dismiss-label="保存の失敗を閉じる"
            :on-dismiss="() => dismissSaveFailure(failure.field)"
          />
        </template>
      </TaskDetailHub>
    </div>
  </div>
</template>
