<script setup lang="ts">
import LoadErrorState from '@/components/LoadErrorState.vue';
import GlowLight from '@/components/GlowLight.vue';
import TaskListSkeleton from '@/components/tasks/TaskListSkeleton.vue';
import TaskStatusIcon from '@/components/tasks/TaskStatusIcon.vue';
import TaskIdCopyButton from '@/components/tasks/TaskIdCopyButton.vue';
import { LazyTaskDetailOverlay as TaskDetailOverlay } from '@/components/lazy-components';
import { popOverlayParent, pushOverlayParent } from '@/components/tasks/overlay-parent-stack';
import { computed, ref, watch } from 'vue';
import { useMediaQuery } from '@vueuse/core';
import { keepPreviousData, useQuery } from '@tanstack/vue-query';
import { navigate } from 'vike/client/router';
import { usePageContext } from 'vike-vue/usePageContext';

import { Button, Spinner } from '@koyori-app/ui-vue';
import { PhCalendarBlank } from '@phosphor-icons/vue';
import { useResolvedTenantId } from '@/composables/useResolvedTenantId';
import type { components } from '@/generated/api';
import type { TaskRefLink } from '@/components/tasks/TaskDetailPane.vue';
import { fetchClient } from '@/lib/api-vue-query';
import {
  MY_TASKS_FETCH_LIMIT,
  MY_TASKS_PAGE_LIMIT,
  applyMyTasksUrlState,
  myTasksEmptyMessage,
  parseMyTasksUrlState,
  type MyTasksTab,
} from '@/lib/my-tasks-url-state';
import {
  PRIORITY_CONFIG,
  formatDeadline,
  taskDetailHref,
  taskSeqKey,
  type ApiPriority,
} from '@/lib/task-display';
import { MY_TASKS_PATH } from '@/lib/task-query';

type MyTaskItem = components['schemas']['MyTaskItem'];
type TaskResponse = components['schemas']['TaskResponse'];

const timezone = Intl.DateTimeFormat().resolvedOptions().timeZone;

const pageContext = usePageContext();
const tenantDisplayId = computed(() => String(pageContext.routeParams.tenant ?? ''));
const {
  tenantId,
  isTenantNotFound,
  isResolving: isTenantResolving,
  isError: isTenantResolveError,
  tenantsQuery,
} = useResolvedTenantId(tenantDisplayId);

const tabs: { key: MyTasksTab; label: string }[] = [
  { key: 'today', label: '今日' },
  { key: 'week', label: '今週' },
  { key: 'no_due_date', label: '期限なし' },
  { key: 'overdue', label: '期限超過' },
  { key: 'all', label: 'すべて' },
];

// タブと読み込んだ件数は URL（`?tab=`・`?shown=`）に持ち、タスクを開いて戻っても同じ画面に戻す
const urlState = computed(() => parseMyTasksUrlState(pageContext.urlParsed?.search));
const activeFilter = ref<MyTasksTab>(urlState.value.tab);
// 表示中の件数。常に先頭からその件数を取るので、オーバーレイで変更・削除された後の
// invalidate でも表示中の一覧が全部取り直される（URL から復元するときも 1 回で取る）
const limit = ref(urlState.value.shown);
const loadedTasks = ref<MyTaskItem[]>([]);
const taskTotal = ref(0);

// ---- 詳細のオーバーレイ ----
// タスク一覧と同じく、広い画面ではページに重ねて開き、狭い画面は詳細ページへ遷移させる。
// 選択は URL の ?selected= と同形の seq key（例: "ENG-42"）で持つ。
const selectedTaskId = ref<string | null>(urlState.value.selected);
const selectedProjectKey = computed(() => selectedTaskId.value?.replace(/-\d+$/, '') ?? '');
const overlayParentStack = ref<string[]>([]);
const canInline = useMediaQuery('(min-width: 1024px)');
const overlayTaskSeqKey = computed(() => (canInline.value ? selectedTaskId.value : null));
// 閉じても最後に開いたタスクを持ち続け、open だけを false にしてフォーカスを戻す（タスク一覧と同じ）
const overlayRenderedTaskSeqKey = ref<string | null>(null);
watch(
  overlayTaskSeqKey,
  (seqKey) => {
    if (seqKey) overlayRenderedTaskSeqKey.value = seqKey;
  },
  { immediate: true },
);

function myTasksQueryKey(resolvedTenantId: string, filter: MyTasksTab, queryLimit: number) {
  return [
    'get',
    MY_TASKS_PATH,
    {
      params: {
        path: { tenant_id: resolvedTenantId },
        query: { filter, timezone, limit: queryLimit, offset: 0 },
      },
    },
  ] as const;
}

