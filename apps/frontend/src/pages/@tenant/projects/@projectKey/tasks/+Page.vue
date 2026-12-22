<script setup lang="ts">
import {
  LazyCreateTaskDialog as CreateTaskDialog,
  LazyTaskDetailOverlay as TaskDetailOverlay,
} from '@/components/lazy-components';
import LoadErrorState from '@/components/LoadErrorState.vue';
import GlowLight from '@/components/GlowLight.vue';
import type {
  ColumnDef,
  ColumnFiltersState,
  ColumnVisibilityState,
  PaginationState,
  SortingState,
} from '@tanstack/vue-table';
import {
  FlexRender,
  columnFilteringFeature,
  columnVisibilityFeature,
  createFilteredRowModel,
  createSortedRowModel,
  filterFns,
  functionalUpdate,
  rowPaginationFeature,
  rowSelectionFeature,
  rowSortingFeature,
  sortFns,
  tableFeatures,
  useTable,
} from '@tanstack/vue-table';
import { PhRows, PhTable } from '@phosphor-icons/vue';
import { computed, h, onMounted, ref, watch, type Component } from 'vue';
import { useQuery } from '@tanstack/vue-query';
import { navigate } from 'vike/client/router';
import { usePageContext } from 'vike-vue/usePageContext';
import { useMediaQuery } from '@vueuse/core';

import {
  AvatarGroup,
  Badge,
  Button,
  Checkbox,
  DataList,
  DataListRow,
  Dropdown,
  Pagination,
  type DataListColumn,
  type DataListProps,
  type DropdownItem,
} from '@koyori-app/ui-vue';
import type { TaskRefLink } from '@/components/tasks/TaskDetailPane.vue';
import TaskListSortMenu from '@/components/tasks/TaskListSortMenu.vue';
import TaskTableTitleCell from '@/components/tasks/TaskTableTitleCell.vue';
import { usePreference } from '@/composables/useLocalSettings';
import { useResolvedProjectId } from '@/composables/useResolvedProjectId';
import { useResolvedTenantId } from '@/composables/useResolvedTenantId';
import {
  fetchClient,
  PROJECT_SETTINGS_STALE_TIME_MS,
  useAssignableUsersQuery,
} from '@/lib/api-vue-query';
import { PRIORITY_CONFIG, formatDeadline, taskDetailHref, taskSeqKey } from '@/lib/task-display';
import type { components } from '@/generated/api';
import { buildTasksListQueryParams, taskListPlaceholderData } from './task-list-query';
import { popOverlayParent, pushOverlayParent } from '@/components/tasks/overlay-parent-stack';
import {
  DEFAULT_TASK_LIST_QUERY,
  parseTaskListUrlState,
  useTaskListUrlSync,
  useLegacyLabelMigration,
  type TaskListView,
} from './task-list-url-state';
import TaskGroupedList from '@/components/tasks/TaskGroupedList.vue';
import TaskListSkeleton from '@/components/tasks/TaskListSkeleton.vue';
import TaskGroupQuery from '@/components/tasks/TaskGroupQuery.vue';
import type { TaskGroup } from '@/components/tasks/task-grouped-columns';
import TaskBlockHoverCard from '@/components/tasks/TaskBlockHoverCard.vue';
import { useTaskRowMutations } from '@/composables/useTaskRowMutations';
import { useKeyboardShortcuts } from '@/composables/useKeyboardShortcuts';
import { type TaskListSortingState } from '@/components/tasks/task-list-sort';

import TaskQueryField from '@/components/tasks/query/TaskQueryField.vue';
import TaskFilterBar from '@/components/tasks/query/TaskFilterBar.vue';
import {
  sortOf,
  setSort,
  hasNonDefaultFilter,
  hiddenBlockedCountQuery,
  removeQualifierValue,
} from '@/lib/task-query/edit';
import type { SuggestData } from '@/lib/task-query/suggest';
import { taskQueryErrorsOf, describeTaskQueryError } from '@/lib/task-query/errors';
// ---- 定数 ----
const LIST_TASKS_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/tasks' as const;
const LIST_STATUSES_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/statuses' as const;
/** List 表示でステータスごとに最初に取る件数。「もっと見る」でこの単位ずつ増やす */
const GROUP_PAGE_SIZE = 20;
const LIST_LABELS_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/labels' as const;
const LIST_TASK_TYPES_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/task-types' as const;
const TASKS_PAGE_SIZE = 20;
// ---- 型定義 ----
type ApiPriority = components['schemas']['TaskPriority'];
type UserSummary = components['schemas']['UserSummary'];
type TaskLabel = components['schemas']['LabelResponse'];
type TaskResponse = components['schemas']['TaskResponse'];

interface TaskRow {
  id: string;
  seq_id: number;
  project_key: string;
  title: string;
  status: { id: string; name: string; color: string; is_done_state: boolean };
  priority: ApiPriority;
  assignees: UserSummary[];
  labels: TaskLabel[];
  due_date?: string;
  completed_at?: string;
  blockers: TaskResponse['blockers'];
  blocking_count: TaskResponse['blocking_count'];
}

// ---- ページコンテキスト ----
const pageContext = usePageContext();
const tenantDisplayId = computed(() => String(pageContext.routeParams.tenant ?? ''));
const {
  tenantId,
  isTenantNotFound,
  isResolving: isTenantResolving,
  isError: isTenantResolveError,
  tenantsQuery,
} = useResolvedTenantId(tenantDisplayId);
const projectKey = computed(() => String(pageContext.routeParams.projectKey ?? ''));
const {
  projectId,
  isProjectNotFound,
  isResolving: isProjectResolving,
  isError: isProjectResolveError,
  projectsQuery,
} = useResolvedProjectId(tenantId, projectKey);

// ---- 選択タスクと詳細のオーバーレイ ----
// selectedTaskId は URL/詳細ページと同形の seq key（例: "ENG-42"）を保持する。
// これにより詳細クエリのキャッシュがフルページ詳細（@taskId）と共有される。
const selectedTaskId = ref<string | null>(null);
// オーバーレイの中で子タスクへ移ったときの戻り先（overlay-parent-stack）。
// 一覧の行・タスク作成・プロジェクト切替のように外から選択が変わったら捨てる。
const overlayParentStack = ref<string[]>([]);

// 広い画面では表示形式（List / Table）によらず詳細をオーバーレイ（overlayTaskSeqKey）で開く。
// 狭い画面は従来どおり詳細ページへ遷移させる。
const canInline = useMediaQuery('(min-width: 1024px)');
// Table と検索結果の列を畳む幅。サイドバーをドロワーに替える境目（+Layout.vue）に揃える
const isNarrow = useMediaQuery('(max-width: 768px)');
// 検索欄と新規タスクをヘッダーへ差し込むか。差し込み先（+Layout.vue）が在る広い画面だけ。
// 在るかは mount の後にしか分からないので、それまではページの中に描く
const headerMounted = ref(false);
onMounted(() => {
  headerMounted.value = !!document.getElementById('app-header-search');
});
const inHeader = computed(() => headerMounted.value && !isNarrow.value);
const taskListScroller = ref<HTMLElement | null>(null);

