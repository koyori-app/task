import { useQueryClient } from '@tanstack/vue-query';
import { computed, ref, toValue, type MaybeRefOrGetter } from 'vue';

import { fetchClient } from '@/lib/api-vue-query';
import type { components } from '@/generated/api';
import { SIMILAR_TASKS_PATH } from '@/composables/useSimilarTasks';
import { ACTIVITIES_PATH } from '@/composables/useTaskActivities';
import { TASK_RELATIONS_PATH } from '@/composables/useTaskSubtasks';
import { UNSCHEDULED_PATH } from '@/lib/gantt/unscheduled';
import { SCHEDULE_RELATIONS_PATH } from '@/lib/calendar/schedule';
import { trackMutation } from '@/lib/task-mutation-ids';

const GET_TASK_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}' as const;
const LIST_TASKS_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/tasks' as const;
const TASK_SEARCH_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/search' as const;
// カレンダー（オーバーレイで詳細を開いたまま裏に残る）の帯も同じタスクを持つ
const SCHEDULE_PATH = '/v1/tenants/{tenant_id}/schedule' as const;
const ASSIGNEES_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/assignees' as const;
const ASSIGNEE_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/assignees/{user_id}' as const;
const COMMENTS_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/comments' as const;
/** 1 行の更新のあと、一覧のほかに全部落とすもの */
const ROW_EDIT_PATHS = [
  TASK_SEARCH_PATH,
  GET_TASK_PATH,
  TASK_RELATIONS_PATH,
  SIMILAR_TASKS_PATH,
  ACTIVITIES_PATH,
  SCHEDULE_PATH,
  UNSCHEDULED_PATH,
  SCHEDULE_RELATIONS_PATH,
] as const;

type TaskResponse = components['schemas']['TaskResponse'];
type UpdateTaskRequest = components['schemas']['UpdateTaskRequest'];
/** 送信を始めた時点のテナントとプロジェクト。応答を待つ間に画面が移っても、送った先を使う */
type Scope = { tenantId: string; projectId: string };
type ListKeyParams = {
  params?: {
    path?: { tenant_id?: string; project_id?: string };
    query?: { status_id?: string; parent_task_id?: string };
  };
};

/**
 * 1 行の更新で中身が変わりうる一覧か。キャッシュにその行があるかでは決めない
 * （条件へ新しく入る行と、ページの境界を越えて動く行があるため）。
 * - 親を指定した一覧（サブタスクの枝）は、その行の親の枝だけ
 * - ステータスを指定した一覧（グループ）は、その行の旧・新のステータスだけ
 * - どちらも無い一覧（Table・隠したブロックの数など）と、`statusIds` が null のときは、同じプロジェクトなら全部
 */
export function isListAffected(
  key: readonly unknown[],
  scope: Scope,
  parentTaskId: string | null | undefined,
  statusIds: readonly string[] | null,
) {
  const params = (key[2] as ListKeyParams | undefined)?.params;
  if (!params?.path) return true;
  if (params.path.tenant_id !== scope.tenantId || params.path.project_id !== scope.projectId) {
    return false;
  }
  if (!statusIds) return true;
  if (params.query?.parent_task_id) return params.query.parent_task_id === parentTaskId;
  if (params.query?.status_id) return statusIds.includes(params.query.status_id);
  return true;
}

/** 一覧のキャッシュ（配列・`tasks`・infinite の `pages[].tasks`）にある同じ行を応答で置き換える */
function replaceTask(data: unknown, updated: TaskResponse): unknown {
  const swap = (tasks: TaskResponse[]) =>
    tasks.some((task) => task.id === updated.id)
      ? tasks.map((task) => (task.id === updated.id ? { ...task, ...updated } : task))
      : tasks;
  if (Array.isArray(data)) return swap(data);
  if (!data || typeof data !== 'object') return data;
  const list = data as { tasks?: TaskResponse[]; pages?: { tasks?: TaskResponse[] }[] };
  if (list.pages) {
    return {
      ...list,
      pages: list.pages.map((page) => (page.tasks ? { ...page, tasks: swap(page.tasks) } : page)),
    };
  }
  return list.tasks ? { ...list, tasks: swap(list.tasks) } : data;
}

