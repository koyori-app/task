import { computed, onScopeDispose, ref, watch, type MaybeRefOrGetter, toValue } from 'vue';
import { useQuery, useQueryClient } from '@tanstack/vue-query';
import { OpenApiVueQueryError } from '@koyori-app/openapi-vue-query';
import { navigate } from 'vike/client/router';

import type { EditableField, MutatingField } from '@/components/tasks/editable-field';
import { useResolvedProjectId } from '@/composables/useResolvedProjectId';
import { useResolvedTenantId } from '@/composables/useResolvedTenantId';
import {
  fetchClient,
  apiClient,
  PROJECT_SETTINGS_STALE_TIME_MS,
  queryErrorStatus,
  TASK_SEARCH_PATH,
} from '@/lib/api-vue-query';
import { isTenantAdmin as isAdminOf } from '@/lib/tenant-permissions';
import { clampProgressPct, localDateInputToIso, taskListHref } from '@/lib/task-display';
import type { components } from '@/generated/api';
import { useMutationPendingFor } from '@/composables/useMutationPendingFor';
import { useOperationStates } from '@/composables/useOperationStates';
import { ACTIVITIES_PATH } from '@/composables/useTaskActivities';
import { forgeOperationScope } from '@/composables/useTaskForge';
import { TASK_RELATIONS_PATH } from '@/composables/useTaskSubtasks';
import { UNSCHEDULED_PATH } from '@/lib/gantt/unscheduled';
import { SCHEDULE_RELATIONS_PATH } from '@/lib/calendar/schedule';
import { invalidateTaskLists, selfCovers, type MutationScope } from '@/lib/task-list-invalidation';
import { trackMutation } from '@/lib/task-mutation-ids';
import type { ProjectUuid, TenantUuid } from '@/lib/api-ids';

export { GET_TASK_PATH } from '@/lib/task-query';
import { GET_TASK_PATH, MY_TASKS_PATH, fetchTask } from '@/lib/task-query';
export const LIST_STATUSES_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/statuses' as const;
const TASK_VISIBILITY_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/visibility' as const;
const TASK_COMMENTS_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/comments' as const;
const LIST_LABELS_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/labels' as const;
const LIST_TASK_TYPES_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/task-types' as const;
// カレンダー（オーバーレイで詳細を開いたまま裏に残る）の帯も同じタスクを持つ
const SCHEDULE_PATH = '/v1/tenants/{tenant_id}/schedule' as const;
/** 更新のあと、一覧のほかに自分で取り直すもの（`invalidateAfterTaskMutation`） */
const TASK_MUTATION_PATHS = [
  TASK_SEARCH_PATH,
  MY_TASKS_PATH,
  ACTIVITIES_PATH,
  TASK_RELATIONS_PATH,
  SCHEDULE_PATH,
  UNSCHEDULED_PATH,
  SCHEDULE_RELATIONS_PATH,
];
/** 削除のあと、一覧のほかに自分で取り直すもの（`invalidateAfterTaskDelete`） */
const TASK_DELETE_PATHS = [
  TASK_SEARCH_PATH,
  MY_TASKS_PATH,
  TASK_RELATIONS_PATH,
  SCHEDULE_PATH,
  UNSCHEDULED_PATH,
  SCHEDULE_RELATIONS_PATH,
];
/** 「保存しました」を出しておく時間（ミリ秒） */
const SAVED_NOTICE_MS = 2000;

type TaskDetail = components['schemas']['TaskDetailResponse'];
type UpdateTaskRequest = components['schemas']['UpdateTaskRequest'];

/** 遅い方の日時を返す。別フィールドの古い応答が後から届いても更新日を巻き戻さない */
function laterIso(current: string, next: string) {
  return Date.parse(next) > Date.parse(current) ? next : current;
}

/**
 * コードポイント順の文字列比較。
 * JS の `<` / `>` は UTF-16 コードユニット順で、サーバ（Rust の `String::cmp` =
 * コードポイント順）と非 BMP 文字（絵文字など）の並びがずれるため、
 * サロゲートペアを 1 文字として比較して両者を一致させる。
 */
function compareStrings(left: string, right: string) {
  const l = Array.from(left);
  const r = Array.from(right);
  const len = Math.min(l.length, r.length);
  for (let i = 0; i < len; i++) {
    const a = l[i].codePointAt(0)!;
    const b = r[i].codePointAt(0)!;
    if (a !== b) return a < b ? -1 : 1;
  }
  return l.length - r.length;
}

/**
 * backend は親の循環（自分自身・子孫を親にする）を 409 `conflict`、消えたタスクを 404 で拒む。
 * 本文が `conflict` 以外の 409 は、ほかの更新と重なってやり直しを使い切ったとき
 */
function parentErrorMessage(error: unknown) {
  const isApiError = error instanceof OpenApiVueQueryError;
  const status = isApiError ? error.response?.status : undefined;
  if (status === 409) {
    const message = isApiError ? (error.error as { message?: unknown } | null)?.message : undefined;
    return message === 'conflict'
      ? '自分自身や子孫のタスクは親にできません'
      : 'ほかの更新と重なりました。もう一度お試しください';
  }
  if (status === 404) return 'タスクが見つかりません。削除された可能性があります';
  return '親タスクの更新に失敗しました';
}

