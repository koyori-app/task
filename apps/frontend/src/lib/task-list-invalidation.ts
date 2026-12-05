import type { QueryClient } from '@tanstack/vue-query';

import type { MutationCovers } from '@/lib/task-mutation-ids';

/**
 * タスクを変える操作のあとに、タスク一覧（`LIST_TASKS_PATH`）のどのキーを取り直すかの判定。
 *
 * 一覧の取り直しは HTTP の成功側で済ませる（SSE が届かなくても一覧が揃う）。同じ要求の
 * 自分の合図（TASK-651）は、ここで取り直したキーと、この変更で中身が変わらないキーを飛ばす。
 */
export const LIST_TASKS_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/tasks' as const;

/** 送信を始めた時点のテナントとプロジェクト。応答を待つ間に画面が移っても、送った先を使う */
export type MutationScope = { tenantId: string; projectId: string };

/**
 * 一覧の中身への影響の範囲。
 * - `row`: 1 行の項目だけが変わる（優先度・期限・ラベル・担当者）。その行の親とステータスの一覧だけ
 * - `project`: 他の行の表示も変わりうる（ステータス・削除・ブロック関係）。プロジェクトの一覧を全部
 */
export type ListChange =
  | { kind: 'row'; statusId: string; parentId: string | null }
  | { kind: 'project' };

type ListKeyParams = {
  params?: {
    path?: { tenant_id?: string; project_id?: string };
    query?: { status_id?: string; parent_task_id?: string };
  };
};

/**
 * 変更で中身が変わりうる一覧か。キャッシュにその行があるかでは決めない
 * （条件へ新しく入る行と、ページの境界を越えて動く行があるため）。
 * `row` では、キーの親とステータスの指定を両方満たすものだけ。絞り込みの式だけでは外さない。
 * 形の分からないキーは取り直す側に倒す。
 */
export function isListAffected(key: readonly unknown[], scope: MutationScope, change: ListChange) {
  const params = (key[2] as ListKeyParams | undefined)?.params;
  if (!params?.path) return true;
  if (params.path.tenant_id !== scope.tenantId || params.path.project_id !== scope.projectId) {
    return false;
  }
  if (change.kind === 'project') return true;
  const query = params.query;
  if (query?.parent_task_id && query.parent_task_id !== change.parentId) return false;
  if (query?.status_id && query.status_id !== change.statusId) return false;
  return true;
}

export function invalidateTaskLists(
  queryClient: QueryClient,
  scope: MutationScope,
  change: ListChange,
) {
  return queryClient.invalidateQueries({
    queryKey: ['get', LIST_TASKS_PATH],
    predicate: (query) => isListAffected(query.queryKey, scope, change),
  });
}

/**
 * 同じ要求の自分の合図で飛ばすキー。一覧は全部（取り直したものと、変わらないもの）、
 * ほかは `localPaths`（その入口が自分で取り直すパス）と `extra` だけ。残りは合図で取り直す
 */
export function selfCovers(
  localPaths: readonly string[],
  extra?: (key: readonly unknown[]) => boolean,
): MutationCovers {
  return (key) =>
    key[1] === LIST_TASKS_PATH || localPaths.includes(key[1] as string) || !!extra?.(key);
}
