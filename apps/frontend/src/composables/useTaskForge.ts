import { useQuery, useQueryClient } from '@tanstack/vue-query';
import { computed, ref, toValue, type MaybeRefOrGetter } from 'vue';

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
    queryKey: computed(() => [
      'get',
      FORGE_PATH,
      { tenantId: tenantId.value, projectId: projectId.value, taskId: taskId.value },
    ]),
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

/**
 * Issue へ反映できなかったタスクの書き戻しをもう一度要求する操作。内容は送らず、タスクの
 * キャッシュにも触らない。
 */
export function useTaskForgeIssueRetry(
  params: TaskForgeParams & {
    /** 表示中の失敗の時刻（`issue.push_failed_at`）。書き戻しの結果が出るたびに変わる */
    failedAt: MaybeRefOrGetter<string | null | undefined>;
  },
) {
  const queryClient = useQueryClient();
  const mutation = apiClient.useMutation('post', ISSUE_PUSH_PATH);
  // オーバーレイと右ペインは別のタスクへ移っても同じインスタンスなので、どのタスクの結果かを持つ
  const attempt = ref<{
    taskId: string;
    failedAt: string | null | undefined;
    pending: boolean;
    error: string | null;
  } | null>(null);
  const current = computed(() =>
    attempt.value?.taskId === toValue(params.taskId) ? attempt.value : null,
  );

  async function retry() {
    const tenantId = toValue(params.tenantId);
    const projectId = toValue(params.projectId);
    const taskId = toValue(params.taskId);
    if (!tenantId || !projectId || current.value?.pending) return;
    attempt.value = { taskId, failedAt: toValue(params.failedAt), pending: true, error: null };
    const mine = attempt.value;
    try {
      await mutation.mutateAsync({
        params: { path: { tenant_id: tenantId, project_id: projectId, id: taskId } },
      });
    } catch {
      mine.error = 'もう一度反映できませんでした';
    }
    // 409（別の画面が先に要求したなど）でも今の状態を出す
    await queryClient.invalidateQueries({ queryKey: ['get', FORGE_PATH] });
    mine.pending = false;
  }

  return {
    retry,
    pending: computed(() => current.value?.pending ?? false),
    // 押したときの失敗にだけ添える。後の別の失敗の横には出さない
    error: computed(() =>
      current.value?.failedAt === toValue(params.failedAt) ? (current.value?.error ?? null) : null,
    ),
  };
}

/**
 * PR の役割の入れ替えと、リンクを外す操作。ピルとリポジトリ欄が同じ書き込みと同じ後始末を使う。
 * 書き込みの後は forge とアクティビティを取り直す（楽観更新はしない）。
 */
export function useTaskForgePullRequestActions(params: TaskForgeParams) {
  const queryClient = useQueryClient();
  const roleMutation = apiClient.useMutation('put', ROLE_PATH);
  const unlinkMutation = apiClient.useMutation('delete', UNLINK_PATH);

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

  const roleError = ref<string | null>(null);
  /** 役割を変える。応答が返るまで表示は変えない */
  async function setRole(pullRequest: TaskForgePullRequest, role: PullRequestRole) {
    const target = path(pullRequest);
    if (!target || roleMutation.isPending.value) return;
    roleError.value = null;
    try {
      await roleMutation.mutateAsync({ params: { path: target }, body: { role } });
      await invalidate();
    } catch {
      roleError.value = 'PR の役割を変えられませんでした';
    }
  }

  // リンクを外すのは確認してから。確認待ちの PR を持つ
  const unlinkTarget = ref<TaskForgePullRequest | null>(null);
  const unlinkError = ref<string | null>(null);
  function requestUnlink(pullRequest: TaskForgePullRequest) {
    unlinkError.value = null;
    unlinkTarget.value = pullRequest;
  }
  function cancelUnlink() {
    // 送信中に閉じると結果を見逃す
    if (unlinkMutation.isPending.value) return;
    unlinkTarget.value = null;
  }
  async function confirmUnlink() {
    const pullRequest = unlinkTarget.value;
    const target = pullRequest && path(pullRequest);
    if (!target) return;
    unlinkError.value = null;
    try {
      await unlinkMutation.mutateAsync({ params: { path: target } });
      await invalidate();
      unlinkTarget.value = null;
    } catch {
      unlinkError.value = 'リンクを外せませんでした';
    }
  }

  return {
    setRole,
    rolePending: roleMutation.isPending,
    roleError,
    unlinkTarget,
    unlinkError,
    unlinkPending: unlinkMutation.isPending,
    requestUnlink,
    cancelUnlink,
    confirmUnlink,
  };
}

/** マージ済みなのに自動完了を行っていない PR か（確認の操作を待っている） */
export function mergeEffectsPending(pullRequest: TaskForgePullRequest): boolean {
  return pullRequest.state === 'merged' && !pullRequest.merge_effects_processed_at;
}
