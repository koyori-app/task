import { computed, ref, toValue, watch, type MaybeRefOrGetter } from 'vue';
import { useQuery, useQueryClient } from '@tanstack/vue-query';

import { useOperationStates } from '@/composables/useOperationStates';
import { ACTIVITIES_PATH } from '@/composables/useTaskActivities';
import { forgeOperationScope } from '@/composables/useTaskForge';
import { TASK_RELATIONS_PATH } from '@/composables/useTaskSubtasks';
import { fetchClient } from '@/lib/api-vue-query';
import { SCHEDULE_RELATIONS_PATH } from '@/lib/calendar/schedule';
import type { components } from '@/generated/api';
import { invalidateTaskLists, selfCovers, type MutationScope } from '@/lib/task-list-invalidation';
import { trackMutation } from '@/lib/task-mutation-ids';

const TASK_RELATION_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/relations/{relation_id}' as const;
const GET_TASK_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}' as const;
/** 関係の追加・解除のあと、一覧のほかに自分で取り直すもの */
const MUTATION_PATHS = [
  TASK_RELATIONS_PATH,
  ACTIVITIES_PATH,
  SCHEDULE_RELATIONS_PATH,
  GET_TASK_PATH,
];

export type RelationEntry = components['schemas']['RelationEntry'];
export type BlockingRelationType = 'blocks' | 'blocked_by';

export type UseTaskBlockingParams = {
  tenantId: MaybeRefOrGetter<string | null | undefined>;
  projectId: MaybeRefOrGetter<string | null | undefined>;
  /** GET / POST / DELETE で使う識別子。UUID と PROJECT-42 のどちらでもよい。 */
  taskId: MaybeRefOrGetter<string | null | undefined>;
  /** 自分自身の UUID。自己参照の追加を送らないために使う。 */
  taskUuid: MaybeRefOrGetter<string | null | undefined>;
  enabled?: MaybeRefOrGetter<boolean>;
};

/** 409 の本文が `conflict` なら循環・重複。それ以外は、ほかの更新と重なってやり直しを使い切った */
function addErrorMessage(status: number | undefined, message: unknown) {
  if (status === 409) {
    return message === 'conflict'
      ? '循環する関係や同じ関係は設定できません'
      : 'ほかの更新と重なりました。もう一度お試しください';
  }
  if (status === 404) return 'タスクが見つかりません。削除された可能性があります';
  return 'ブロック関係を更新できませんでした';
}

function removeErrorMessage(status: number | undefined) {
  // 相手のタスクではなく関係そのものが無い。別の人が先に外した場合
  if (status === 404) return 'この関係は既に外されています';
  return 'ブロック関係を外せませんでした';
}

/**
 * タスクのブロック関係（blocks / blocked_by）の取得・追加・削除。
 * relations の取得は `useTaskSubtasks` と同じキーなので、キャッシュを共有する。
 */