// 一覧の状態（選択・ページ・検索語・ラベル・並び替え）を URL クエリから読む
// （クライアントのみ）。復元先の ref はこの後で定義するので、値だけ先に取る。
const initialUrlSearch = import.meta.env.SSR
  ? undefined
  : (pageContext as { urlParsed?: { search?: Record<string, string> } } | undefined)?.urlParsed
      ?.search;
const initialListState = parseTaskListUrlState(initialUrlSearch);
if (!import.meta.env.SSR) {
  const initialSelected = initialUrlSearch?.selected;
  if (initialSelected) selectedTaskId.value = initialSelected;
}

// プロジェクト切替時は選択を解除する（別プロジェクトのタスクを指したままにしない）。
watch(projectKey, () => {
  overlayParentStack.value = [];
  selectedTaskId.value = null;
});

/**
 * 行のクリック。広い画面ではオーバーレイで開き、狭い画面は詳細ページへ送る。
 *
 * **判定は描画時ではなくクリック時に読む。** `useMediaQuery` は
 * `useSupported`（内部で `useMounted`）に依存するためマウント前は必ず false で、
 * マウント後に true へ変わる。この値を列定義の `cell` へ焼き込むと、TanStack の
 * `FlexRender` がセルを描き直さず false のまま固まり、広い画面なのに詳細ページへ
 * 飛ぶ（詳細は開けるのに一覧のクリックだけ遷移する形で本番で発生した）。
 */
function onSelectRow(seqId: number) {
  if (!canInline.value) {
    void navigate(taskDetailHref(tenantDisplayId.value, projectKey.value, seqId));
    return;
  }
  overlayParentStack.value = [];
  selectedTaskId.value = taskSeqKey(projectKey.value, seqId);
}

/**
 * 行のブロック関係のチップと、そのホバーカードの「ブロック関係を編集」。
 * 広い画面は詳細のオーバーレイで開いてブロック関係へ送り、
 * 狭い画面は詳細ページの `#blocking` へ遷移する。同じタスクでも nonce を進めて送り直す
 */
const focusBlocking = ref<{ key: string; nonce: number } | null>(null);
const focusBlockingNonce = computed(() =>
  focusBlocking.value && focusBlocking.value.key === selectedTaskId.value
    ? focusBlocking.value.nonce
    : 0,
);
// 別のタスクへ移ったら（行・子タスク・参照・閉じる・プロジェクトの切り替えのどれでも）送り先を捨てる。
// 残すと同じタスクへ戻ったときに作り直した詳細がまたブロック関係へ送る
watch(selectedTaskId, (key) => {
  if (focusBlocking.value?.key !== key) focusBlocking.value = null;
});
function openBlockingSection(seqId: number) {
  if (!canInline.value) {
    void navigate(`${taskDetailHref(tenantDisplayId.value, projectKey.value, seqId)}#blocking`);
    return;
  }
  const nonce = (focusBlocking.value?.nonce ?? 0) + 1;
  onSelectRow(seqId);
  focusBlocking.value = { key: taskSeqKey(projectKey.value, seqId), nonce };
}

function isRowActive(seqId: number) {
  return !!selectedTaskId.value && taskSeqKey(projectKey.value, seqId) === selectedTaskId.value;
}

// ---- サーバー側検索 ----
// ---- 表示形式（既定は List）----
const VIEW_OPTIONS: { value: TaskListView; label: string; icon: Component }[] = [
  { value: 'list', label: 'List', icon: PhRows },
  { value: 'table', label: 'Table', icon: PhTable },
];
const view = ref<TaskListView>(initialListState.view);
const isListView = computed(() => view.value === 'list');
// 環境設定。true なら List 表示の親行を、サブタスクを開いた状態で描く
const expandSubtasks = usePreference('expandSubtasksInList');
// 環境設定。行のブロック関係のチップとホバーカードだけを切り替える（既定の -is:blocked は変えない）
const showBlockMarks = usePreference('taskListBlockMarks');

const query = ref(initialListState.q);
// 既定の -is:blocked だけなら絞り込み扱いにせず、List の親子と空のステータス群を保つ
const filtering = computed(() => hasNonDefaultFilter(query.value));
const timezone = Intl.DateTimeFormat().resolvedOptions().timeZone;
const queryOpened = ref(false);
watch(projectKey, () => {
  query.value = DEFAULT_TASK_LIST_QUERY;
  queryOpened.value = false;
});
// ---- サーバーサイドページネーション ----
const pagination = ref<PaginationState>({
  // URL は 1 始まり（人が読む値）、TanStack は 0 始まり
  pageIndex: initialListState.page - 1,
  pageSize: TASKS_PAGE_SIZE,
});

// プロジェクト切替時は先頭ページへ戻す
watch(projectKey, () => {
  pagination.value = { ...pagination.value, pageIndex: 0 };
});

const usesTaskList = computed(() => !isListView.value);

const tasksQuery = useQuery({
  queryKey: computed(() => [
    'get',
    LIST_TASKS_PATH,
    buildTasksListQueryParams(
      tenantId.value!,
      projectId.value!,
      pagination.value,
      query.value,
      timezone,
    ),
  ]),
  queryFn: async ({ signal }) => {
    const { data, error } = await fetchClient.GET(LIST_TASKS_PATH, {
      // query パラメータは openapi-typescript 7.13.0 が正しく operation レベルに生成する
      ...buildTasksListQueryParams(
        tenantId.value!,
        projectId.value!,
        pagination.value,
        query.value,
        timezone,
      ),
      signal,
    });
    if (error) throw error;
    return data;
  },
  enabled: computed(() => !!tenantId.value && !!projectId.value && usesTaskList.value),
  retry: false,
  placeholderData: (previousData, previousQuery) => {
    // ラベルフィルタが変わったときは旧条件のデータを見せない（ページング時のみ維持）
    return taskListPlaceholderData(
      previousData,
      previousQuery,
      projectId.value,
      query.value,
      timezone,
    );
  },
});

// 取得済みの総件数。未取得は null にして「0 件だった」と区別する
// （同じ 0 だと範囲外ページの丸めが走らない経路ができる。一覧の件数とページャも未取得なら出さない）
const fetchedTaskTotal = computed(() => tasksQuery.data.value?.total ?? null);
/** 表示用。未取得は 0 件として出す */
const taskTotal = computed(() => fetchedTaskTotal.value ?? 0);
const isCreateDialogOpen = ref(false);
/** 作成ダイアログは初めて開くときに mount する。以後は閉じる演出のために open で開閉する */
const createDialogMounted = ref(false);
watch(isCreateDialogOpen, (open) => {
  if (open) createDialogMounted.value = true;
});