/** 一覧の行から直接変えられる項目。詳細を開かずに済ませたいものだけを載せる。 */
export type TaskRowField = 'status_id' | 'priority' | 'soft_deadline' | 'label_ids' | 'assignees';

type AssigneeChange = { userId: string; checked: boolean };

/** 作成時にその場で決められる項目。未指定は API の既定に任せる。 */
export type CreateTaskInput = {
  title: string;
  statusId: string;
  assigneeIds?: string[];
  softDeadline?: string | null;
  priority?: TaskResponse['priority'] | null;
  labelIds?: string[];
};

export type TaskRowMutationsParams = {
  tenantId: MaybeRefOrGetter<string | null | undefined>;
  projectId: MaybeRefOrGetter<string | null | undefined>;
};

/**
 * 一覧の行からタスクを直接更新する。
 *
 * 詳細画面の {@link useTaskDetail} は「1 タスクを開いている」前提でキャッシュを
 * 持つのに対し、こちらは一覧の任意の行を対象にするので別に用意する。楽観更新は
 * 行数分の巻き戻しを持つ必要があって割に合わないため、飛行中は行側で操作を止め
 * （`pendingField` を見て disabled にする）、確定したら応答で行を置き換えて、
 * その行が出入りしうる一覧だけを取り直す。取り直しは待たない（失敗は query 側に残る）。
 */