/** 欄の名前。上部の帯では、どの欄の保存が失敗したかを文言に付ける */
const EDITABLE_FIELD_NAMES: Record<EditableField, string> = {
  title: 'タイトル',
  description: '説明',
  progress_pct: '進捗',
  planned_start_on: '開始予定日',
  soft_deadline: 'ソフト期限',
  hard_deadline: 'ハード期限',
};

/** 欄の保存の失敗の文言。欄の横に出す形で返す */
function saveFailureMessage(field: MutatingField, error: unknown) {
  if (field === 'status_id') {
    // 409 には別の理由もありうるので、本文の message で担当者の未完了だけを判定する
    const notDone =
      error instanceof OpenApiVueQueryError &&
      (error.error as { message?: unknown } | null)?.message === 'assignees-not-done';
    return notDone
      ? '担当者全員が完了にするまで完了へ移せません'
      : 'ステータスの更新に失敗しました';
  }
  if (field === 'priority') return '優先度の更新に失敗しました';
  if (field === 'labels') return 'ラベルの更新に失敗しました';
  if (field === 'task_type') return '種別の更新に失敗しました';
  if (field === 'parent_task_id') return parentErrorMessage(error);
  return '更新に失敗しました';
}

// 欄の保存の宛先のキーに入れる通し番号。画面を作り直しても、前の画面の応答待ちと重ならない
let nextSaveSerial = 0;
/** 欄（宛先の接頭辞）ごとの、応答待ちのうち最後に始めた保存の通し番号 */
const latestSaveSerials = new Map<string, number>();

export interface UseTaskDetailParams {
  /** ルートの tenant セグメント（表示ID）。テナント UUID 解決に使う */
  tenantDisplayId: MaybeRefOrGetter<string>;
  /** プロジェクトの key。プロジェクト UUID 解決に使う */
  projectKey: MaybeRefOrGetter<string>;
  /** タスク識別子（URL と同じ seq key 形式。例: "ENG-42"）。空文字なら未取得 */
  taskId: MaybeRefOrGetter<string>;
  /**
   * 削除成功後に呼ばれる（応答までに別のタスクへ移っていれば呼ばない）。省略時は一覧へ遷移する。
   * 分割ビューのペインでは「ペインを閉じる」を渡す。
   */
  onAfterDelete?: (listHref: string) => void;
  /**
   * フィールド保存がサーバへ確定した後に呼ばれる (mutateAsync 成功時)。
   * フルページ詳細はこれを description の保存に使い、+data.ts (サーバの
   * renderDescription) を再実行して描画済み HTML を取り直す —— クライアントで
   * KFM を描画しないための取り直し導線。
   */
  onAfterFieldSaved?: (field: MutatingField) => void;
  /**
   * SSR が表示用 ID から解いた UUID（フルページ詳細の `+data.ts`）。渡すと、テナント一覧・
   * プロジェクト一覧からの解き直しを待たずにタスクの取得を始める。表示用 ID が今の
   * `tenantDisplayId`・`projectKey` と同じときだけ使う。一覧が解けたら一覧の方を使う。
   */
  resolvedIds?: MaybeRefOrGetter<
    | { tenantDisplayId: string; projectKey: string; tenantId: string; projectId: string }
    | null
    | undefined
  >;
}

/**
 * タスク詳細（取得・楽観更新・各フィールド保存・削除）のロジック。
 * フルページ詳細（@taskId/+Page.vue）と一覧の分割ビュー右ペインの両方から使う。
 * 表示は {@link TaskDetailHub} に委譲し、この composable は状態と操作だけを返す。
 */