// ---- クエリ③: ステータス一覧 ----
const statusesQuery = useQuery({
  queryKey: computed(() => [
    'get',
    LIST_STATUSES_PATH,
    { params: { path: { tenant_id: tenantId.value!, project_id: projectId.value! } } },
  ]),
  queryFn: async ({ signal }) => {
    const { data, error } = await fetchClient.GET(LIST_STATUSES_PATH, {
      params: { path: { tenant_id: tenantId.value!, project_id: projectId.value! } },
      signal,
    });
    if (error) throw error;
    return data;
  },
  enabled: computed(() => !!tenantId.value && !!projectId.value),
  staleTime: PROJECT_SETTINGS_STALE_TIME_MS,
});

// ---- クエリ④: ラベル一覧（フィルタ用） ----
const labelsQuery = useQuery({
  queryKey: computed(() => [
    'get',
    LIST_LABELS_PATH,
    { params: { path: { tenant_id: tenantId.value!, project_id: projectId.value! } } },
  ]),
  queryFn: async ({ signal }) => {
    const { data, error } = await fetchClient.GET(LIST_LABELS_PATH, {
      params: { path: { tenant_id: tenantId.value!, project_id: projectId.value! } },
      signal,
    });
    if (error) throw error;
    return data;
  },
  enabled: computed(() => !!tenantId.value && !!projectId.value),
  staleTime: PROJECT_SETTINGS_STALE_TIME_MS,
});

// ---- クエリ④': 種別一覧（作成ダイアログの候補） ----
const taskTypesQuery = useQuery({
  queryKey: computed(() => [
    'get',
    LIST_TASK_TYPES_PATH,
    { params: { path: { tenant_id: tenantId.value!, project_id: projectId.value! } } },
  ]),
  queryFn: async ({ signal }) => {
    const { data, error } = await fetchClient.GET(LIST_TASK_TYPES_PATH, {
      params: { path: { tenant_id: tenantId.value!, project_id: projectId.value! } },
      signal,
    });
    if (error) throw error;
    return data;
  },
  // 作成ダイアログの候補にしか使わないので、開いたときだけ取る
  enabled: computed(() => isCreateDialogOpen.value && !!tenantId.value && !!projectId.value),
  staleTime: PROJECT_SETTINGS_STALE_TIME_MS,
});

// ラベルも未取得を null で区別する（表示用は空配列へ畳む）
const fetchedProjectLabels = computed(() => labelsQuery.data.value ?? null);
const projectLabels = computed(() => fetchedProjectLabels.value ?? []);

// ---- クエリ④: 担当者候補（List 表示の行から割り当てる）----
// 担当者の候補が要るのは List 表示のピッカーと作成モーダル。どちらも出ていなければ
// 取りに行かない（Table 表示でモーダルを閉じたままなら問い合わせは発生しない）
const needsAssignableUsers = computed(
  () => isListView.value || isCreateDialogOpen.value || queryOpened.value,
);
const membersQuery = useAssignableUsersQuery(
  () => (needsAssignableUsers.value ? tenantId.value : null),
  () => (needsAssignableUsers.value ? projectId.value : null),
);

const projectMembers = computed(() => membersQuery.data.value ?? []);
// 候補の取得状態はピッカーへ渡す（取得中・失敗を「候補 0 人」と混ぜない）
const projectMembersState = computed(() => ({
  loading: membersQuery.isLoading.value,
  error: membersQuery.isError.value,
  onRetry: () => void membersQuery.refetch(),
}));

// ---- List 表示: ステータスごとの取得 ----
// 1 本の一覧クエリを画面側で仕分けると、グループの件数がページ内の件数になってしまう
// （「Todo 3」なのに実際は 40 件、など）。ステータスで絞った問い合わせを並べ、
// 件数はサーバの total を使う。
//
// 「もっと見る」は limit を伸ばすのではなくページを足す。limit を伸ばす方式だと
// サーバ側の上限（tasks.rs の `clamp(1, 200)`）に当たった時点で 201 件目以降へ
// 進めなくなり、押すたびに同じ 200 件を取り直すだけになる。ページ単位なら取得済みの
// ページがキャッシュに残るので、押した瞬間に行が消える問題も起きない。
//
// ページの継ぎ目は offset ではなくサーバの next_cursor で持つ。offset だと、
// 1 ページ目を読んだ後にタスクが 1 件でも他のステータスへ移ると後続の境界が詰まり、
// 境界のタスクがどのページにも現れない（重複は ID で落とせるが、欠落は戻らない）。
//
// カーソルの列はこの画面では持たず、ステータスごとの TaskGroupQuery（infinite query）に
// 持たせる。ページを 1 本ずつ別クエリにすると後続ページのキーに取得時点のカーソルが
// 焼き付き、window focus や外からの invalidate で先頭ページだけ中身が変わったときに、
// 後続が古い鍵のまま引いて境界のタスクを落とす。infinite query はページを順に引き直して
// 鍵を採り直すので、取り直しの経路を数え上げなくてよい。
const workflowStatuses = computed(() => statusesQuery.data.value ?? []);

/** TaskGroupQuery から受け取った、ステータス id ごとの塊。 */
const groupByStatusId = ref<Record<string, TaskGroup>>({});

function setTaskGroup(group: TaskGroup) {
  groupByStatusId.value = { ...groupByStatusId.value, [group.status.id]: group };
}

const taskGroups = computed<TaskGroup[]>(() =>
  workflowStatuses.value.flatMap((status) => groupByStatusId.value[status.id] ?? []),
);

function loadMoreInGroup(statusId: string) {
  groupByStatusId.value[statusId]?.loadMore();
}

// ---- List 表示: 行からの更新 ----
const rowMutations = useTaskRowMutations({
  tenantId: () => tenantId.value,
  projectId: () => projectId.value,
});
// ---- 詳細のオーバーレイ ----
//
// 選択は表示形式によらず selectedTaskId に一本化し、広い画面ではそのまま
// オーバーレイとして読み替える。ここを別の ref に分けると、検索結果のクリックや
// タスク作成のように selectedTaskId しか触らない経路が無反応になる。
const overlayTaskSeqKey = computed(() => (canInline.value ? selectedTaskId.value : null));

/**
 * 閉じても最後に開いたタスクを持ち続け、オーバーレイを外さずに open だけを false にする。
 *
 * 選択が null になった瞬間に v-if で外すと、開いたままの <dialog> が DOM から
 * 消えるだけで close() を通らず、開く前の行へフォーカスが戻らない。閉じている間の
 * ペインは TaskDetailOverlay が v-if で外す。
 */
