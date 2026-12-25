import { useQuery, useQueryClient } from '@tanstack/vue-query';
import { computed, ref, toValue, watch, type MaybeRefOrGetter } from 'vue';

import { useMutationPendingFor } from '@/composables/useMutationPendingFor';
import { ACTIVITIES_PATH } from '@/composables/useTaskActivities';
import type { components } from '@/generated/api';
import { apiClient, fetchClient } from '@/lib/api-vue-query';

const FORGE_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/forge' as const;
const UNLINK_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/forge/pull-requests/{pull_request_id}' as const;
const ROLE_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/forge/pull-requests/{pull_request_id}/role' as const;

export type TaskForgePullRequest = components['schemas']['TaskForgePullRequest'];
export type PullRequestRole = 'implementation' | 'mention';

type TaskForgeParams = {
  tenantId: MaybeRefOrGetter<string | null | undefined>;
  projectId: MaybeRefOrGetter<string | null | undefined>;
  /** UUID または PROJECT-42 */
  taskId: MaybeRefOrGetter<string>;
};

/**
 * タスクに結ばれた PR・コミット・ブランチ。題の上の実装 PR のピルとリポジトリ欄が同じ
 * クエリキーを使い、1 回の取得を分け合う。
 */
export function useTaskForge(params: TaskForgeParams) {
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
      const { data, error } = await fetchClient.GET(FORGE_PATH, {
        params: {
          path: { tenant_id: tenantId.value!, project_id: projectId.value!, id: taskId.value },
        },
        signal,
      });
      if (error) throw error;
      return data;
    },
    enabled: computed(() => !!tenantId.value && !!projectId.value && !!taskId.value),
    retry: false,
  });
}

/**
 * PR の役割の入れ替えと、リンクを外す操作。ピルとリポジトリ欄が同じ書き込みと同じ後始末を使う。
 * 書き込みの後は forge とアクティビティを取り直す（楽観更新はしない）。
 */
export function useTaskForgePullRequestActions(params: TaskForgeParams) {
  const queryClient = useQueryClient();
  const roleMutation = apiClient.useMutation('put', ROLE_PATH);
  const unlinkMutation = apiClient.useMutation('delete', UNLINK_PATH);
  const currentTask = () => ({
    tenant_id: toValue(params.tenantId),
    project_id: toValue(params.projectId),
    id: toValue(params.taskId),
  });
  const rolePending = useMutationPendingFor(['put', ROLE_PATH], currentTask);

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

  /** 今のタスク。taskId は別のテナントに同じ値がありうるので 3 つで見る */
  const scope = computed(() =>
    [toValue(params.tenantId), toValue(params.projectId), toValue(params.taskId)].join('/'),
  );

  const roleError = ref<string | null>(null);
  /** 役割を変える。応答が返るまで表示は変えない */
  async function setRole(pullRequest: TaskForgePullRequest, role: PullRequestRole) {
    const target = path(pullRequest);
    if (!target || rolePending.value) return;
    roleError.value = null;
    const startedScope = scope.value;
    try {
      await roleMutation.mutateAsync({ params: { path: target }, body: { role } });
      await invalidate();
    } catch {
      if (startedScope === scope.value) roleError.value = 'PR の役割を変えられませんでした';
    }
  }

  // リンクを外すのは確認してから。確認待ちの PR を持つ
  const unlinkTarget = ref<TaskForgePullRequest | null>(null);
  const unlinkError = ref<string | null>(null);
  // 同じタスクの別の PR を外している間も、確認中の PR は操作できる
  const unlinkPending = useMutationPendingFor(['delete', UNLINK_PATH], () => ({
    ...currentTask(),
    pull_request_id: unlinkTarget.value?.id,
  }));
  function requestUnlink(pullRequest: TaskForgePullRequest) {
    unlinkError.value = null;
    unlinkTarget.value = pullRequest;
  }
  function cancelUnlink() {
    // 送信中に閉じると結果を見逃す
    if (unlinkPending.value) return;
    unlinkTarget.value = null;
  }
  async function confirmUnlink() {
    const pullRequest = unlinkTarget.value;
    const target = pullRequest && path(pullRequest);
    if (!target || unlinkPending.value) return;
    unlinkError.value = null;
    try {
      await unlinkMutation.mutateAsync({ params: { path: target } });
      await invalidate();
      // 応答までに別のタスクへ移って開いた確認には触らない
      if (unlinkTarget.value === pullRequest) unlinkTarget.value = null;
    } catch {
      if (unlinkTarget.value === pullRequest) unlinkError.value = 'リンクを外せませんでした';
    }
  }

  // 開いたまま移ると、確認の対象が移った先のタスクのリンクに替わる。エラーも移った先に残さない
  watch(scope, () => {
    unlinkTarget.value = null;
    unlinkError.value = null;
    roleError.value = null;
  });

  return {
    setRole,
    rolePending,
    roleError,
    unlinkTarget,
    unlinkError,
    unlinkPending,
    requestUnlink,
    cancelUnlink,
    confirmUnlink,
  };
}

/** マージ済みなのに自動完了を行っていない PR か（確認の操作を待っている） */
export function mergeEffectsPending(pullRequest: TaskForgePullRequest): boolean {
  return pullRequest.state === 'merged' && !pullRequest.merge_effects_processed_at;
}
