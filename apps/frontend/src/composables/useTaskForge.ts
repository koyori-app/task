import { useQuery, useQueryClient } from '@tanstack/vue-query';
import { computed, onScopeDispose, ref, toValue, watch, type MaybeRefOrGetter } from 'vue';

import { useOperationStates } from '@/composables/useOperationStates';
import { ACTIVITIES_PATH } from '@/composables/useTaskActivities';
import type { components } from '@/generated/api';
import { apiClient, fetchClient } from '@/lib/api-vue-query';

const FORGE_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/forge' as const;
const ISSUE_PUSH_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/forge/issue/push' as const;
const UNLINK_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/forge/pull-requests/{pull_request_id}' as const;
const ROLE_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/forge/pull-requests/{pull_request_id}/role' as const;

type TaskForge = components['schemas']['TaskForgeResponse'];
export type TaskForgePullRequest = components['schemas']['TaskForgePullRequest'];
export type PullRequestRole = 'implementation' | 'mention';

/** Issue と結び付いたタスクの取り直しの間隔。書き戻しの結果を待つ間は短くする */
const ISSUE_REFETCH_MS = 15_000;
const PENDING_PUSH_REFETCH_MS = 3000;

/**
 * `/forge` を取り直す間隔。取り直さないなら false。書き戻しのジョブやホスト側の変更は
 * 完了を通知しないので、合図に頼らず周期で受け取る。
 */
export function forgeRefetchInterval(state: { data?: TaskForge; error: unknown }): number | false {
  const status = (state.error as { status?: number } | null)?.status;
  // 削除されたタスクや取り消された権限は、取り直しても直らない
  if (status !== undefined && status >= 400 && status < 500) return false;
  if (!state.data) return state.error ? ISSUE_REFETCH_MS : false;
  if (!state.data.issue) return false;
  return state.data.issue.pending_push ? PENDING_PUSH_REFETCH_MS : ISSUE_REFETCH_MS;
}

type TaskForgeParams = {
  tenantId: MaybeRefOrGetter<string | null | undefined>;
  projectId: MaybeRefOrGetter<string | null | undefined>;
  /** UUID または PROJECT-42 */
  taskId: MaybeRefOrGetter<string>;
};

const forgeQueryKey = (tenantId: string | null, projectId: string | null, taskId: string) => [
  'get',
  FORGE_PATH,
  { tenantId, projectId, taskId },
];

/**
 * タスクに結ばれた PR・コミット・ブランチ。題の上の実装 PR のピルとリポジトリ欄が同じ
 * クエリキーを使い、1 回の取得を分け合う。周期の取り直し（`poll`）は、同じ周期を 2 本回さないよう
 * リポジトリ欄だけが持つ。
 */
export function useTaskForge(params: TaskForgeParams, options?: { poll?: boolean }) {
  const tenantId = computed(() => toValue(params.tenantId) ?? null);
  const projectId = computed(() => toValue(params.projectId) ?? null);
  const taskId = computed(() => toValue(params.taskId));
  return useQuery({
    queryKey: computed(() => forgeQueryKey(tenantId.value, projectId.value, taskId.value)),
    queryFn: async ({ signal }) => {
      const { data, error, response } = await fetchClient.GET(FORGE_PATH, {
        params: {
          path: { tenant_id: tenantId.value!, project_id: projectId.value!, id: taskId.value },
        },
        signal,
      });
      if (!response.ok || !data) {
        throw Object.assign(new Error(error?.message ?? 'Task forge unavailable'), {
          status: response.status,
        });
      }
      return data;
    },
    enabled: computed(() => !!tenantId.value && !!projectId.value && !!taskId.value),
    retry: false,
    refetchInterval: (query) => (options?.poll ? forgeRefetchInterval(query.state) : false),
  });
}

/** タスクへの書き込みの宛先。taskId は別のテナントに同じ値がありうるので 3 つで見る */
export function forgeOperationScope(
  tenantId: string | null | undefined,
  projectId: string | null | undefined,
  taskId: string,
): string {
  return `${tenantId}/${projectId}/${taskId}/`;
}

/**
 * Issue へ反映できなかったタスクの書き戻しをもう一度要求する操作。内容は送らず、タスクの
 * キャッシュにも触らない。処理中と失敗は宛先ごとに `useOperationStates` が持つ。
 */