const overlayRenderedTaskSeqKey = ref<string | null>(null);

watch(
  overlayTaskSeqKey,
  (seqKey) => {
    if (seqKey) overlayRenderedTaskSeqKey.value = seqKey;
  },
  // URL の ?selected= から復元した選択も拾う（初回は watch が走らないため）
  { immediate: true },
);

function openOverlay(task: TaskResponse) {
  onSelectRow(task.seq_id);
}

/** オーバーレイの中から別タスクを開く。戻れるように今のタスクを積む */
function openTaskFromOverlay(task: TaskResponse) {
  openInOverlay(taskSeqKey(projectKey.value, task.seq_id));
}

/** オーバーレイの中の説明の KEY-N。子タスクと同じく積んで開く */
function openTaskRefFromOverlay(ref: TaskRefLink) {
  // 一覧と ?selected= は 1 プロジェクト分なので、別プロジェクトのタスクは詳細ページへ送る
  if (ref.projectKey !== projectKey.value) return void navigate(ref.href);
  openInOverlay(ref.seqKey);
}

function openInOverlay(next: string) {
  overlayParentStack.value = pushOverlayParent(
    overlayParentStack.value,
    selectedTaskId.value,
    next,
  );
  // オーバーレイが出ている = canInline なので、onSelectRow の詳細ページ送りは要らない
  selectedTaskId.value = next;
}

/** Esc・外側クリック・× で閉じる。子から開いていたら親へ 1 段戻る */
function onOverlayOpenChange(open: boolean) {
  if (open) return;
  const { stack, next } = popOverlayParent(overlayParentStack.value);
  overlayParentStack.value = stack;
  selectedTaskId.value = next;
}

const legacyLabelPending = useLegacyLabelMigration({
  legacyLabelId: initialListState.legacyLabelId,
  labels: fetchedProjectLabels,
  isError: labelsQuery.isError,
  query,
});
const facetsQuery = useQuery({
  queryKey: computed(() => [
    'get',
    '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/facets',
    { params: { path: { tenant_id: tenantId.value!, project_id: projectId.value! } } },
  ]),
  queryFn: async () => {
    const { data, error } = await fetchClient.GET(
      '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/facets',
      { params: { path: { tenant_id: tenantId.value!, project_id: projectId.value! } } },
    );
    if (error) throw error;
    return data;
  },
  enabled: computed(() => queryOpened.value && !!tenantId.value && !!projectId.value),
  staleTime: 30_000,
  retry: false,
});
// 補完の元データ。テンプレートにオブジェクトリテラルで書くと再描画のたびに作り直され、
// 補完欄が選択中の候補を見失う。元が変わったときだけ作り直す。
const suggestData = computed<SuggestData>(() => ({
  statuses: workflowStatuses.value,
  labels: projectLabels.value,
  members: projectMembers.value,
  facets: facetsQuery.data.value,
}));
const matches = computed(() => tasksQuery.data.value?.matches ?? {});
const queryErrors = computed(() =>
  isListView.value
    ? (taskGroups.value.find((g) => g.queryErrors)?.queryErrors ?? null)
    : taskQueryErrorsOf(tasksQuery.error.value),
);
// ---- 既定の -is:blocked で隠したブロック中のタスクの件数 ----
// 並び順を外した条件で数えるので、並び替えでは取り直さない。キーは一覧と同じ接頭辞なので、
// タスクの更新・ブロック関係の変更・SSE の無効化で一覧と一緒に取り直す
const hiddenBlockedQuery = computed(() => hiddenBlockedCountQuery(query.value));
const hiddenBlockedParams = computed(() => ({
  params: {
    path: { tenant_id: tenantId.value!, project_id: projectId.value! },
    query: { limit: 1, q: hiddenBlockedQuery.value ?? '', timezone },
  },
}));
const hiddenBlockedCount = useQuery({
  queryKey: computed(() => ['get', LIST_TASKS_PATH, hiddenBlockedParams.value]),
  queryFn: async ({ signal }) => {
    const { data, error } = await fetchClient.GET(LIST_TASKS_PATH, {
      ...hiddenBlockedParams.value,
      signal,
    });
    if (error) throw error;
    return data;
  },
  enabled: computed(() => !!tenantId.value && !!projectId.value && !!hiddenBlockedQuery.value),
  retry: false,
});
const hiddenBlockedTotal = computed(() =>
  hiddenBlockedQuery.value && !queryErrors.value ? (hiddenBlockedCount.data.value?.total ?? 0) : 0,
);
function showBlockedTasks() {
  query.value = removeQualifierValue(query.value, 'is', 'blocked', true);
}
const filteredTotal = computed(() =>
  isListView.value
    ? taskGroups.value.length === workflowStatuses.value.length &&
      !taskGroups.value.some((g) => g.isLoading || g.isError)
      ? taskGroups.value.reduce((n, g) => n + g.total, 0)
      : null
    : fetchedTaskTotal.value,
);
/** status_id → { name, color, is_done_state } 解決用 Map */
const statusMap = computed(() => {
  const statuses = statusesQuery.data.value ?? [];
  return new Map(
    statuses.map((s) => [s.id, { name: s.name, color: s.color, is_done_state: s.is_done_state }]),
  );
});

// ---- テーブルデータ構築 ----
const taskRows = computed<TaskRow[]>(() => {
  const tasks = tasksQuery.data.value?.tasks;
  const sMap = statusMap.value;
  if (!tasks) return [];

  return tasks.map((t) => {
    const status = sMap.get(t.status_id) ?? {
      name: t.status_id,
      color: '#94a3b8',
      is_done_state: false,
    };
    return {
      id: t.id,
      seq_id: t.seq_id,
      project_key: projectKey.value,
      title: t.title,
      status: { id: t.status_id, ...status },
      priority: t.priority,
      assignees: t.assignees.map((a) => a.user),
      labels: t.labels,
      due_date: t.soft_deadline ?? undefined,
      completed_at: t.completed_at ?? undefined,
      blockers: t.blockers,
      blocking_count: t.blocking_count,
    };
  });
});

/** 初回ローディング表示。Table 用一覧の取得中・失敗はここで画面を止めず、
 *  一覧（DataList）の status で出す（taskListStatus）。 */
const isInitialLoading = computed(
  () => isTenantResolving.value || isProjectResolving.value || statusesQuery.isLoading.value,
);

const isError = computed(
  () => isTenantResolveError.value || isProjectResolveError.value || statusesQuery.isError.value,
);