export function useTaskRowMutations(params: TaskRowMutationsParams) {
  const queryClient = useQueryClient();
  const tenantId = computed(() => toValue(params.tenantId) ?? '');
  const projectId = computed(() => toValue(params.projectId) ?? '');

  /** 更新中のタスク ID → 項目。行はこれを見て操作を止める。 */
  const pending = ref<Record<string, TaskRowField | undefined>>({});
  /** 直近の失敗。行の下に出す。 */
  const errors = ref<Record<string, string | undefined>>({});
  //
  // 飛行中の管理は対象単位で持つ。1 件しか持たないと、行 A の送信中に行 B から
  // 送ったぶんが「押せるのに何も起きない」形で落ちる（無効化は対象単位なので
  // B のボタンは押せてしまう）。
  /** コメント送信中のタスク ID。行のコメント欄はこれを見て送信を止める。 */
  const commentPendingTaskIds = ref<Record<string, boolean>>({});
  /** 追加中のグループ。二重送信を止める。 */
  const creatingStatusIds = ref<Record<string, boolean>>({});
  /** グループごとの作成失敗。追加行の下に出す。 */
  const createErrors = ref<Record<string, string | undefined>>({});
  /** 送信中の担当者の変更（タスク ID ごと）。 */
  const assigneeChanges = new Map<string, AssigneeChange[]>();

  function currentScope(): Scope {
    return { tenantId: tenantId.value, projectId: projectId.value };
  }

  function pathParams(scope: Scope, taskId: string) {
    return { tenant_id: scope.tenantId, project_id: scope.projectId, id: taskId };
  }

  function invalidateLists() {
    // 一覧・検索・詳細の 3 つが同じタスクを持つので、まとめて取り直す。
    // 一覧はグループごとに別クエリなので prefix 一致で全部落とす
    return Promise.all([
      queryClient.invalidateQueries({ queryKey: ['get', LIST_TASKS_PATH] }),
      queryClient.invalidateQueries({ queryKey: ['get', TASK_SEARCH_PATH] }),
      queryClient.invalidateQueries({ queryKey: ['get', GET_TASK_PATH] }),
      queryClient.invalidateQueries({ queryKey: ['get', TASK_RELATIONS_PATH] }),
      // 詳細の「似ているタスク」の行もステータスを持つ
      queryClient.invalidateQueries({ queryKey: ['get', SIMILAR_TASKS_PATH] }),
      // 履歴も backend が積むので落とす（詳細のアクティビティ欄が古いまま残る）
      queryClient.invalidateQueries({ queryKey: ['get', ACTIVITIES_PATH] }),
      queryClient.invalidateQueries({ queryKey: ['get', SCHEDULE_PATH] }),
      queryClient.invalidateQueries({ queryKey: ['get', UNSCHEDULED_PATH] }),
      queryClient.invalidateQueries({ queryKey: ['get', SCHEDULE_RELATIONS_PATH] }),
    ]);
  }

  /**
   * 1 行の更新のあとに取り直す。一覧はその行が出入りしうるものだけに絞る。
   * 履歴・予定・検索・詳細などは従来どおり全部落とす。
   * ブロック関係を持つ行のステータスが変わると、相手の行の「ブロック中」も変わるので、
   * そのプロジェクトの一覧を全部落とす（ブロック関係は同じプロジェクトの中にしか張れない）。
   */
  function rowEditLists(scope: Scope, task: TaskResponse, statusIds: string[]) {
    const related =
      statusIds.length > 1 && (!!task.blockers?.length || (task.blocking_count ?? 0) > 0);
    return (key: readonly unknown[]) =>
      isListAffected(key, scope, task.parent_task_id, related ? null : statusIds);
  }

  function invalidateAfterRowEdit(scope: Scope, task: TaskResponse, statusIds: string[]) {
    const listAffected = rowEditLists(scope, task, statusIds);
    return Promise.all([
      queryClient.invalidateQueries({
        queryKey: ['get', LIST_TASKS_PATH],
        predicate: (query) => listAffected(query.queryKey),
      }),
      ...ROW_EDIT_PATHS.map((path) => queryClient.invalidateQueries({ queryKey: ['get', path] })),
    ]);
  }

  /**
   * 行の更新の合図（SSE）のうち、`invalidateAfterRowEdit` が取り直すキー。
   * ここに入らないキー（コメント・添付など）は合図を受けて取り直す
   */
  function rowEditCovers(scope: Scope, task: TaskResponse, statusIds: string[]) {
    const listAffected = rowEditLists(scope, task, statusIds);
    return (key: readonly unknown[]) =>
      key[1] === LIST_TASKS_PATH
        ? listAffected(key)
        : (ROW_EDIT_PATHS as readonly unknown[]).includes(key[1]);
  }

  /**
   * 行の 1 項目を送る。`action` が更新後のタスクを返したら一覧の行をそれで置き換え、
   * 取り直しを待たずに行の操作を戻す（置き換えた行から次の編集を組み立てられる）。
   * 行を返さない更新（担当者）と、行がグループを移るステータスの変更は、取り直しが済むまで
   * 行を止めておく（DnD は確定を待って一覧を引き直すので、先に戻すと行が元の群へ一度戻る）。
   * 要求には `headers()` で変更の ID を付ける。同じ変更の SSE の合図は、ここで取り直すキーを飛ばす。
   */
  async function run(
    task: TaskResponse,
    field: TaskRowField,
    action: (scope: Scope, headers: () => Record<string, string>) => Promise<TaskResponse | void>,
    statusIds: string[] = [task.status_id],
  ) {
    const taskId = task.id;
    if (!tenantId.value || !projectId.value) return;
    if (pending.value[taskId]) return;
    const scope = currentScope();
    pending.value = { ...pending.value, [taskId]: field };
    errors.value = { ...errors.value, [taskId]: undefined };
    const mutation = trackMutation(scope.projectId, rowEditCovers(scope, task, statusIds));
    try {
      const updated = await action(scope, () => mutation.next());
      const settled = field !== 'status_id' && updated?.id === taskId ? updated : null;
      if (settled) {
        queryClient.setQueriesData({ queryKey: ['get', LIST_TASKS_PATH] }, (data: unknown) =>
          replaceTask(data, settled),
        );
      }
      const refresh = invalidateAfterRowEdit(scope, task, statusIds);
      mutation.done();
      if (!settled) await refresh;
    } catch (error) {
      mutation.fail();
      // 失敗は行の下に出すだけ。ここで throw すると一覧全体がエラー表示になる
      const notDone = (error as { message?: unknown } | null)?.message === 'assignees-not-done';
      errors.value = {
        ...errors.value,
        [taskId]: notDone ? '担当者全員が完了にするまで完了へ移せません' : '更新に失敗しました',
      };
    } finally {
      const next = { ...pending.value };
      delete next[taskId];
      pending.value = next;
    }
  }

  async function patchTask(
    scope: Scope,
    taskId: string,
    body: UpdateTaskRequest,
    headers: Record<string, string>,
  ) {
    const { data, error } = await fetchClient.PUT(GET_TASK_PATH, {
      params: { path: pathParams(scope, taskId) },
      body,
      headers,
    });
    if (error) throw error;
    return data as TaskResponse | undefined;
  }

  function setStatus(task: TaskResponse, statusId: string) {
    if (task.status_id === statusId) return Promise.resolve();
    return run(
      task,
      'status_id',
      (scope, headers) => patchTask(scope, task.id, { status_id: statusId }, headers()),
      [task.status_id, statusId],
    );
  }

  function setPriority(task: TaskResponse, priority: TaskResponse['priority']) {
    if (task.priority === priority) return Promise.resolve();
    return run(task, 'priority', (scope, headers) =>
      patchTask(scope, task.id, { priority }, headers()),
    );
  }

  /** `null` で期限を外す。API は値と clear フラグを別に持つ。 */
  function setSoftDeadline(task: TaskResponse, iso: string | null) {
    return run(task, 'soft_deadline', (scope, headers) =>
      patchTask(
        scope,
        task.id,
        iso ? { soft_deadline: iso } : { clear_soft_deadline: true },
        headers(),
      ),
    );
  }

  /**
   * ラベルの付け外し。
   *
   * 現在の集合はタスク自身の `labels` から取る。プロジェクトのラベル一覧は別キャッシュで
   * 古いことがあり、そちらと交差を取ると「一覧に無い = 削除済み」と誤って引き算してしまう
   * （TaskDetailHub の toggleLabel と同じ理由）。
   */
  function toggleLabel(task: TaskResponse, labelId: string, checked: boolean) {
    const current = task.labels.map((label) => label.id);
    if (checked === current.includes(labelId)) return Promise.resolve();
    const next = checked ? [...current, labelId] : current.filter((id) => id !== labelId);
    return run(task, 'label_ids', (scope, headers) =>
      patchTask(scope, task.id, { label_ids: next }, headers()),
    );
  }

  async function sendAssigneeChange(
    scope: Scope,
    taskId: string,
    { userId, checked }: AssigneeChange,
    headers: Record<string, string>,
  ) {
    if (checked) {
      const { error } = await fetchClient.POST(ASSIGNEES_PATH, {
        params: { path: pathParams(scope, taskId) },
        headers,
        // role はタスク作成時と同じ既定値。レビュアー等の役割はこの口で扱わない
        body: { user_id: userId, role: 'assignee' },
      });
      if (error) throw error;
      return;
    }
    const { error } = await fetchClient.DELETE(ASSIGNEE_PATH, {
      params: { path: { ...pathParams(scope, taskId), user_id: userId } },
      headers,
    });
    if (error) throw error;
  }

  /**
   * 担当者の付け外し。担当は複数持てるので、入れ替えではなく 1 人ずつ足す/外す。
   *
   * `UpdateTaskRequest` に assignees が無く専用の口しかないため、追加は POST、
   * 解除は DELETE を叩く。部署・チームを選ぶと同じ tick に複数来るので、送信中の
   * タスクへの変更は `run` に落とされる前に受け、同じ送信の続きとして順に送る。
   *
   * 1 人の失敗で止めない（残りの人は付けられる）。通った人は保存済みなので、失敗でも
   * 取り直す。取り直さないと、画面は保存の前に戻ったまま、同じ人を足し直して 409 になる。
   */
  function toggleAssignee(task: TaskResponse, userId: string, checked: boolean) {
    const currentIds = task.assignees.map((assignee) => assignee.user.id);
    if (checked === currentIds.includes(userId)) return Promise.resolve();

    const sending = assigneeChanges.get(task.id);
    if (sending) {
      sending.push({ userId, checked });
      return Promise.resolve();
    }
    const changes = [{ userId, checked }];
    assigneeChanges.set(task.id, changes);
    return run(task, 'assignees', async (scope, headers) => {
      let failure: unknown;
      // 配列をそのまま回すので、送信中に足された変更も拾う
      for (const change of changes) {
        await sendAssigneeChange(scope, task.id, change, headers()).catch((error: unknown) => {
          failure = error;
        });
      }
      if (failure) {
        await invalidateAfterRowEdit(scope, task, [task.status_id]);
        throw failure;
      }
    }).finally(() => assigneeChanges.delete(task.id));
  }

  /**
   * グループ（ステータス）の末尾からタスクを足す。
   *
   * 成否を返すのは、呼び出し側が「成功したときだけ下書きを捨てる」ためのもの。
   * 失敗を握り潰すと、入力だけ消えて何も起きていないように見える。
   */
  async function createTask(input: CreateTaskInput): Promise<boolean> {
    if (!tenantId.value || !projectId.value) return false;
    if (creatingStatusIds.value[input.statusId]) return false;
    creatingStatusIds.value = { ...creatingStatusIds.value, [input.statusId]: true };
    createErrors.value = { ...createErrors.value, [input.statusId]: undefined };
    try {
      const { error } = await fetchClient.POST(LIST_TASKS_PATH, {
        params: { path: { tenant_id: tenantId.value, project_id: projectId.value } },
        body: {
          title: input.title,
          status_id: input.statusId,
          // 未指定のキーは送らない（API 側の既定を上書きしない）
          // 作成時の担当は role 付きで渡す（追加の口と同じ既定値）
          ...(input.assigneeIds?.length
            ? { assignees: input.assigneeIds.map((user_id) => ({ user_id, role: 'assignee' })) }
            : {}),
          ...(input.softDeadline ? { soft_deadline: input.softDeadline } : {}),
          ...(input.priority ? { priority: input.priority } : {}),
          ...(input.labelIds?.length ? { label_ids: input.labelIds } : {}),
        },
      });
      if (error) throw error;
      await invalidateLists();
      return true;
    } catch {
      createErrors.value = {
        ...createErrors.value,
        [input.statusId]: 'タスクを作成できませんでした',
      };
      return false;
    } finally {
      const next = { ...creatingStatusIds.value };
      delete next[input.statusId];
      creatingStatusIds.value = next;
    }
  }

  /** 行からのコメント追加。createTask と同じ理由で成否を返す。 */
  async function addComment(taskId: string, body: string): Promise<boolean> {
    if (!tenantId.value || !projectId.value) return false;
    if (commentPendingTaskIds.value[taskId]) return false;
    commentPendingTaskIds.value = { ...commentPendingTaskIds.value, [taskId]: true };
    errors.value = { ...errors.value, [taskId]: undefined };
    try {
      const { error } = await fetchClient.POST(COMMENTS_PATH, {
        params: { path: pathParams(currentScope(), taskId) },
        body: { body },
      });
      if (error) throw error;
      // 一覧・履歴に加えてコメント一覧も落とす。詳細（useTaskComments）と同じ
      // リソースへ書くので、ここで落とさないと行から足したコメントが詳細に出ない
      await Promise.all([
        invalidateLists(),
        queryClient.invalidateQueries({ queryKey: ['get', COMMENTS_PATH] }),
      ]);
      return true;
    } catch {
      errors.value = { ...errors.value, [taskId]: 'コメントを追加できませんでした' };
      return false;
    } finally {
      const next = { ...commentPendingTaskIds.value };
      delete next[taskId];
      commentPendingTaskIds.value = next;
    }
  }

  return {
    pending,
    errors,
    commentPendingTaskIds,
    creatingStatusIds,
    createErrors,
    setStatus,
    setPriority,
    setSoftDeadline,
    toggleLabel,
    toggleAssignee,
    addComment,
    createTask,
  };
}