const tasksQuery = useQuery({
  queryKey: computed(() => myTasksQueryKey(tenantId.value!, activeFilter.value, limit.value)),
  queryFn: async ({ queryKey, signal }) => {
    const { path, query } = queryKey[2].params;
    const tasks: MyTaskItem[] = [];
    let total = 0;
    // API の 1 回の limit は MY_TASKS_FETCH_LIMIT まで。表示中の件数がそれを超えたら続きを分けて取る
    while (tasks.length < query.limit) {
      const chunkLimit = Math.min(MY_TASKS_FETCH_LIMIT, query.limit - tasks.length);
      const { data, error } = await fetchClient.GET(MY_TASKS_PATH, {
        params: { path, query: { ...query, limit: chunkLimit, offset: tasks.length } },
        signal,
      });
      if (error) throw error;
      const page = data?.tasks ?? [];
      tasks.push(...page);
      total = data?.total ?? total;
      if (page.length < chunkLimit) break;
    }
    return { tasks, total };
  },
  enabled: computed(() => !!tenantId.value),
  placeholderData: (previousData, previousQuery) => {
    const previousTenantId = previousQuery?.queryKey[2]?.params.path.tenant_id;
    if (previousTenantId === tenantId.value) return keepPreviousData(previousData);
    return undefined;
  },
});

watch(
  activeFilter,
  () => {
    limit.value = MY_TASKS_PAGE_LIMIT;
  },
  { flush: 'sync' },
);

watch(tenantId, (_next, prev) => {
  // 初回の解決（null → ID。テナント一覧がキャッシュに無いとき）では、URL から読んだ件数を保つ。
  // 戻すと再読み込みや共有リンクで `?shown=` が 50 件に戻り、URL からも消える
  if (!prev) return;
  limit.value = MY_TASKS_PAGE_LIMIT;
  loadedTasks.value = [];
  taskTotal.value = 0;
});

watch(
  () => tasksQuery.data.value,
  (data) => {
    if (!data || tasksQuery.isPlaceholderData.value) return;
    loadedTasks.value = data.tasks;
    taskTotal.value = data.total;
  },
  { immediate: true },
);

// 履歴は積まず、今の項目を書き換える（タスク一覧・カレンダーと同じ）
watch([activeFilter, limit, selectedTaskId], () => {
  if (typeof window === 'undefined') return;
  const url = applyMyTasksUrlState(new URL(window.location.href), {
    tab: activeFilter.value,
    shown: limit.value,
    selected: selectedTaskId.value,
  });
  window.history.replaceState(window.history.state, '', url);
});

// 同じページへのクライアント遷移（`?tab=week` を見ている間にサイドバーの My Tasks を押す等）は
// ページが作り直されないので、URL の変化に追従する。今の状態と同じなら何もしない
watch(urlState, (next) => {
  const shown = limit.value;
  if (next.selected !== selectedTaskId.value) {
    overlayParentStack.value = [];
    selectedTaskId.value = next.selected;
  }
  if (next.tab === activeFilter.value && next.shown === shown) return;
  activeFilter.value = next.tab;
  limit.value = next.shown;
});

const allTasks = computed(() => loadedTasks.value);
/** 光は出し続けない。読み込み中と空の間だけ出し、一覧が出た瞬間に 1 度だけ光らせる */
const glowState = computed(() =>
  isTenantResolving.value || tasksQuery.isLoading.value
    ? 'loading'
    : !tasksQuery.isError.value && !isTenantResolveError.value && !allTasks.value.length
      ? 'empty'
      : 'idle',
);
const hasMoreTasks = computed(() => allTasks.value.length < taskTotal.value);

function loadMore() {
  if (tasksQuery.isFetching.value || !hasMoreTasks.value) return;
  // 復元で 100 件を 1 回で取った後も、表示中の件数に 1 回分を足して先頭から取り直す
  limit.value += MY_TASKS_PAGE_LIMIT;
}

const groupedTasks = computed(() => {
  const personal = allTasks.value.filter((t) => t.project.is_personal);
  const byProject = new Map<string, MyTaskItem[]>();
  for (const task of allTasks.value.filter((t) => !t.project.is_personal)) {
    const key = task.project.id;
    if (!byProject.has(key)) byProject.set(key, []);
    byProject.get(key)!.push(task);
  }
  return { personal, byProject };
});