/** List 表示で、絞り込みも隠したブロック中も無く、どのステータスにもタスクが無い */
const isListEmpty = computed(
  () =>
    isListView.value &&
    !filtering.value &&
    filteredTotal.value === 0 &&
    hiddenBlockedTotal.value === 0,
);
/** 光は出し続けない。読み込み中と空の間だけ出し、あとはページを開いた瞬間に 1 度光らせるだけにする */
const glowState = computed(() =>
  isInitialLoading.value ||
  (isListView.value && taskGroups.value.some((g) => g.isLoading && !g.tasks.length))
    ? 'loading'
    : isListEmpty.value
      ? 'empty'
      : 'idle',
);
/** 失敗した取得だけをやり直す（解決に失敗したテナント・プロジェクトも含む） */
function retryFailed() {
  if (isTenantResolveError.value) void tenantsQuery.refetch();
  if (isProjectResolveError.value) void projectsQuery.refetch();
  if (statusesQuery.isError.value) void statusesQuery.refetch();
}

/** 一覧本体（作成ボタンと作成ダイアログを含む分岐）が出ているか。T のショートカットとも共有する */
const canCreate = computed(
  () =>
    !isInitialLoading.value &&
    !isError.value &&
    !isTenantNotFound.value &&
    !isProjectNotFound.value,
);
useKeyboardShortcuts({
  t: () => {
    if (canCreate.value) isCreateDialogOpen.value = true;
  },
});

// ---- ヘルパー ----
const PRIORITY_ORDER: Record<ApiPriority, number> = {
  CriticalFire: 0,
  Critical: 1,
  High: 2,
  Medium: 3,
  Low: 4,
  Trivial: 5,
};

// ---- テーブル機能（v9） ----
// v9 は使う機能を features として先に束ね、その型が Column / ColumnDef /
// Table の第一型引数になる（機能ごとに state・options・API が型に乗る造り）。
// row model の工場（sorted/filtered）と、列が名前で引く sort/filter 関数の
// 登録もこの束が運ぶ。coreRowModel は組み込みの既定があるため書かない。
const features = tableFeatures({
  columnFilteringFeature,
  columnVisibilityFeature,
  rowPaginationFeature,
  rowSelectionFeature,
  rowSortingFeature,
  filteredRowModel: createFilteredRowModel(),
  sortedRowModel: createSortedRowModel(),
  filterFns,
  sortFns,
});
type TaskTableFeatures = typeof features;

function taskKey(task: TaskRow) {
  return `${task.project_key}-${task.seq_id}`;
}

type CreatedTask = components['schemas']['TaskDetailResponse'];

function onTaskCreated(task: CreatedTask, { keepOpen }: { keepOpen: boolean }) {
  // 続けて作成するときは開いたままにする（一覧はダイアログが invalidate する）
  if (keepOpen) return;
  isCreateDialogOpen.value = false;
  // 広い画面では作成タスクをオーバーレイで開く。狭い画面は詳細ページへ遷移。
  if (canInline.value) {
    overlayParentStack.value = [];
    selectedTaskId.value = taskSeqKey(projectKey.value, task.seq_id);
    return;
  }
  void navigate(taskDetailHref(tenantDisplayId.value, projectKey.value, task.seq_id));
}

// ---- テーブル列定義 ----
const columns: ColumnDef<TaskTableFeatures, TaskRow>[] = [
  {
    id: 'select',
    // 見出しはラベルだけ。DataList の見出しに部品を置けないので、すべて選択は一覧の下に置く
    header: '選択',
    cell: ({ row }) =>
      h(Checkbox, {
        label: `${taskKey(row.original)} を選択`,
        hideLabel: true,
        checked: row.getIsSelected(),
        onCheckedChange: (checked: boolean) => row.toggleSelected(checked),
      }),
    enableSorting: false,
    enableHiding: false,
  },
  {
    id: 'key',
    accessorFn: (row) => taskKey(row),
    header: 'ID',
    cell: ({ row }) =>
      h(
        'span',
        { class: 'font-mono text-xs text-muted-foreground whitespace-nowrap' },
        taskKey(row.original),
      ),
  },
  {
    accessorKey: 'title',
    header: 'タイトル',
    cell: ({ row }) => {
      const task = row.original;
      // 幅の判定（isNarrow）はセルの描画の中で読み、形は部品に任せる
      return h(TaskTableTitleCell, {
        tenantDisplayId: tenantDisplayId.value,
        projectKey: projectKey.value,
        seqId: task.seq_id,
        title: task.title,
        priority: task.priority,
        narrow: isNarrow.value,
        segments: matches.value[task.id]?.title ?? undefined,
        snippets: matches.value[task.id]?.snippets ?? [],
        onSelect: onSelectRow,
        taskId: task.id,
        blockers: task.blockers,
        blockingCount: task.blocking_count,
        showBlockMarks: showBlockMarks.value,
        onEditBlocking: openBlockingSection,
      });
    },
  },
  {
    id: 'status',
    accessorFn: (row) => row.status.name,
    header: 'ステータス',
    cell: ({ row }) => {
      const s = row.original.status;
      // 利用者が選ぶ色は読めるとは限らないので、文字には使わず点で出す
      return h(Badge, { class: 'whitespace-nowrap', label: s.name, dotColor: s.color });
    },
  },
  {
    id: 'priority',
    accessorFn: (row) => row.priority,
    sortFn: (a, b) => PRIORITY_ORDER[a.original.priority] - PRIORITY_ORDER[b.original.priority],
    header: '優先度',
    cell: ({ row }) => {
      const pc = PRIORITY_CONFIG[row.original.priority];
      return h(
        'span',
        { class: 'inline-flex items-center gap-1 text-xs whitespace-nowrap text-muted-foreground' },
        [h(pc.icon, { class: 'size-4', style: { color: pc.color } }), pc.label],
      );
    },
  },
  {
    id: 'labels',
    enableSorting: false,
    header: 'ラベル',
    cell: ({ row }) => {
      const labels = row.original.labels;
      if (labels.length === 0) {
        return h('span', { class: 'text-muted-foreground text-xs' }, '−');
      }
      return h(
        'div',
        { class: 'flex flex-wrap gap-1' },
        labels.map((label) =>
          h(Badge, {
            key: label.id,
            class: 'whitespace-nowrap',
            // 絵文字を持つラベルは色の点を出さず、絵文字を名前の前に置く
            label: label.icon_emoji ? `${label.icon_emoji} ${label.name}` : label.name,
            dotColor: label.icon_emoji ? undefined : label.color,
          }),
        ),
      );
    },
  },
  {
    id: 'assignee',
    accessorFn: (row) => row.assignees[0]?.username ?? '',
    header: '担当者',
    cell: ({ row }) => {
      const users = row.original.assignees;
      if (users.length === 0) {
        return h('span', { class: 'text-muted-foreground text-xs' }, '−');
      }
      const max = 3;
      const first = users[0]?.username ?? '';
      return h('div', { class: 'flex items-center gap-1.5' }, [
        h(AvatarGroup, {
          label: '担当者',
          items: users.map((user) => ({ name: user.username, src: user.avatar_url ?? undefined })),
          max,
          size: 28,
        }),
        // 先頭名 + 他N名（殿指示により維持。N は +N と同じ数）
        h(
          'span',
          { class: 'max-w-28 truncate text-xs text-muted-foreground' },
          users.length > max ? `${first} 他${users.length - max}名` : first,
        ),
      ]);
    },
  },
  {
    id: 'due_date',
    accessorFn: (row) => row.due_date ?? '',
    header: '期限',
    cell: ({ row }) => {
      // 完了の状態にある task は期限切れにしない（formatDeadline の注釈を参照）
      const formatted = formatDeadline(row.original.due_date, {
        done: row.original.status.is_done_state,
        completedAt: row.original.completed_at,
      });
      if (!formatted) return h('span', { class: 'text-muted-foreground text-xs' }, '−');
      return h(
        'span',
        {
          class: [
            'text-xs whitespace-nowrap',
            formatted.overdue ? 'text-destructive font-medium' : 'text-muted-foreground',
          ],
        },
        formatted.label,
      );
    },
  },
];