export function useTaskDetail(params: UseTaskDetailParams) {
  const tenantDisplayId = computed(() => String(toValue(params.tenantDisplayId) ?? ''));
  const projectKey = computed(() => String(toValue(params.projectKey) ?? ''));
  const taskId = computed(() => String(toValue(params.taskId) ?? ''));
  const onAfterDelete = params.onAfterDelete ?? ((href: string) => void navigate(href));

  const queryClient = useQueryClient();

  const seededIds = computed(() => {
    const ids = toValue(params.resolvedIds);
    return ids &&
      ids.tenantDisplayId === tenantDisplayId.value &&
      ids.projectKey === projectKey.value
      ? ids
      : null;
  });
  const {
    tenantId: listedTenantId,
    resolvedTenant,
    isTenantNotFound,
    isResolving: isTenantResolving,
    isError: isTenantResolveError,
  } = useResolvedTenantId(tenantDisplayId);
  const tenantId = computed<TenantUuid | null>(
    () => listedTenantId.value ?? (seededIds.value?.tenantId as TenantUuid | undefined) ?? null,
  );
  const {
    projectId: listedProjectId,
    isProjectNotFound,
    isResolving: isProjectResolving,
    isError: isProjectResolveError,
  } = useResolvedProjectId(tenantId, projectKey);
  const projectId = computed<ProjectUuid | null>(
    () => listedProjectId.value ?? (seededIds.value?.projectId as ProjectUuid | undefined) ?? null,
  );

  const statusError = ref<string | null>(null);
  const priorityError = ref<string | null>(null);
  const labelsError = ref<string | null>(null);
  const taskTypeError = ref<string | null>(null);
  const parentError = ref<string | null>(null);
  // 削除の失敗は宛先ごとに持つ。応答までに移っても、画面を作り直しても、そのタスクを開けば出る
  const operations = useOperationStates();
  const deleteKey = computed(
    () => `${forgeOperationScope(tenantId.value, projectId.value, taskId.value)}delete/`,
  );
  const deleteError = computed(() =>
    operations.state(deleteKey.value)?.status === 'failed' ? 'タスクの削除に失敗しました' : null,
  );
  /** 利用者が削除の失敗を確認したときに消す */
  function dismissDeleteError() {
    operations.dismiss(deleteKey.value);
  }
  // 欄の保存の失敗のうち、見ていない間に届いたもの。そのタスクを次に開いたときに上部の帯で出す
  const saveScope = computed(
    () => `${forgeOperationScope(tenantId.value, projectId.value, taskId.value)}save/`,
  );
  const saveFailures = computed(() => {
    const byField = new Map<MutatingField, string>();
    for (const { key, error } of operations.failures(saveScope.value)) {
      const field = key.slice(saveScope.value.length).split('/')[0] as MutatingField;
      // 同じ欄は後から入った方を採る
      byField.delete(field);
      const name = EDITABLE_FIELD_NAMES[field as EditableField];
      byField.set(field, `${name ? `${name}の` : ''}${saveFailureMessage(field, error)}`);
    }
    return [...byField].map(([field, message]) => ({ field, message }));
  });
  /** 利用者が保存の失敗を確認したときに消す */
  function dismissSaveFailure(field: MutatingField) {
    operations.dismiss(`${saveScope.value}${field}/`);
  }
  const fieldErrors = ref<Partial<Record<EditableField, string>>>({});
  /** 直近に保存が確定したフィールド。一定時間で消える（Hub が「保存しました」を出す） */
  const savedField = ref<MutatingField | null>(null);
  let savedNoticeTimer: ReturnType<typeof setTimeout> | undefined;
  function showSavedNotice(field: MutatingField) {
    if (savedNoticeTimer) clearTimeout(savedNoticeTimer);
    savedField.value = field;
    savedNoticeTimer = setTimeout(() => (savedField.value = null), SAVED_NOTICE_MS);
  }
  function clearSavedNotice() {
    if (savedNoticeTimer) clearTimeout(savedNoticeTimer);
    savedField.value = null;
  }
  onScopeDispose(clearSavedNotice);
  const selectedStatusId = ref('');
  const optimisticTask = ref<Partial<TaskDetail>>({});
  const pendingFieldRevisions = ref<Partial<Record<MutatingField, number>>>({});
  // タスクとフィールドの組で持つ。移った後に完了する mutation も前のタスクのキャッシュへ書くので、
  // 移動時に消すと古い保存で巻き戻してしまい、共有すると別のタスクのリビジョンと比べてしまう
  const appliedFieldRevisions = new Map<string, number>();
  let nextMutationRevision = 0;
  // 別のタスクへ移ったら前のタスクの通知・楽観更新・進行中フラグ・エラーを残さない。
  // 移る前の mutation はリビジョンが pendingFieldRevisions と一致しなくなり、移った先に作用しない。
  // この一致を保つため nextMutationRevision は戻さない
  // taskId は表示用の ID で、別のテナントに同じ値がありうるので 3 つで見る
  // 見ていない間（移った後・画面を閉じた後）に届いた保存の失敗を見分けるため、表示の世代を数える
  let viewGeneration = 0;
  onScopeDispose(() => {
    viewGeneration += 1;
  });
  watch([tenantDisplayId, projectKey, taskId], () => {
    viewGeneration += 1;
    clearSavedNotice();
    optimisticTask.value = {};
    pendingFieldRevisions.value = {};
    statusError.value = null;
    priorityError.value = null;
    labelsError.value = null;
    fieldErrors.value = {};
    parentError.value = null;
    taskTypeError.value = null;
  });

  const taskQueryKey = computed(
    () =>
      [
        'get',
        GET_TASK_PATH,
        {
          params: {
            path: {
              tenant_id: tenantId.value!,
              project_id: projectId.value!,
              id: taskId.value,
            },
          },
        },
      ] as const,
  );

  const taskQuery = useQuery({
    queryKey: taskQueryKey,
    queryFn: ({ signal }) =>
      fetchTask(
        { path: { tenant_id: tenantId.value!, project_id: projectId.value!, id: taskId.value } },
        signal,
      ),
    enabled: computed(() => !!tenantId.value && !!projectId.value && !!taskId.value),
  });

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
    enabled: computed(() => !!tenantId.value && !!projectId.value),
    staleTime: PROJECT_SETTINGS_STALE_TIME_MS,
  });

  watch(
    // 移動先と status_id が同じだと値が変わらないので、前のタスクの選択を残さないよう taskId も見る
    [() => taskQuery.data.value?.status_id, taskId],
    ([statusId]) => {
      if (statusId) selectedStatusId.value = statusId;
    },
    { immediate: true },
  );

  const displayTask = computed(() => {
    const base = taskQuery.data.value;
    if (!base) return null;
    return { ...base, ...optimisticTask.value };
  });

  const fieldUpdating = computed(() => {
    const pending = pendingFieldRevisions.value;
    return {
      title: pending.title !== undefined,
      description: pending.description !== undefined,
      progress_pct: pending.progress_pct !== undefined,
      planned_start_on: pending.planned_start_on !== undefined,
      soft_deadline: pending.soft_deadline !== undefined,
      hard_deadline: pending.hard_deadline !== undefined,
    };
  });

  const statusUpdating = computed(() => pendingFieldRevisions.value.status_id !== undefined);
  const priorityUpdating = computed(() => pendingFieldRevisions.value.priority !== undefined);
  const labelsUpdating = computed(() => pendingFieldRevisions.value.labels !== undefined);
  const taskTypeUpdating = computed(() => pendingFieldRevisions.value.task_type !== undefined);
  const parentUpdating = computed(() => pendingFieldRevisions.value.parent_task_id !== undefined);

  const updateTaskMutation = apiClient.useMutation('put', GET_TASK_PATH);

  const listHref = computed(() => taskListHref(tenantDisplayId.value, projectKey.value));

  /**
   * 更新後に古い内容のまま残るキャッシュを取り直す。
   *
   * 通常一覧と検索結果のほか、履歴も落とす。backend は更新のたびに
   * `task_activities` を積むので、ここで取り直さないとアクティビティ欄だけが
   * 古いまま残る（画面上は更新できているので気づきにくい）。
   */
  function invalidateAfterTaskMutation(scope: MutationScope) {
    return Promise.all([
      invalidateTaskLists(queryClient, scope, { kind: 'project' }),
      queryClient.invalidateQueries({ queryKey: ['get', TASK_SEARCH_PATH] }),
      // My Tasks は詳細をオーバーレイで開くので、閉じても一覧が古いまま残らないよう取り直す
      queryClient.invalidateQueries({ queryKey: ['get', MY_TASKS_PATH] }),
      queryClient.invalidateQueries({ queryKey: ['get', ACTIVITIES_PATH] }),
      queryClient.invalidateQueries({ queryKey: ['get', TASK_RELATIONS_PATH] }),
      queryClient.invalidateQueries({ queryKey: ['get', SCHEDULE_PATH] }),
      // 期間なしの口は別の key なので、予定の key では前方一致しない。日付を全て消すと入る
      queryClient.invalidateQueries({ queryKey: ['get', UNSCHEDULED_PATH] }),
      // ガントの依存の矢印。完了や日付で辺の状態が変わり、関係の相手もここで変わりうる
      queryClient.invalidateQueries({ queryKey: ['get', SCHEDULE_RELATIONS_PATH] }),
    ]);
  }

  /**
   * 削除後。履歴はタスクごと消えるので取り直さない。
   *
   * `invalidateQueries` は表示中のクエリの再取得を待つため、ここで履歴を混ぜると
   * 「消したタスクの履歴を取り終わるまで一覧へ戻れない」ことになる（遷移が遅れる）。
   */
  function invalidateAfterTaskDelete(scope: MutationScope) {
    // 親側で開いているサブタスク一覧も更新する。ただし削除対象自身の relations query も
    // active なため、これを待つと消したタスクの再取得が終わるまで一覧へ戻れない。
    void queryClient.invalidateQueries({ queryKey: ['get', TASK_RELATIONS_PATH] });
    // カレンダーの再取得（全件）も待つと戻りが遅れるので待たない
    void queryClient.invalidateQueries({ queryKey: ['get', SCHEDULE_PATH] });
    void queryClient.invalidateQueries({ queryKey: ['get', UNSCHEDULED_PATH] });
    // 消した課題の関係も消える
    void queryClient.invalidateQueries({ queryKey: ['get', SCHEDULE_RELATIONS_PATH] });
    return Promise.all([
      invalidateTaskLists(queryClient, scope, { kind: 'project' }),
      queryClient.invalidateQueries({ queryKey: ['get', TASK_SEARCH_PATH] }),
      queryClient.invalidateQueries({ queryKey: ['get', MY_TASKS_PATH] }),
    ]);
  }

  const deleteTaskMutation = apiClient.useMutation('delete', GET_TASK_PATH);
  const setTaskVisibilityMutation = apiClient.useMutation('put', TASK_VISIBILITY_PATH, {
    networkMode: 'always',
  });
  // 表示制限の変更の処理中と失敗も宛先ごとに持つ。応答までに移っても、移った先には出さず、戻れば出る
  const visibilityKey = computed(
    () => `${forgeOperationScope(tenantId.value, projectId.value, taskId.value)}visibility/`,
  );
  const visibilityPending = computed(
    () => operations.state(visibilityKey.value)?.status === 'pending',
  );
  const visibilityError = computed(() => {
    const state = operations.state(visibilityKey.value);
    if (state?.status !== 'failed') return null;
    return queryErrorStatus(state.error) === 403
      ? '表示制限を変えられるのは作成者とプロジェクトの Admin 以上だけです。'
      : '表示制限を変更できませんでした。';
  });
  /** 利用者が表示制限の変更の失敗を確認したときに消す */
  function dismissVisibilityError() {
    operations.dismiss(visibilityKey.value);
  }

  /** タスクの表示制限を切り替える。成功で true、失敗と、同じタスクの応答待ちで false。 */
  async function setTaskVisibility(membersOnly: boolean): Promise<boolean> {
    if (!tenantId.value || !projectId.value || !taskId.value) return false;
    const scope = { tenantId: tenantId.value, projectId: projectId.value };
    const path = { tenant_id: scope.tenantId, project_id: scope.projectId, id: taskId.value };
    let changed = false;
    await operations.run(visibilityKey.value, async () => {
      await setTaskVisibilityMutation.mutateAsync({
        params: { path },
        body: { members_only: membersOnly },
      });
      changed = true;
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ['get', GET_TASK_PATH] }),
        queryClient.invalidateQueries({ queryKey: ['get', ACTIVITIES_PATH] }),
        queryClient.invalidateQueries({ queryKey: ['get', TASK_COMMENTS_PATH] }),
        invalidateTaskLists(queryClient, scope, { kind: 'project' }),
      ]);
    });
    return changed;
  }

  function rollbackOptimistic(field: MutatingField, revision: number, error: unknown) {
    if (pendingFieldRevisions.value[field] !== revision) return;

    const nextOptimistic = { ...optimisticTask.value };
    delete nextOptimistic[field];
    optimisticTask.value = nextOptimistic;
    const nextPending = { ...pendingFieldRevisions.value };
    delete nextPending[field];
    pendingFieldRevisions.value = nextPending;

    const message = saveFailureMessage(field, error);
    if (field === 'status_id') {
      statusError.value = message;
      const currentStatusId = taskQuery.data.value?.status_id;
      if (currentStatusId) selectedStatusId.value = currentStatusId;
    } else if (field === 'priority') priorityError.value = message;
    else if (field === 'labels') labelsError.value = message;
    else if (field === 'task_type') taskTypeError.value = message;
    else if (field === 'parent_task_id') parentError.value = message;
    else fieldErrors.value = { ...fieldErrors.value, [field]: message };
  }

  // 状態か進捗を保存中のタスク（開始時の query key ごと）。状態を変えると backend が進捗も
  // 書き換えうるので、2 つが重なると、送った順だけではどちらの値が残ったか決まらない
  const savingProgress = new Map<
    string,
    { pending: number; fields: Set<MutatingField>; refetch: boolean }
  >();

  /**
   * 状態か進捗の保存を数え始める。返す関数を保存が終わったら呼ぶ（`uncertain` は、確定したか
   * 分からない失敗）。重なった保存が全部終わったら、詳細を取り直して確定値に揃える。
   */
  function trackProgressSave(field: MutatingField, queryKey: typeof taskQueryKey.value) {
    if (field !== 'status_id' && field !== 'progress_pct') return null;
    const key = JSON.stringify(queryKey);
    const saving = savingProgress.get(key) ?? { pending: 0, fields: new Set(), refetch: false };
    savingProgress.set(key, saving);
    saving.pending += 1;
    saving.fields.add(field);
    return (uncertain: boolean) => {
      saving.pending -= 1;
      // 保存が終わったときに続いている取得は、確定前に読んだ古い値を後から書きうる
      if (uncertain || queryClient.isFetching({ queryKey }) > 0) saving.refetch = true;
      if (saving.pending > 0) return;
      savingProgress.delete(key);
      if (saving.refetch || saving.fields.size > 1) {
        void queryClient.invalidateQueries({ queryKey });
      }
    };
  }

  function applyMutationSuccess(
    field: MutatingField,
    revision: number,
    data: TaskDetail,
    // mutation 開始時点の key。ペイン切替後の完了でも対象タスクのキャッシュに書くための固定値
    queryKey: typeof taskQueryKey.value,
  ) {
    const { project_id, id } = queryKey[2].params.path;
    const isNewer = (name: MutatingField) => {
      const appliedKey = `${project_id}/${id}:${name}`;
      if (revision <= (appliedFieldRevisions.get(appliedKey) ?? 0)) return false;
      appliedFieldRevisions.set(appliedKey, revision);
      return true;
    };
    if (isNewer(field)) {
      // 完了時に進捗を 100% にするプロジェクトでは、状態の応答に進捗の確定値が載る。
      // 後から送った進捗の応答を先に反映していれば、そちらを残す
      const takesProgress = field === 'status_id' && isNewer('progress_pct');
      // 状態を変えると backend が completed_at も書き換える（完了へ移れば入り、出れば空になる）。
      // 期限の遅れはこれで数えるので、状態と一緒に応答から取る。
      // 完了から戻すと backend が担当者ごとの完了も全員分消すので、assignees も応答から取る
      // （古いままだと「全員完了」と表示され、完了へ戻す操作が 409 になる）
      queryClient.setQueryData<TaskDetail | null>(queryKey, (current) =>
        current
          ? {
              ...current,
              [field]: data[field],
              updated_at: laterIso(current.updated_at, data.updated_at),
              ...(field === 'status_id' && {
                completed_at: data.completed_at,
                assignees: data.assignees,
              }),
              ...(takesProgress && { progress_pct: data.progress_pct }),
            }
          : data,
      );
    }

    if (pendingFieldRevisions.value[field] !== revision) return;

    const nextOptimistic = { ...optimisticTask.value };
    delete nextOptimistic[field];
    optimisticTask.value = nextOptimistic;
    const nextPending = { ...pendingFieldRevisions.value };
    delete nextPending[field];
    pendingFieldRevisions.value = nextPending;

    if (field === 'status_id') {
      statusError.value = null;
      if (data.status_id) selectedStatusId.value = data.status_id;
    } else if (field === 'priority') {
      priorityError.value = null;
    } else if (field === 'labels') {
      labelsError.value = null;
    } else if (field === 'task_type') {
      taskTypeError.value = null;
    } else if (field === 'parent_task_id') {
      parentError.value = null;
    } else {
      fieldErrors.value = { ...fieldErrors.value, [field]: undefined };
    }
    // 古いリビジョンの完了（上の早期 return）では出さない。
    // オーバーレイは別のタスクへ移っても同じインスタンスなので、移る前のタスクの保存も出さない
    if (queryKey === taskQueryKey.value) showSavedNotice(field);
  }

  function mutateTask(
    body: UpdateTaskRequest,
    optimistic: Partial<TaskDetail>,
    field: MutatingField,
  ) {
    if (!tenantId.value || !projectId.value || !taskId.value) return;

    const revision = ++nextMutationRevision;
    optimisticTask.value = { ...optimisticTask.value, ...optimistic };
    pendingFieldRevisions.value = { ...pendingFieldRevisions.value, [field]: revision };
    if (field === 'status_id') statusError.value = null;
    else if (field === 'priority') priorityError.value = null;
    else if (field === 'labels') labelsError.value = null;
    else if (field === 'task_type') taskTypeError.value = null;
    else if (field === 'parent_task_id') parentError.value = null;
    else fieldErrors.value = { ...fieldErrors.value, [field]: undefined };
    if (savedField.value === field) savedField.value = null;

    // mutate() のコールバックは observer の unmount（分割ビューのペイン切替）で
    // 破棄されるため、unmount 後も完走する mutateAsync の Promise 側で
    // キャッシュ更新と invalidate を行う。query key も開始時点で固定する。
    const queryKey = taskQueryKey.value;
    const scope = { tenantId: tenantId.value, projectId: projectId.value };
    // ステータスの変更は要求に変更の ID を付け、同じ変更の SSE の合図で一覧を取り直さない
    const tracked =
      field === 'status_id'
        ? trackMutation(scope.projectId, selfCovers(TASK_MUTATION_PATHS))
        : null;
    const generation = viewGeneration;
    const progressSaved = trackProgressSave(field, queryKey);
    const savePrefix = `${saveScope.value}${field}/`;
    const serial = ++nextSaveSerial;
    // 保存し直したら、その欄の古い失敗は消す
    operations.dismiss(savePrefix);
    latestSaveSerials.set(savePrefix, serial);
    const request = updateTaskMutation.mutateAsync({
      params: {
        path: {
          tenant_id: scope.tenantId,
          project_id: scope.projectId,
          id: taskId.value,
        },
      },
      body,
      ...(tracked && { headers: tracked.next() }),
    });
    // 見ていない間に届いた失敗だけを置き場に残す。見ている間の失敗は欄の横に出る。
    // 渡すのは要求だけ。成功した後の取り直しの例外を、保存の失敗として出さない
    void operations.run(`${savePrefix}${serial}/`, () =>
      request.then(
        () => {
          if (latestSaveSerials.get(savePrefix) === serial) latestSaveSerials.delete(savePrefix);
        },
        (error: unknown) => {
          // 同じ欄でより新しい保存が始まっていれば（成功していても）、古い保存の失敗は出さない
          if (latestSaveSerials.get(savePrefix) !== serial) return;
          latestSaveSerials.delete(savePrefix);
          if (generation !== viewGeneration) throw error;
        },
      ),
    );
    request
      .then((data: TaskDetail) => {
        applyMutationSuccess(field, revision, data, queryKey);
        progressSaved?.(false);
        // 古い revision の成功でも一覧は取り直す（revision は表示の更新だけを決める）
        void invalidateAfterTaskMutation(scope);
        tracked?.done();
        // 親の変更は元の親と新しい親にも及ぶので、タスク本体も prefix 一致で取り直す
        if (field === 'parent_task_id') {
          void queryClient.invalidateQueries({ queryKey: ['get', GET_TASK_PATH] });
        }
        params.onAfterFieldSaved?.(field);
      })
      .catch((error: unknown) => {
        progressSaved?.(!(error instanceof OpenApiVueQueryError));
        if (tracked) {
          tracked.fail();
          // 通信が切れた（確定したか分からない）ときは、成功と同じ範囲を取り直す
          if (!(error instanceof OpenApiVueQueryError)) void invalidateAfterTaskMutation(scope);
        }
        rollbackOptimistic(field, revision, error);
        // ラベルは task.labels 全量を送るため、削除済みラベルが混ざると 400 になる。
        // タスクとラベル一覧を再取得して古いキャッシュを解消し、再操作できる状態に戻す
        if (field === 'labels') {
          void queryClient.invalidateQueries({ queryKey });
          void queryClient.invalidateQueries({ queryKey: ['get', LIST_LABELS_PATH] });
        }
        // 消された種別を選ぶと 404 になる。タスクと候補を取り直して、選べる種別を直す
        if (field === 'task_type') {
          void queryClient.invalidateQueries({ queryKey });
          void queryClient.invalidateQueries({ queryKey: ['get', LIST_TASK_TYPES_PATH] });
        }
      });
  }

  function onStatusChange(nextStatusId: string) {
    if (!taskQuery.data.value) return;
    if (nextStatusId === taskQuery.data.value.status_id) return;

    selectedStatusId.value = nextStatusId;
    mutateTask({ status_id: nextStatusId }, { status_id: nextStatusId }, 'status_id');
  }

  function onPriorityChange(nextPriority: TaskDetail['priority']) {
    const current = taskQuery.data.value;
    if (!current || nextPriority === current.priority) return;
    mutateTask({ priority: nextPriority }, { priority: nextPriority }, 'priority');
  }

  /** `null` で種別を外す。API は値と clear フラグを別に持つ */
  function onTaskTypeChange(taskTypeId: string | null) {
    const current = taskQuery.data.value;
    if (!current || taskTypeId === (current.task_type?.id ?? null)) return;
    // 候補に無い ID（候補の取得前や、別の画面で消された種別）は楽観表示を作れないので、応答を待つ
    const next = taskTypeId
      ? (taskTypesQuery.data.value ?? []).find((taskType) => taskType.id === taskTypeId)
      : null;
    mutateTask(
      taskTypeId ? { task_type_id: taskTypeId } : { clear_task_type_id: true },
      next === undefined ? {} : { task_type: next },
      'task_type',
    );
  }

  function onSaveTitle(value: string) {
    const current = taskQuery.data.value;
    if (!current || value === current.title) return;
    mutateTask({ title: value }, { title: value }, 'title');
  }

  /**
   * 説明の保存。前後の空白は削る。ただし `preserveWhitespace` では削らない
   * （チェックボックスの切り替えは 1 字だけを替える操作で、先頭の字下げを削るとリストの入れ子が変わる）
   */
  function onSaveDescription(value: string | null, options?: { preserveWhitespace?: boolean }) {
    const current = taskQuery.data.value;
    if (!current) return;
    const normalized = options?.preserveWhitespace ? (value ?? '') : (value?.trim() ?? '');
    const currentDescription = current.description ?? '';
    if (normalized === currentDescription) return;

    const body: UpdateTaskRequest = normalized
      ? { description: normalized }
      : { clear_description: true };
    mutateTask(body, { description: normalized || null }, 'description');
  }

  function onSaveProgressPct(value: number) {
    const current = taskQuery.data.value;
    if (!current) return;
    const next = clampProgressPct(value);
    if (next === current.progress_pct) return;
    mutateTask({ progress_pct: next }, { progress_pct: next }, 'progress_pct');
  }

  /** `YYYY-MM-DD` のまま送る。Date を通すとタイムゾーンで日付がずれる */
  function onSavePlannedStartOn(value: string | null) {
    const current = taskQuery.data.value;
    if (!current) return;
    if (!value) {
      if (!current.planned_start_on) return;
      mutateTask({ clear_planned_start_on: true }, { planned_start_on: null }, 'planned_start_on');
      return;
    }
    if (value === current.planned_start_on) return;
    mutateTask({ planned_start_on: value }, { planned_start_on: value }, 'planned_start_on');
  }

  function onSaveSoftDeadline(value: string | null) {
    const current = taskQuery.data.value;
    if (!current) return;

    if (!value) {
      if (!current.soft_deadline) return;
      mutateTask({ clear_soft_deadline: true }, { soft_deadline: null }, 'soft_deadline');
      return;
    }

    const iso = localDateInputToIso(value);
    if (iso === current.soft_deadline) return;
    mutateTask({ soft_deadline: iso }, { soft_deadline: iso }, 'soft_deadline');
  }

  function onSaveHardDeadline(value: string | null) {
    const current = taskQuery.data.value;
    if (!current) return;

    if (!value) {
      if (!current.hard_deadline) return;
      mutateTask({ clear_hard_deadline: true }, { hard_deadline: null }, 'hard_deadline');
      return;
    }

    const iso = localDateInputToIso(value);
    if (iso === current.hard_deadline) return;
    mutateTask({ hard_deadline: iso }, { hard_deadline: iso }, 'hard_deadline');
  }

  function onSaveLabels(labelIds: string[]) {
    const current = taskQuery.data.value;
    if (!current) return;
    const currentIds = current.labels.map((label) => label.id).sort();
    const nextIds = [...labelIds].sort();
    if (currentIds.length === nextIds.length && currentIds.every((id, i) => id === nextIds[i])) {
      return;
    }
    // 楽観値の出所は送信集合と揃える。projectLabels は task.labels より古いことがあるため、
    // 一覧だけを見ると既に付いているラベルが楽観描画から落ちて一瞬消えて見える。
    // 一覧を優先しつつ（名前の変更は一覧側が新しい）、欠けている分は task.labels で補う
    const known = new Map(current.labels.map((label) => [label.id, label]));
    for (const label of labelsQuery.data.value ?? []) {
      known.set(label.id, label);
    }
    // サーバレスポンスと同じ名前順（同名時は ID 順）に揃える
    const chosen = labelIds
      .map((id) => known.get(id))
      .filter((label) => label !== undefined)
      .sort(
        (left, right) => compareStrings(left.name, right.name) || compareStrings(left.id, right.id),
      );
    mutateTask({ label_ids: labelIds }, { labels: chosen }, 'labels');
  }

  /** `null` で親を外す。API は値と clear フラグを別に持つ */
  function onChangeParent(parentTaskId: string | null) {
    const current = taskQuery.data.value;
    if (!current || parentTaskId === (current.parent_task_id ?? null)) return;
    mutateTask(
      parentTaskId ? { parent_task_id: parentTaskId } : { clear_parent_task_id: true },
      { parent_task_id: parentTaskId },
      'parent_task_id',
    );
  }

  function confirmDelete() {
    if (!tenantId.value || !projectId.value || !taskId.value) return;
    // 要求の時点のタスクのキー。応答までに別のタスクを開いても、そちらを消さない
    const scope = { tenantId: tenantId.value, projectId: projectId.value };
    const queryKey = taskQueryKey.value;
    const deletedPath = queryKey[2].params.path;
    // 元のタスクへ戻っていれば同じとみなすため、キーの配列の同一性ではなく ID で比べる
    const isCurrentTask = () =>
      tenantId.value === deletedPath.tenant_id &&
      projectId.value === deletedPath.project_id &&
      taskId.value === deletedPath.id;
    void operations.run(deleteKey.value, async () => {
      // 消したタスク自身の詳細は合図で読み直さない（他のタスクの詳細は合図で取り直す）
      const tracked = trackMutation(
        scope.projectId,
        selfCovers(TASK_DELETE_PATHS, (key) => {
          const path = (key[2] as (typeof queryKey)[2] | undefined)?.params?.path;
          return (
            key[1] === GET_TASK_PATH &&
            path?.tenant_id === deletedPath.tenant_id &&
            path.project_id === deletedPath.project_id &&
            path.id === deletedPath.id
          );
        }),
      );
      const finish = async () => {
        queryClient.removeQueries({ queryKey, exact: true });
        const refresh = invalidateAfterTaskDelete(scope);
        tracked.done();
        await refresh;
        if (isCurrentTask()) onAfterDelete(listHref.value);
      };
      try {
        await deleteTaskMutation.mutateAsync({
          params: { path: { ...deletedPath } },
          headers: tracked.next(),
        });
      } catch (error) {
        tracked.fail();
        if (!(error instanceof OpenApiVueQueryError)) void invalidateAfterTaskDelete(scope);
        throw error;
      }
      // 待たない。削除の後の取り直しや移動の例外を、削除の失敗として出さない
      void finish();
    });
  }

  const isLoading = computed(
    () =>
      // SSR が解いた UUID があれば、一覧の解決を待たない
      (!seededIds.value && (isTenantResolving.value || isProjectResolving.value)) ||
      taskQuery.isLoading.value ||
      statusesQuery.isLoading.value,
  );

  const isError = computed(
    () =>
      isTenantResolveError.value ||
      isProjectResolveError.value ||
      taskQuery.isError.value ||
      statusesQuery.isError.value,
  );

  const isNotFound = computed(
    () =>
      isTenantNotFound.value ||
      isProjectNotFound.value ||
      (taskQuery.isSuccess.value && taskQuery.data.value === null),
  );

  return {
    // 解決済み ID（消費側で必要になれば使う）
    tenantId,
    projectId,
    /** 見ている人がオーナーまたはテナント Admin か。他人のコメントの削除・添付の解除を出すかに使う */
    isTenantAdmin: computed(() => isAdminOf(resolvedTenant.value)),
    // Hub バインド用
    displayTask,
    statuses: computed(() => statusesQuery.data.value ?? []),
    projectLabels: computed(() => labelsQuery.data.value ?? []),
    projectLabelsLoading: computed(() => labelsQuery.isLoading.value),
    projectLabelsError: computed(() => labelsQuery.isError.value),
    /** 未取得（読み込み中・失敗）は undefined。Hub は表示のみにする */
    projectTaskTypes: computed(() => taskTypesQuery.data.value),
    taskTypeUpdating,
    taskTypeError,
    onTaskTypeChange,
    selectedStatusId,
    statusUpdating,
    statusError,
    priorityUpdating,
    priorityError,
    onPriorityChange,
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
    // 操作
    onStatusChange,
    onSaveTitle,
    onSaveDescription,
    onSaveProgressPct,
    onSavePlannedStartOn,
    onSaveSoftDeadline,
    onSaveHardDeadline,
    onSaveLabels,
    onChangeParent,
    // 表示制限（メンバーのみ）
    canManageVisibility: computed(() => taskQuery.data.value?.can_manage_visibility === true),
    visibilityPending,
    visibilityError,
    dismissVisibilityError,
    setTaskVisibility,
    // 削除
    deleteError,
    dismissDeleteError,
    // 見ていない間に届いた保存の失敗
    saveFailures,
    dismissSaveFailure,
    deletePending: useMutationPendingFor(
      ['delete', GET_TASK_PATH],
      () => taskQueryKey.value[2].params.path,
    ),
    confirmDelete,
    // ナビゲーション
    listHref,
  };
}