/** まとまりの並び。個人 Inbox を先に、あとはプロジェクトごとに名前を付ける */
const taskGroups = computed(() => [
  ...(groupedTasks.value.personal.length
    ? [{ key: 'personal', name: '個人 Inbox', tasks: groupedTasks.value.personal }]
    : []),
  ...[...groupedTasks.value.byProject].map(([id, tasks]) => ({
    key: id,
    name: tasks[0]?.project.name ?? '',
    tasks,
  })),
]);

function navigateToTask(task: MyTaskItem, event: MouseEvent) {
  if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey)
    return;
  // Vike のルーターは document でクリックを拾って遷移させるので、stop で止めてから自分で開く
  event.preventDefault();
  if (!canInline.value) {
    void navigate(taskDetailHref(tenantDisplayId.value, task.project.key, task.seq_id));
    return;
  }
  overlayParentStack.value = [];
  selectedTaskId.value = taskSeqKey(task.project.key, task.seq_id);
}

/** オーバーレイの中から子タスクを開く。戻れるように今のタスクを積む */
function openTaskFromOverlay(task: TaskResponse) {
  openInOverlay(taskSeqKey(selectedProjectKey.value, task.seq_id));
}

/** オーバーレイの中の説明の KEY-N。別プロジェクトのタスクは詳細ページへ送る */
function openTaskRefFromOverlay(ref: TaskRefLink) {
  if (ref.projectKey !== selectedProjectKey.value) return void navigate(ref.href);
  openInOverlay(ref.seqKey);
}

function openInOverlay(next: string) {
  overlayParentStack.value = pushOverlayParent(
    overlayParentStack.value,
    selectedTaskId.value,
    next,
  );
  selectedTaskId.value = next;
}

/** Esc・外側クリック・× で閉じる。子から開いていたら親へ 1 段戻る */
function onOverlayOpenChange(open: boolean) {
  if (open) return;
  const { stack, next } = popOverlayParent(overlayParentStack.value);
  overlayParentStack.value = stack;
  selectedTaskId.value = next;
}

/** 優先度の見た目。知らない値（古いデータ・見本）は null にし、欄には値をそのまま出す */
function priorityOf(task: MyTaskItem) {
  return Object.hasOwn(PRIORITY_CONFIG, task.priority)
    ? PRIORITY_CONFIG[task.priority as ApiPriority]
    : null;
}

/** 完了したタスクは期限を過ぎていても超過にしない。期限が無ければ null */
function deadlineOf(task: MyTaskItem) {
  return formatDeadline(task.soft_deadline ?? task.hard_deadline, {
    done: task.status.is_done_state,
  });
}

function retryFailed() {
  if (isTenantResolveError.value) void tenantsQuery.refetch();
  if (tasksQuery.isError.value) void tasksQuery.refetch();
}
</script>