// ---- テーブル状態 ----
const sorting = computed<SortingState>({
  get: () => sortOf(query.value),
  set: (value) => {
    query.value = setSort(query.value, value);
  },
});

function onListSortingChange(next: TaskListSortingState) {
  sorting.value = next;
}
const columnFilters = ref<ColumnFiltersState>([]);
const columnVisibility = ref<ColumnVisibilityState>({});
const rowSelection = ref({});
watch(
  query,
  () => {
    if (legacyLabelPending.value) return;
    pagination.value = { ...pagination.value, pageIndex: 0 };
    rowSelection.value = {};
  },
  { flush: 'sync' },
);

// ---- URL 同期 ----
// 選択・ページ・検索語・ラベル・並び替えを URL へ書き戻し、件数が分かったら
// 範囲外のページを丸める（配線ごと task-list-url-state に寄せてテストしている）。
useTaskListUrlSync({
  legacyLabelPending,
  selectedTaskId,
  view,
  pagination,
  query,
  taskTotal: fetchedTaskTotal,
  isPagerActive: usesTaskList,
});

const table = useTable({
  features,
  get data() {
    return taskRows.value;
  },
  columns,
  getRowId: (row: TaskRow) => row.id,
  manualPagination: true,
  manualSorting: true,
  get rowCount() {
    return taskTotal.value;
  },
  onSortingChange: (u) => (sorting.value = functionalUpdate(u, sorting.value)),
  onColumnFiltersChange: (u) => (columnFilters.value = functionalUpdate(u, columnFilters.value)),
  onColumnVisibilityChange: (u) =>
    (columnVisibility.value = functionalUpdate(u, columnVisibility.value)),
  onRowSelectionChange: (u) => (rowSelection.value = functionalUpdate(u, rowSelection.value)),
  onPaginationChange: (u) => (pagination.value = functionalUpdate(u, pagination.value)),
  state: {
    get sorting() {
      return sorting.value;
    },
    get columnFilters() {
      return columnFilters.value;
    },
    get columnVisibility() {
      return columnVisibility.value;
    },
    get rowSelection() {
      return rowSelection.value;
    },
    get pagination() {
      return pagination.value;
    },
  },
});

// ---- Table 表示の描画（DataList）----
// 状態の持ち主は TanStack Table のまま。DataList は並べ替えもページングもしない。

/** table-layout: fixed なので、幅を決めない列（タイトル）が残りを使う */
const TASK_COLUMN_WIDTHS: Record<string, string> = {
  select: '3.5rem',
  key: '6rem',
  status: '8rem',
  priority: '6rem',
  labels: '10rem',
  assignee: '12rem',
  due_date: '7rem',
};

const taskListColumns = computed<DataListColumn[]>(() =>
  table
    .getVisibleLeafColumns()
    .filter((column) => !isCollapsedColumn(column.id))
    .map((column) => ({
      id: column.id,
      label: String(column.columnDef.header ?? column.id),
      sortable: column.getCanSort(),
      width: isNarrow.value && column.id === 'select' ? '3rem' : TASK_COLUMN_WIDTHS[column.id],
    })),
);

/** 狭い幅の Table は ID の列を畳む（ID はタイトルの下へ移る） */
function isCollapsedColumn(columnId: string) {
  return isNarrow.value && columnId === 'key';
}

const taskListSort = computed<DataListProps['sort']>(() => {
  const current = sorting.value[0];
  return current
    ? { columnId: current.id, direction: current.desc ? 'descending' : 'ascending' }
    : null;
});

function onTaskListSortChange(next: DataListProps['sort']) {
  sorting.value = next ? [{ id: next.columnId, desc: next.direction === 'descending' }] : [];
}

/** 初回・ページ送り・再試行の取得中は loading。データがある裏の再取得では一覧を出し続ける */
const taskListStatus = computed<DataListProps['status']>(() => {
  const { isFetching, isError, isPlaceholderData, data } = tasksQuery;
  if (isFetching.value && (!data.value || isPlaceholderData.value || isError.value)) {
    return 'loading';
  }
  if (isError.value) return 'error';
  return table.getRowModel().rows.length ? 'ready' : 'empty';
});

/** v9 の getIsSomePageRowsSelected は全選択でも true なので、全選択を除く */
const isSomePageRowsSelected = computed(
  () => table.getIsSomePageRowsSelected() && !table.getIsAllPageRowsSelected(),
);

/** 外せる列の表示切り替え。checkbox なので選んでもメニューは閉じない */
const columnItems = computed<DropdownItem[]>(() =>
  table
    .getAllColumns()
    .filter((col) => col.getCanHide())
    .map((col) => ({
      value: col.id,
      label: col.id,
      kind: 'checkbox' as const,
      checked: col.getIsVisible(),
    })),
);
</script>

