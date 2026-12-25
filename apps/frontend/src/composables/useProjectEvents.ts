import { useQueryClient, type Query } from '@tanstack/vue-query';
import { onMounted, onScopeDispose, toValue, watch, type MaybeRefOrGetter } from 'vue';

import { ACTIVITIES_PATH } from '@/composables/useTaskActivities';
import { FORGE_PATH } from '@/composables/useTaskForge';
import type { ProjectUuid, TenantUuid } from '@/lib/api-ids';
import { TASK_SEARCH_PATH } from '@/lib/api-vue-query';
import { SCHEDULE_PATH, SCHEDULE_RELATIONS_PATH } from '@/lib/calendar/schedule';
import { UNSCHEDULED_PATH } from '@/lib/gantt/unscheduled';
import { coveredBy, type MutationCovers } from '@/lib/task-mutation-ids';

const LIST_TASKS_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/tasks' as const;
const GET_TASK_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}' as const;
const TASK_RELATIONS_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/relations' as const;
// コメントと添付はタスク本体とは別のクエリなので、個別に取り直す
const TASK_COMMENTS_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/comments' as const;
const TASK_ATTACHMENTS_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/attachments' as const;

const INVALIDATED_PATHS = [
  LIST_TASKS_PATH,
  GET_TASK_PATH,
  TASK_RELATIONS_PATH,
  TASK_COMMENTS_PATH,
  TASK_ATTACHMENTS_PATH,
  TASK_SEARCH_PATH,
  SCHEDULE_PATH,
  UNSCHEDULED_PATH,
  SCHEDULE_RELATIONS_PATH,
  ACTIVITIES_PATH,
  FORGE_PATH,
];

/** 一括更新などで続けて届く合図を 1 回の取り直しにまとめる幅。 */
const INVALIDATE_DELAY_MS = 300;
/** ブラウザが再接続を諦めた後、開き直すまでの間隔。 */
const REOPEN_DELAY_MS = 30_000;

type Scope = { tenant: string; project: string };
type KeyParams = {
  params?: {
    path?: { tenant_id?: string; project_id?: string };
    query?: { project_id?: string | string[] };
  };
};

/**
 * キーがこのテナント・プロジェクトのものか。テナント横断のキー（スケジュールなど）は、
 * プロジェクトで絞っていないか、絞った中にこのプロジェクトがあれば含める。形の分からないキーは含める。
 */
function isInProjectScope(queryKey: readonly unknown[], scope: Scope): boolean {
  const params = (queryKey[2] as KeyParams | undefined)?.params;
  if (!params?.path) return true;
  if (params.path.tenant_id !== scope.tenant) return false;
  if (params.path.project_id !== undefined) return params.path.project_id === scope.project;
  const filter = params.query?.project_id;
  if (filter === undefined) return true;
  return Array.isArray(filter) ? filter.includes(scope.project) : filter === scope.project;
}

function mutationIdOf(event: MessageEvent | undefined): string | undefined {
  try {
    const id = (JSON.parse(String(event?.data)) as { mutation_id?: unknown }).mutation_id;
    return typeof id === 'string' ? id : undefined;
  } catch {
    // 旧い形・壊れた payload は ID 無しとして扱う
    return undefined;
  }
}

/** 同じプロジェクトでの他の人（他のタブ）の変更を受けて、タスクの表示を取り直す。 */
export function useProjectEvents(
  tenantId: MaybeRefOrGetter<TenantUuid | null | undefined>,
  projectId: MaybeRefOrGetter<ProjectUuid | null | undefined>,
) {
  const queryClient = useQueryClient();
  let source: EventSource | null = null;
  let invalidateTimer: ReturnType<typeof setTimeout> | undefined;
  let reopenTimer: ReturnType<typeof setTimeout> | undefined;

  /** 購読しているテナント・プロジェクト。開き直し（30 秒ごと）では変えない */
  let scope: Scope | null = null;
  /** 購読の世代。テナント・プロジェクトが変わるか破棄で進め、古い世代の保留を捨てる */
  let generation = 0;

  // ---- 300ms のまとめの中身 ----
  /** 他のタブ・他の人・open の合図。対象のキーを全部取り直す */
  let pendingFull = false;
  /** 自分の変更の合図。全部の変更が覆うキーだけ飛ばす */
  let pendingSelf: MutationCovers[] = [];

  function resetPending() {
    clearTimeout(invalidateTimer);
    invalidateTimer = undefined;
    pendingFull = false;
    pendingSelf = [];
  }

  function flush() {
    invalidateTimer = undefined;
    const current = scope;
    const full = pendingFull;
    const self = pendingSelf;
    pendingFull = false;
    pendingSelf = [];
    if (!current) return;
    const predicate = (query: Query) => {
      if (!isInProjectScope(query.queryKey, current)) return false;
      return full || !self.every((covers) => covers(query.queryKey));
    };
    for (const path of INVALIDATED_PATHS) {
      void queryClient.invalidateQueries({ queryKey: ['get', path], predicate });
    }
  }

  function schedule() {
    if (invalidateTimer !== undefined) return;
    invalidateTimer = setTimeout(flush, INVALIDATE_DELAY_MS);
  }

  function addCovers(covers: MutationCovers | null) {
    if (covers) pendingSelf.push(covers);
    else pendingFull = true;
    schedule();
  }

  function onTasks(event?: MessageEvent) {
    if (!scope) return;
    const covers = coveredBy(mutationIdOf(event), scope.project);
    if (!(covers instanceof Promise)) {
      addCovers(covers);
      return;
    }
    // 自分の要求の応答より先に届いた合図は、応答の処理（成功か失敗か）まで待つ
    const waitingFor = generation;
    void covers.then((settled) => {
      if (waitingFor === generation) addCovers(settled);
    });
  }

  function onOpen() {
    // 購読の成立より前（初回は接続中、再接続は切れていた間）の変更には合図が来ない。
    // 接続中に取り終えたキャッシュもその変更を持たないことがあるので、初回も全部取り直す
    pendingFull = true;
    schedule();
  }

  function closeSource() {
    clearTimeout(reopenTimer);
    reopenTimer = undefined;
    source?.close();
    source = null;
  }

  function connect() {
    closeSource();
    const tenant = toValue(tenantId);
    const project = toValue(projectId);
    if (scope?.tenant !== tenant || scope?.project !== project) {
      generation += 1;
      resetPending();
      scope = tenant && project ? { tenant, project } : null;
    }
    if (!scope) return;

    const apiBase = (import.meta.env.VITE_API_BASE ?? '/api').replace(/\/$/, '');
    const eventSource = new EventSource(
      `${apiBase}/v1/tenants/${scope.tenant}/projects/${scope.project}/events`,
      { withCredentials: true },
    );
    eventSource.addEventListener('tasks', onTasks as EventListener);
    eventSource.addEventListener('open', onOpen);
    eventSource.addEventListener('error', () => {
      // デプロイ中の 502 のような非 200 の応答では、ブラウザは再接続せず閉じる
      if (eventSource.readyState === EventSource.CLOSED) {
        reopenTimer = setTimeout(connect, REOPEN_DELAY_MS);
      }
    });
    source = eventSource;
  }

  onMounted(connect);
  watch(() => [toValue(tenantId), toValue(projectId)], connect);
  onScopeDispose(() => {
    closeSource();
    resetPending();
    generation += 1;
    scope = null;
  });
}