<template>
  <div class="relative isolate flex flex-1 flex-col">
    <!-- 光は本文の面いっぱいに出す。親の余白（p-4）の分だけ外へ広げ、左右と下端を面の端まで届かせる -->
    <div class="pointer-events-none absolute -inset-x-4 top-0 -bottom-4">
      <GlowLight :state="glowState" flare-on-mount />
    </div>
    <div class="mx-auto flex w-full max-w-5xl flex-col gap-6">
      <div>
        <h1 class="text-2xl font-normal">My Tasks</h1>
      </div>

      <div class="flex flex-wrap gap-2">
        <button
          v-for="tab in tabs"
          :key="tab.key"
          type="button"
          class="inline-flex h-8 items-center rounded-full px-3.5 text-sm transition-colors focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-foreground motion-reduce:transition-none"
          :class="
            activeFilter === tab.key
              ? 'bg-soft font-semibold text-foreground'
              : 'bg-fill font-medium text-foreground hover:bg-accent'
          "
          :aria-pressed="activeFilter === tab.key"
          @click="activeFilter = tab.key"
        >
          {{ tab.label }}
        </button>
      </div>

      <TaskListSkeleton v-if="isTenantResolving || tasksQuery.isLoading.value" />

      <LoadErrorState
        v-else-if="isTenantResolveError || tasksQuery.isError.value"
        message="タスクの読み込みに失敗しました"
        @retry="retryFailed"
      />

      <p v-else-if="isTenantNotFound" class="py-8 text-center text-sm text-muted-foreground">
        テナントが見つかりません
      </p>

      <template v-else>
        <p class="text-xs text-muted-foreground" aria-live="polite">{{ taskTotal }}件</p>

        <!-- まとまりと行はタスク一覧（TaskGroupedList / TaskGroupedRow）と同じ面と並びにする -->
        <section
          v-for="group in taskGroups"
          :key="group.key"
          class="mb-3 rounded-[20px] bg-background px-2 py-1 last:mb-0"
        >
          <h2 class="flex h-8 items-center gap-2 px-2 text-sm font-semibold">
            {{ group.name }}
            <span class="text-xs font-normal tabular-nums text-muted-foreground">{{
              group.tasks.length
            }}</span>
          </h2>
          <div>
            <div
              v-for="task in group.tasks"
              :key="task.id"
              class="rounded-xl transition-colors hover:bg-accent motion-reduce:transition-none"
            >
              <div class="flex min-w-0 items-start gap-2 py-1 pr-2 pl-2">
                <span
                  class="mt-1.5 grid size-6 shrink-0 place-items-center"
                  :title="task.status.name"
                >
                  <TaskStatusIcon
                    :status="task.status"
                    :fill="{ kind: task.status.is_done_state ? 'done' : 'empty', fraction: 0 }"
                    :size="20"
                  />
                  <span class="sr-only">{{ task.status.name }}</span>
                </span>
                <div class="relative min-w-0 flex-1 py-2">
                  <a
                    :href="taskDetailHref(tenantDisplayId, task.project.key, task.seq_id)"
                    class="block max-w-full text-left text-sm font-medium break-words hover:underline"
                    @click.stop="navigateToTask(task, $event)"
                  >
                    {{ task.title }}
                  </a>
                  <div
                    class="mt-1 flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground"
                  >
                    <TaskIdCopyButton :project-key="task.project.key" :seq-id="task.seq_id" />
                    <span v-if="task.project.is_personal" class="font-mono">{{
                      task.project.key
                    }}</span>
                    <span v-else>{{ task.project.name }}</span>
                  </div>
                </div>
                <!-- 期限と優先度はタスク一覧と同じく行の右に置く -->
                <div
                  class="flex shrink-0 items-center gap-3 self-center text-xs text-muted-foreground"
                >
                  <!-- 欄は固定幅にして、行をまたいで位置を揃える -->
                  <span
                    class="inline-flex w-24 shrink-0 items-center gap-1"
                    :class="
                      deadlineOf(task)?.overdue ? 'text-destructive' : 'text-muted-foreground'
                    "
                    data-testid="task-deadline"
                  >
                    <template v-if="deadlineOf(task)">
                      <PhCalendarBlank class="size-3.5 shrink-0" aria-hidden="true" />
                      <span class="sr-only">期限</span>
                      <span class="truncate">{{ deadlineOf(task)!.label }}</span>
                    </template>
                    <template v-else>—</template>
                  </span>
                  <span
                    class="inline-flex w-16 shrink-0 items-center gap-1 text-(--koyori-color-text-secondary)"
                    data-testid="task-priority"
                  >
                    <component
                      :is="priorityOf(task)!.icon"
                      v-if="priorityOf(task)"
                      class="size-3.5 shrink-0"
                      :style="{ color: priorityOf(task)!.color }"
                      aria-hidden="true"
                    />
                    <span class="sr-only">優先度</span>
                    <span class="truncate">{{ priorityOf(task)?.label ?? task.priority }}</span>
                  </span>
                </div>
              </div>
            </div>
          </div>
        </section>

        <p
          v-if="!allTasks.length"
          class="pt-18 text-center text-[36px] leading-[1.3] font-normal text-balance"
        >
          {{ myTasksEmptyMessage(activeFilter) }}
        </p>

        <div v-if="hasMoreTasks" class="flex justify-center pt-2">
          <Button
            variant="tertiary"
            :disabled="tasksQuery.isFetching.value"
            :label="tasksQuery.isFetching.value ? '読み込み中…' : 'もっと見る'"
            @click="loadMore"
          >
            <template #icon><Spinner v-if="tasksQuery.isFetching.value" hide-label /></template>
          </Button>
        </div>
      </template>
    </div>

    <!-- 詳細はタスク一覧と同じくページに重ねて出す -->
    <TaskDetailOverlay
      v-if="overlayRenderedTaskSeqKey"
      :key="overlayRenderedTaskSeqKey"
      :open="!!overlayTaskSeqKey"
      :tenant-display-id="tenantDisplayId"
      :project-key="selectedProjectKey"
      :task-id="overlayRenderedTaskSeqKey"
      @open-task="openTaskFromOverlay"
      @open-task-ref="openTaskRefFromOverlay"
      @update:open="onOverlayOpenChange"
    />
  </div>
</template>