export function useTaskBlocking(params: UseTaskBlockingParams) {
  const queryClient = useQueryClient();
  const tenantId = computed(() => toValue(params.tenantId) ?? '');
  const projectId = computed(() => toValue(params.projectId) ?? '');
  const taskId = computed(() => String(toValue(params.taskId) ?? ''));
  const taskUuid = computed(() => String(toValue(params.taskUuid) ?? ''));
  const enabled = computed(() => (params.enabled === undefined ? true : toValue(params.enabled)));
  const canFetch = computed(
    () =>
      enabled.value && !!tenantId.value && !!projectId.value && !!taskId.value && !!taskUuid.value,
  );

  const path = computed(() => ({
    tenant_id: tenantId.value,
    project_id: projectId.value,
    id: taskId.value,
  }));

  const relationsQuery = useQuery({
    queryKey: computed(
      () => ['get', TASK_RELATIONS_PATH, { params: { path: path.value } }] as const,
    ),
    queryFn: async ({ signal }) => {
      const { data, error } = await fetchClient.GET(TASK_RELATIONS_PATH, {
        params: { path: path.value },
        signal,
      });
      if (error) throw error;
      return data;
    },
    enabled: canFetch,
  });

  // 処理中は宛先（タスク）ごとに持つ。追加と解除は、タスクごとに合わせて 1 件ずつ
  const operations = useOperationStates();
  const operationKey = computed(
    () => `${forgeOperationScope(tenantId.value, projectId.value, taskId.value)}blocking/`,
  );
  const mutationError = ref<string | null>(null);

  // オーバーレイと右ペインは別のタスクへ移っても同じインスタンス。
  // 移る前に送った要求の失敗を移った先に出さないよう、表示の世代を数える
  let viewGeneration = 0;
  watch(taskUuid, () => {
    viewGeneration += 1;
    mutationError.value = null;
  });

  function reportError(generation: number, message: string) {
    if (generation === viewGeneration) mutationError.value = message;
  }

  // 相手側のタスクの relations も変わるので、キーは prefix で無効化する。
  // ガントの依存の矢印は別の口（予定の関係）から引くので、それも落とす。
  // 一覧の行のブロック関係の印・`is:blocked` の絞り込み・隠した件数も変わるので、
  // 送った先のプロジェクトの一覧を全部取り直す
  function invalidateAfterMutation(scope: MutationScope) {
    return Promise.all([
      ...MUTATION_PATHS.map((key) => queryClient.invalidateQueries({ queryKey: ['get', key] })),
      invalidateTaskLists(queryClient, scope, { kind: 'project' }),
    ]);
  }

  /**
   * 関係の追加・解除を送る。要求には変更の ID を付け、同じ変更の SSE の合図では
   * 一覧と自分で取り直したキーを飛ばす。拒否（`error`）は ID を覆わず、呼び出し側が扱う
   */
  async function send(
    request: (headers: Record<string, string>) => Promise<{ error?: unknown; response: Response }>,
  ) {
    const scope = { tenantId: tenantId.value, projectId: projectId.value };
    const tracked = trackMutation(scope.projectId, selfCovers(MUTATION_PATHS));
    try {
      const result = await request(tracked.next());
      if (result.error) {
        tracked.fail();
        const message = (result.error as { message?: unknown } | null)?.message;
        return { scope, status: result.response.status, message };
      }
      const refresh = invalidateAfterMutation(scope);
      tracked.done();
      await refresh;
      return { scope, status: null };
    } catch (error) {
      tracked.fail();
      // 通信が切れた（確定したか分からない）ときは、成功と同じ範囲を取り直す
      void invalidateAfterMutation(scope);
      throw error;
    }
  }

  async function addRelation(type: BlockingRelationType, targetTaskId: string): Promise<boolean> {
    if (!canFetch.value || !targetTaskId || targetTaskId === taskUuid.value) return false;
    const generation = viewGeneration;
    const target = path.value;
    let added = false;
    // 同じ宛先が処理中なら run は何もしない。出ている失敗もそのまま残す
    await operations.run(operationKey.value, async () => {
      mutationError.value = null;
      try {
        const { status, message } = await send((headers) =>
          fetchClient.POST(TASK_RELATIONS_PATH, {
            params: { path: target },
            body: { type, target_task_id: targetTaskId },
            headers,
          }),
        );
        if (status !== null) reportError(generation, addErrorMessage(status, message));
        else added = true;
      } catch {
        reportError(generation, 'ブロック関係を更新できませんでした');
      }
    });
    return added;
  }

  async function removeRelation(relationId: string): Promise<boolean> {
    if (!canFetch.value || !relationId) return false;
    const generation = viewGeneration;
    const target = path.value;
    let removed = false;
    await operations.run(operationKey.value, async () => {
      mutationError.value = null;
      try {
        const { scope, status } = await send((headers) =>
          fetchClient.DELETE(TASK_RELATION_PATH, {
            params: { path: { ...target, relation_id: relationId } },
            headers,
          }),
        );
        if (status === null) {
          removed = true;
          return;
        }
        reportError(generation, removeErrorMessage(status));
        // 既に外されていた場合、手元の一覧には消えたはずの行が残っている。取り直して揃える
        if (status === 404) {
          await Promise.all([
            queryClient.invalidateQueries({ queryKey: ['get', TASK_RELATIONS_PATH] }),
            queryClient.invalidateQueries({ queryKey: ['get', SCHEDULE_RELATIONS_PATH] }),
            invalidateTaskLists(queryClient, scope, { kind: 'project' }),
            queryClient.invalidateQueries({ queryKey: ['get', GET_TASK_PATH] }),
          ]);
        }
      } catch {
        reportError(generation, 'ブロック関係を外せませんでした');
      }
    });
    return removed;
  }

  return {
    blocks: computed<RelationEntry[]>(() => relationsQuery.data.value?.blocks ?? []),
    blockedBy: computed<RelationEntry[]>(() => relationsQuery.data.value?.blocked_by ?? []),
    loading: computed(() => relationsQuery.isLoading.value),
    error: computed(() => relationsQuery.isError.value),
    refetch: () => void relationsQuery.refetch(),
    mutating: computed(() => operations.state(operationKey.value)?.status === 'pending'),
    mutationError,
    addRelation,
    removeRelation,
  };
}