export function useTaskForgeIssueRetry(
  params: TaskForgeParams & {
    /** 表示中の失敗の時刻（`issue.push_failed_at`）。書き戻しの結果が出るたびに変わる */
    failedAt: MaybeRefOrGetter<string | null | undefined>;
  },
) {
  const queryClient = useQueryClient();
  const operations = useOperationStates();
  const mutation = apiClient.useMutation('post', ISSUE_PUSH_PATH);
  const scope = computed(() =>
    forgeOperationScope(
      toValue(params.tenantId),
      toValue(params.projectId),
      toValue(params.taskId),
    ),
  );
  const state = computed(() => operations.state(`${scope.value}issue-push/`));

  async function retry() {
    const tenantId = toValue(params.tenantId);
    const projectId = toValue(params.projectId);
    const taskId = toValue(params.taskId);
    if (!tenantId || !projectId) return;
    // 押したときの失敗の時刻はキーでなく失敗の値に載せる（キーに入れるとタスク単位の排他が割れる）
    const failedAt = toValue(params.failedAt);
    // 409（別の画面が先に要求したなど）でも今の状態を出す。取り直すまで処理中のままにする
    const invalidate = () => queryClient.invalidateQueries({ queryKey: ['get', FORGE_PATH] });
    await operations.run(
      `${forgeOperationScope(tenantId, projectId, taskId)}issue-push/`,
      async () => {
        try {
          await mutation.mutateAsync({
            params: { path: { tenant_id: tenantId, project_id: projectId, id: taskId } },
          });
        } catch {
          await invalidate();
          throw Object.assign(new Error('issue push retry failed'), { failedAt });
        }
        await invalidate();
      },
    );
  }

  // 見終えた失敗を、戻ったときや開き直したときに残さない（処理中は消えない）
  watch(scope, (_, left) => operations.dismiss(`${left}issue-push/`));
  onScopeDispose(() => operations.dismiss(`${scope.value}issue-push/`));

  return {
    retry,
    pending: computed(() => state.value?.status === 'pending'),
    // 押したときの失敗にだけ添える。後の別の失敗の横には出さない
    error: computed(() =>
      state.value?.status === 'failed' &&
      (state.value.error as { failedAt?: string | null }).failedAt === toValue(params.failedAt)
        ? 'もう一度反映できませんでした'
        : null,
    ),
  };
}

/**
 * PR の役割の入れ替えと、リンクを外す操作。ピルとリポジトリ欄が同じ書き込みと同じ後始末を使う。
 * 処理中と失敗は宛先ごとに `useOperationStates` が持ち、画面はそれと PR の一覧から導く。
 * 書き込みの後は、失敗しても forge とアクティビティを取り直す（応答だけが失われたときに一覧を合わせる）。
 */