<template>
  <div class="relative isolate flex min-h-0 flex-1 flex-col gap-3" data-fill-height>
    <!-- 光は本文の面いっぱいに出す。親の余白（p-4）の分だけ外へ広げ、左右と下端を面の端まで届かせる。
         一覧では青 1 色にし、開いた瞬間の光は出さない（読み込み中と空のときだけ） -->
    <div class="pointer-events-none absolute -inset-x-4 top-0 -bottom-4">
      <GlowLight :state="glowState" tone="blue" />
    </div>
    <!-- ローディング / エラー表示 -->
    <TaskListSkeleton v-if="isInitialLoading" />

    <LoadErrorState
      v-else-if="isError"
      message="タスクの読み込みに失敗しました"
      @retry="retryFailed"
    />

    <div
      v-else-if="isTenantNotFound"
      class="flex justify-center py-8 text-sm text-muted-foreground"
    >
      テナントが見つかりません
    </div>

    <div
      v-else-if="isProjectNotFound"
      class="flex justify-center py-8 text-sm text-muted-foreground"
    >
      プロジェクトが見つかりません
    </div>

    <!-- 一覧。詳細はオーバーレイで開く -->
    <template v-else-if="canCreate">
      <div class="flex min-h-0 flex-1 flex-col">
        <div class="@container flex h-full min-h-0 flex-col gap-3">
          <!-- 広い画面では、検索欄をヘッダーの中央へ、新規タスクをパンくずの行の右端へ差し込む（+Layout.vue）。
               狭い画面にはヘッダーが無いので、検索欄はここに置く。新規タスクは狭い画面でも一番上の行の右端へ
               差し込む（検索欄の横に並べると欄が狭くなり、条件の札が折り返して 2 行になる） -->
          <div class="flex items-center gap-2 empty:hidden">
            <Teleport to="#app-header-search" :disabled="!inHeader">
              <TaskQueryField
                v-model="query"
                :suggest-data="suggestData"
                @focus="queryOpened = true"
              />
            </Teleport>
            <Teleport to="#app-header-actions" :disabled="!headerMounted">
              <Button label="新規タスク" @click="isCreateDialogOpen = true" />
            </Teleport>
          </div>
          <!-- 狭い画面では折り返さず、1 段を横にスクロールさせる（折り返すと 3 段になり、一覧が下へ押される）。
               画面の端まで広げ、上下はフォーカスの輪のぶんを空ける。メニューは切られないよう top-layer に出す -->
          <div
            class="flex flex-wrap items-center gap-2 max-[769px]:-mx-4 max-[769px]:-my-1 max-[769px]:flex-nowrap max-[769px]:overflow-x-auto max-[769px]:px-4 max-[769px]:py-1 max-[769px]:[scrollbar-width:none]"
            data-task-toolbar
          >
            <TaskFilterBar
              v-model="query"
              class="max-[769px]:shrink-0 max-[769px]:flex-nowrap max-[769px]:[&>*]:shrink-0"
              :statuses="workflowStatuses"
              :labels="projectLabels"
              :members="projectMembers"
              :members-state="projectMembersState"
              @open:assignee="queryOpened = true"
            />
            <span v-if="labelsQuery.isError.value" class="text-xs text-destructive"
              >ラベルの取得に失敗しました
              <Button variant="tertiary" label="再試行" @click="labelsQuery.refetch()"
            /></span>
            <TaskListSortMenu
              class="ml-auto"
              :sorting="sorting"
              @update:sorting="onListSortingChange"
            />
            <Dropdown
              :class="isListView && '@max-3xl:hidden'"
              variant="tertiary"
              top-layer
              label="列"
              :items="columnItems"
              :on-select="(id: string) => table.getColumn(id)?.toggleVisibility()"
            />
          </div>

          <div
            v-if="hiddenBlockedTotal > 0"
            class="flex items-center gap-2 text-xs text-muted-foreground"
            data-hidden-blocked
          >
            <span>ブロック中の {{ hiddenBlockedTotal }} 件を隠しています</span
            ><Button variant="ghost" label="表示する" @click="showBlockedTasks" />
          </div>

          <!-- 表示形式の切り替え。既定は List -->
          <div class="flex items-center gap-1" role="tablist" aria-label="表示形式">
            <button
              v-for="option in VIEW_OPTIONS"
              :id="`task-list-view-${option.value}`"
              :key="option.value"
              type="button"
              role="tab"
              :aria-selected="view === option.value"
              class="flex h-8 items-center gap-1.5 rounded-full px-3.5 text-sm transition-colors focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-foreground motion-reduce:transition-none"
              :class="
                view === option.value
                  ? 'bg-soft font-semibold text-foreground'
                  : 'font-medium text-muted-foreground hover:bg-accent hover:text-foreground'
              "
              @click="view = option.value"
            >
              <component :is="option.icon" class="size-4" />
              {{ option.label }}
            </button>
          </div>

          <div v-if="filtering" class="flex items-center gap-2 text-xs text-muted-foreground">
            <span v-if="filteredTotal !== null">{{ filteredTotal }} 件</span
            ><Button
              v-if="!queryErrors"
              variant="ghost"
              label="条件をすべて消す"
              @click="query = ''"
            />
          </div>
          <CreateTaskDialog
            v-if="tenantId && projectId && createDialogMounted"
            v-model:open="isCreateDialogOpen"
            :tenant-id="tenantId"
            :project-id="projectId"
            :project-key="projectKey"
            :statuses="statusesQuery.data.value ?? []"
            :labels="labelsQuery.data.value"
            :labels-loading="labelsQuery.isLoading.value"
            :labels-error="labelsQuery.isError.value && !projectLabels.length"
            :task-types="taskTypesQuery.data.value"
            :task-types-loading="taskTypesQuery.isLoading.value"
            :task-types-error="taskTypesQuery.isError.value && !taskTypesQuery.data.value"
            :members="membersQuery.data.value"
            :members-loading="membersQuery.isLoading.value"
            :members-error="membersQuery.isError.value && !projectMembers.length"
            @created="onTaskCreated"
            @retry-labels="labelsQuery.refetch()"
            @retry-task-types="taskTypesQuery.refetch()"
            @retry-members="membersQuery.refetch()"
          />

          <!--
            List 表示の取得。ステータスごとに 1 つの infinite query を持たせるため、
            描画しないコンポーネントを並べる。ページを 1 本ずつ別クエリにすると
            後続ページのキーにカーソルが焼き付き、取り直しのときに境界のタスクが落ちる。
            下の v-if の連なりには入れない（連鎖を切ると一覧が出なくなる）
          -->
          <TaskGroupQuery
            v-for="status in isListView ? workflowStatuses : []"
            :key="status.id"
            :status="status"
            :tenant-id="tenantId"
            :project-id="projectId"
            :q="query"
            :timezone="timezone"
            :root-only="!filtering"
            :oldest-first="sorting.length === 0"
            :page-size="GROUP_PAGE_SIZE"
            :enabled="true"
            @update:group="setTaskGroup"
          />

          <!-- スクロールするテーブル領域（ツールバーとページネーションは固定）。
               isolate で重なりをこの中に閉じる。閉じないと、貼り付く見出し（z-20）が上の絞り込みのメニューの上に出る -->
          <!-- 左右に 8px 広げる: スクロール領域は横も切るので、端に付く操作のフォーカスの輪と見出しの帯が欠ける -->
          <!-- 狭い画面ではここをスクロール領域にしない（ページ全体がスクロールする。+Layout.vue）。
               領域のままだと、貼り付く見出しがスクロールしないこの箱を基準にして貼り付かない -->
          <div
            ref="taskListScroller"
            class="isolate -mx-2 min-h-0 flex-1 px-2 min-[769px]:overflow-y-auto"
          >
            <div v-if="queryErrors" role="alert" class="p-4 text-sm">
              <p v-for="(error, index) in queryErrors" :key="index">
                {{ describeTaskQueryError(error) }}
              </p>
              <Button variant="ghost" label="条件をすべて消す" @click="query = ''" />
            </div>
            <p
              v-else-if="filtering && filteredTotal === 0"
              class="py-8 text-center text-sm text-muted-foreground"
            >
              条件に合うタスクはありません
            </p>
            <!-- 何も無いときは空のステータスを並べず、最初の 1 件を作る導線を大きく出す -->
            <div
              v-else-if="isListEmpty"
              class="grid justify-items-center gap-3 pt-18 text-center"
              data-task-list-empty
            >
              <p class="text-[36px] leading-[1.3] font-normal text-balance text-foreground">
                タスクはまだありません
              </p>
              <p class="text-(--koyori-color-text-secondary)">
                最初のタスクを作って、進み具合を見えるようにしましょう。
              </p>
              <Button label="タスクを作る" @click="isCreateDialogOpen = true" />
            </div>
            <!-- List 表示: ステータスごとに並べる（既定） -->
            <TaskGroupedList
              v-else-if="isListView"
              :project-key="projectKey"
              :groups="taskGroups"
              :tenant-id="tenantId"
              :project-id="projectId"
              :subtask-filters="{ q: query || undefined, timezone }"
              :flat="filtering"
              :hide-empty-groups="filtering"
              :statuses="workflowStatuses"
              :project-labels="projectLabels"
              :members="projectMembers"
              :members-state="projectMembersState"
              :pending="rowMutations.pending.value"
              :errors="rowMutations.errors.value"
              :comment-pending-task-ids="rowMutations.commentPendingTaskIds.value"
              :create-errors="rowMutations.createErrors.value"
              :sorting="sorting"
              :expand-subtasks="expandSubtasks"
              :show-block-marks="showBlockMarks"
              @open="openOverlay"
              @edit-blocking="(task) => openBlockingSection(task.seq_id)"
              @more="loadMoreInGroup"
              @update:status="(task, statusId) => rowMutations.setStatus(task, statusId)"
              @update:priority="(task, priority) => rowMutations.setPriority(task, priority)"
              @update:soft-deadline="(task, iso) => rowMutations.setSoftDeadline(task, iso)"
              @toggle:assignee="
                (task, userId, checked) => rowMutations.toggleAssignee(task, userId, checked)
              "
              @toggle:label="
                (task, labelId, checked) => rowMutations.toggleLabel(task, labelId, checked)
              "
              @update:sorting="onListSortingChange"
              :on-comment="(task, body) => rowMutations.addComment(task.id, body)"
              :creating-status-ids="rowMutations.creatingStatusIds.value"
              :on-create="rowMutations.createTask"
              :on-move-status="(task, statusId) => rowMutations.setStatus(task, statusId)"
            />

            <!-- 通常一覧テーブル。行はクリック操作を持たず、開くのはタイトルのリンク -->
            <DataList
              v-else
              id="task-table"
              label="タスク一覧"
              tabindex="-1"
              :class="
                isNarrow
                  ? '[--koyori-data-list-min-width:60.5rem]'
                  : '[--koyori-data-list-min-width:64rem]'
              "
              :heading-level="2"
              :columns="taskListColumns"
              :count="fetchedTaskTotal ?? undefined"
              :status="taskListStatus"
              :message="
                taskListStatus === 'empty'
                  ? filtering
                    ? '条件に合うタスクはありません'
                    : 'タスクが見つかりません'
                  : undefined
              "
              :on-retry="() => void tasksQuery.refetch()"
              :sort="taskListSort"
              :on-sort-change="onTaskListSortChange"
            >
              <DataListRow
                v-for="row in table.getRowModel().rows"
                :key="row.id"
                :selected="row.getIsSelected()"
                :class="isRowActive(row.original.seq_id) && 'bg-muted'"
              >
                <td
                  v-for="cell in row
                    .getVisibleCells()
                    .filter((c) => !isCollapsedColumn(c.column.id))"
                  :key="cell.id"
                >
                  <FlexRender :render="cell.column.columnDef.cell" :props="cell.getContext()" />
                </td>
              </DataListRow>
            </DataList>
          </div>
          <TaskBlockHoverCard
            :container="taskListScroller"
            :tenant-id="tenantId"
            :project-id="projectId"
            :project-key="projectKey"
            :tenant-display-id="tenantDisplayId"
            :statuses="workflowStatuses"
            :disabled="!showBlockMarks"
            @edit-blocking="openBlockingSection"
            @open-task="onSelectRow"
          />

          <!-- ページネーション（API total 連動のサーバーサイド）。
               List 表示はステータスごとに「もっと見る」で伸ばすのでページャは出さない -->
          <div
            v-if="!isListView"
            class="flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground"
          >
            <div class="flex items-center gap-2">
              <Checkbox
                label="すべて選択"
                hide-label
                :checked="table.getIsAllPageRowsSelected()"
                :indeterminate="isSomePageRowsSelected"
                :on-checked-change="(checked: boolean) => table.toggleAllPageRowsSelected(checked)"
              />
              <span>
                {{ table.getFilteredSelectedRowModel().rows.length }} / {{ taskTotal }} 件選択
              </span>
            </div>
            <Pagination
              label="タスクのページ"
              :page="pagination.pageIndex + 1"
              :page-size="pagination.pageSize"
              :total="fetchedTaskTotal ?? undefined"
              :loading="taskListStatus === 'loading'"
              :on-page-change="(page: number) => table.setPageIndex(page - 1)"
            />
          </div>
        </div>
      </div>
    </template>

    <!-- 詳細は表示形式によらずオーバーレイ -->
    <TaskDetailOverlay
      v-if="overlayRenderedTaskSeqKey"
      :key="overlayRenderedTaskSeqKey"
      :open="!!overlayTaskSeqKey"
      :tenant-display-id="tenantDisplayId"
      :project-key="projectKey"
      :task-id="overlayRenderedTaskSeqKey"
      :focus-blocking-nonce="focusBlockingNonce"
      @open-task="openTaskFromOverlay"
      @open-task-ref="openTaskRefFromOverlay"
      @update:open="onOverlayOpenChange"
    />
  </div>
</template>