export function useTaskForgePullRequestActions(params: TaskForgeParams) {
  const queryClient = useQueryClient();
  const operations = useOperationStates();
  const forgeQuery = useTaskForge(params);
  const roleMutation = apiClient.useMutation('put', ROLE_PATH);
  const unlinkMutation = apiClient.useMutation('delete', UNLINK_PATH);

  const scope = computed(() =>
    forgeOperationScope(
      toValue(params.tenantId),
      toValue(params.projectId),
      toValue(params.taskId),
    ),
  );
  const roleKey = (pullRequest: TaskForgePullRequest) => `${scope.value}role/${pullRequest.id}/`;
  const unlinkKey = (pullRequest: TaskForgePullRequest) =>
    `${scope.value}unlink/${pullRequest.id}/`;

  function path(pullRequest: TaskForgePullRequest) {
    const tenantId = toValue(params.tenantId);
    const projectId = toValue(params.projectId);
    if (!tenantId || !projectId) return null;
    return {
      tenant_id: tenantId,
      project_id: projectId,
      id: toValue(params.taskId),
      pull_request_id: pullRequest.id,
    };
  }

  function invalidate() {
    return Promise.all([
      queryClient.invalidateQueries({ queryKey: ['get', FORGE_PATH] }),
      queryClient.invalidateQueries({ queryKey: ['get', ACTIVITIES_PATH] }),
    ]);
  }

  /** 役割を変える。応答が返るまで表示は変えない */
  async function setRole(pullRequest: TaskForgePullRequest, role: PullRequestRole) {
    const target = path(pullRequest);
    if (!target) return;
    operations.dismiss(`${scope.value}role/`);
    await operations.run(roleKey(pullRequest), async () => {
      try {
        await roleMutation.mutateAsync({ params: { path: target }, body: { role } });
      } catch (error) {
        void invalidate();
        throw error;
      }
      await invalidate();
    });
  }
  const rolePending = (pullRequest: TaskForgePullRequest) =>
    operations.state(roleKey(pullRequest))?.status === 'pending';
  const roleFailed = (pullRequest: TaskForgePullRequest) =>
    operations.state(roleKey(pullRequest))?.status === 'failed';

  // リンクを外すのは確認してから。送る先は確認を開いた時点で決める
  const unlinkRequest = ref<{ key: string; path: NonNullable<ReturnType<typeof path>> } | null>(
    null,
  );
  /** 確認中の PR。一覧から消えたら null になり、確認が閉じる */
  const unlinkTarget = computed(
    () =>
      (forgeQuery.data.value?.pull_requests ?? []).find(
        (pr) => pr.id === unlinkRequest.value?.path.pull_request_id,
      ) ?? null,
  );
  const unlinkState = computed(() =>
    unlinkRequest.value ? operations.state(unlinkRequest.value.key) : undefined,
  );
  const unlinkPending = computed(() => unlinkState.value?.status === 'pending');
  const unlinkError = computed(() =>
    unlinkState.value?.status === 'failed' ? 'リンクを外せませんでした' : null,
  );
  function requestUnlink(pullRequest: TaskForgePullRequest) {
    const target = path(pullRequest);
    if (!target) return;
    // 見ていない間に届いた前回の失敗を、送る前の確認の中に出さない
    operations.dismiss(unlinkKey(pullRequest));
    unlinkRequest.value = { key: unlinkKey(pullRequest), path: target };
  }
  /**
   * 確認を閉じた後（別のタスクへ移っている間）に届いた解除の失敗か。
   * 確認が開いている PR の失敗は確認の中に出すので、ここでは偽にする
   */
  const unlinkFailed = (pullRequest: TaskForgePullRequest) =>
    unlinkKey(pullRequest) !== unlinkRequest.value?.key &&
    operations.state(unlinkKey(pullRequest))?.status === 'failed';
  function closeUnlink() {
    if (unlinkRequest.value) operations.dismiss(unlinkRequest.value.key);
    unlinkRequest.value = null;
  }
  function cancelUnlink() {
    // 送信中に閉じると結果を見逃す
    if (!unlinkPending.value) closeUnlink();
  }
  async function confirmUnlink() {
    if (!unlinkRequest.value) return;
    const { key, path: target } = unlinkRequest.value;
    await operations.run(key, async () => {
      try {
        await unlinkMutation.mutateAsync({ params: { path: target } });
      } catch (error) {
        void invalidate();
        throw error;
      }
      // 取り直しを待つ間も失敗したときも、外した PR を一覧に残さない（残ると再送できる）
      const queryKey = forgeQueryKey(target.tenant_id, target.project_id, target.id);
      // 解除の前に始まった取得が後から届くと、外した PR が戻る
      await queryClient.cancelQueries({ queryKey });
      queryClient.setQueryData<TaskForge>(
        queryKey,
        (forge) =>
          forge && {
            ...forge,
            pull_requests: forge.pull_requests.filter((pr) => pr.id !== target.pull_request_id),
          },
      );
      await invalidate();
    });
  }
  // 対象を残すと、同じ PR が再びリンクされたときに確認がひとりでに開く
  watch(unlinkTarget, (pullRequest) => {
    if (!pullRequest) closeUnlink();
  });

  /** PR の操作の失敗だけを消す。同じタスクのほかの操作の失敗は、その操作の画面が持つ */
  function dismissForgeFailures(left: string) {
    for (const kind of ['role/', 'unlink/', 'link/']) operations.dismiss(`${left}${kind}`);
  }
  // 開いたまま移ると、戻ったときに確認が開き直す。見終えた失敗も残さない
  watch(scope, (_, left) => {
    unlinkRequest.value = null;
    dismissForgeFailures(left);
  });
  onScopeDispose(() => dismissForgeFailures(scope.value));

  return {
    setRole,
    rolePending,
    roleFailed,
    unlinkTarget,
    unlinkError,
    unlinkPending,
    unlinkFailed,
    requestUnlink,
    cancelUnlink,
    confirmUnlink,
  };
}

/** マージ済みなのに自動完了を行っていない PR か（確認の操作を待っている） */
export function mergeEffectsPending(pullRequest: TaskForgePullRequest): boolean {
  return pullRequest.state === 'merged' && !pullRequest.merge_effects_processed_at;
}
