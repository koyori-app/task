import createFetchClient, { type Middleware } from 'openapi-fetch';
import { createClient } from '@koyori-app/openapi-vue-query';
import { computed, ref, shallowReactive, toValue, type MaybeRefOrGetter } from 'vue';
import { useInfiniteQuery, useQuery } from '@tanstack/vue-query';
import type { paths } from '@/generated/api';
import type { ProjectUuid, TenantUuid } from '@/lib/api-ids';
import { collectPages } from '@/lib/cursor-pages';

/** Session /me cache duration — auth source of truth refresh interval. */
export const AUTH_ME_STALE_TIME_MS = 60_000;
/**
 * プロジェクトの設定から引く一覧（ステータス・ラベル・種別・担当者候補）の staleTime。
 * 設定の画面が変更のたびに invalidate するので、その間の取り直しは要らない
 */
export const PROJECT_SETTINGS_STALE_TIME_MS = 60_000;
export const TASK_SEARCH_STALE_TIME_MS = 30_000;
export const MY_INVITATIONS_PATH = '/v1/invitations' as const;
const MY_INVITATIONS_PAGE_SIZE = 20;
const TENANT_AUDIT_LOGS_PATH = '/v1/tenants/{tenant_id}/audit-logs' as const;
const TENANT_AUDIT_LOGS_PAGE_SIZE = 50;
export const TENANT_INVITATIONS_PATH = '/v1/tenants/{tenant_id}/invitations' as const;
const TENANT_INVITATIONS_PAGE_SIZE = 20;

export const LIST_PROJECTS_PATH = '/v1/tenants/{tenant_id}/projects' as const;
export const TASK_SEARCH_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/search' as const;

export const fetchClient = createFetchClient<paths>({
  baseUrl: import.meta.env.VITE_API_BASE ?? '/api',
  fetch: (req: Request) => globalThis.fetch(req),
  credentials: 'include',
});

/** セッション切れを伝えてから /signin へ送るまでの待ち時間。 */
export const SESSION_EXPIRED_REDIRECT_DELAY_MS = 2_000;

/** 操作中の 401 でセッション切れを検知したか。レイアウトが「セッションが切れました」を出す。 */
export const sessionExpired = ref(false);

/** /signin への移動を、未保存を持つ画面が止めている間だけ真。レイアウトが文言を出し分ける。 */
export const sessionRedirectOnHold = ref(false);

/** 公開タスクの画面を表示中か。旧画面の遅れた 401 で転送を予約しないために見る。 */
export const publicViewActive = ref(false);

// 登録と解除を computed が追えるように reactive にする（レイアウトが画面の差し替えを見直す）
const sessionRedirectHolds = shallowReactive(new Set<() => boolean>());
// 移動の予約はこの 1 つだけ。ミドルウェアも useAuthSession も redirectToSignIn を通す
let sessionRedirectTimer: ReturnType<typeof setTimeout> | undefined;
let sessionRedirectUrl: () => string = () => '/signin';

/**
 * セッション切れの /signin への自動の移動を、`hold` が真を返す間は止める。返り値で登録を外す。
 * 未保存を持ち、サインインし直せば保存できる画面（共同編集）が、mount から unmount まで登録する。
 */
export function holdSessionRedirect(hold: () => boolean): () => void {
  sessionRedirectHolds.add(hold);
  return () => {
    sessionRedirectHolds.delete(hold);
  };
}

/** 移動を止める画面が今あるか。 */
export function sessionRedirectHeld(): boolean {
  return [...sessionRedirectHolds].some((hold) => hold());
}

/**
 * セッション切れを表示し、`delay` ms 後に `url()` へ移動する。止める画面がある間は
 * 移動せずに見直しを続ける。予約が既にあれば足さず、行き先だけを後の呼び出しのものに替える
 * （共同編集の 401 の後で /me が半認証と分かれば、/signin でなく 2FA の画面へ送る）。
 */
export function redirectToSignIn(url: () => string, delay: number): void {
  sessionExpired.value = true;
  sessionRedirectOnHold.value = sessionRedirectHeld();
  sessionRedirectUrl = url;
  if (sessionRedirectTimer !== undefined) return;
  const check = () => {
    sessionRedirectTimer = undefined;
    if (!sessionExpired.value) return;
    sessionRedirectOnHold.value = sessionRedirectHeld();
    if (sessionRedirectOnHold.value) {
      sessionRedirectTimer = setTimeout(check, SESSION_EXPIRED_REDIRECT_DELAY_MS);
      return;
    }
    window.location.assign(sessionRedirectUrl());
  };
  sessionRedirectTimer = setTimeout(check, delay);
}

/** 認証の通った応答を見た。セッション切れの表示を戻し、予約した移動を取り消す。 */
export function sessionRestored(): void {
  clearTimeout(sessionRedirectTimer);
  sessionRedirectTimer = undefined;
  sessionRedirectOnHold.value = false;
  sessionExpired.value = false;
}

/** 予約済みのサインイン画面への転送と表示を解除する（公開画面へ移ったとき）。 */
export function cancelSessionExpiredRedirect(): void {
  sessionRestored();
}

/**
 * 操作中の API が「セッションが無い」401 を返したら、表示を出して /signin へ送る
 * （未保存を持つ画面が止めている間は送らない）。
 * ログイン失敗（invalid-credentials / invalid-2fa-code）や、/me 自身（useAuthSession が扱う）は
 * 本文で区別して対象外にする。
 */
export const sessionExpiredMiddleware: Middleware = {
  async onResponse({ request, response }) {
    if (response.status !== 401) return undefined;
    if (new URL(request.url).pathname.endsWith('/v1/auth/me')) return undefined;
    const body = (await response
      .clone()
      .json()
      .catch(() => null)) as { message?: unknown } | null;
    if (body?.message !== 'unauthorized') return undefined;
    if (typeof window === 'undefined' || sessionExpired.value || publicViewActive.value)
      return undefined;
    // /auth/2fa は 401 を自分で「セッション切れ」として見せる
    if (['/signin', '/signup', '/auth/2fa'].includes(window.location.pathname)) return undefined;
    redirectToSignIn(() => '/signin', SESSION_EXPIRED_REDIRECT_DELAY_MS);
    return undefined;
  },
};

fetchClient.use(sessionExpiredMiddleware);

/** HTTP 状態。応答が無い（通信断）なら undefined。 */
export function queryErrorStatus(error: unknown): number | undefined {
  return (error as { response?: Response } | null)?.response?.status;
}

/**
 * /v1/auth/me の失敗がセッションの拒否か（401: 未ログイン / 403: 停止中・2FA の途中）。
 * 通信の失敗や 5xx はセッションの有無を示さない。
 */
export function isSessionRejected(error: unknown): boolean {
  const status = queryErrorStatus(error);
  return status === 401 || status === 403;
}

/** /me の再試行。拒否は確定なので再試行せず、5xx・通信断だけ 2 回まで。 */
const ME_RETRY_COUNT = 2;
export function meRetry(failureCount: number, error: unknown): boolean {
  return !isSessionRejected(error) && failureCount < ME_RETRY_COUNT;
}
const meRetryDelay = (attempt: number) => Math.min(1000 * 2 ** attempt, 10_000);

/** Typed TanStack Vue Query helpers for task OpenAPI paths. */
export const apiClient = createClient<paths>(fetchClient);

export const meQueryOptions = () =>
  apiClient.queryOptions('get', '/v1/auth/me', undefined, {
    staleTime: AUTH_ME_STALE_TIME_MS,
    retry: false,
  });

export const projectLabelsQueryOptions = (
  tenantId: TenantUuid | null | undefined,
  projectId: ProjectUuid | null | undefined,
) =>
  apiClient.queryOptions('get', '/v1/tenants/{tenant_id}/projects/{project_id}/labels', {
    params: { path: { tenant_id: tenantId ?? '', project_id: projectId ?? '' } },
  });

export const projectTaskTypesQueryOptions = (
  tenantId: TenantUuid | null | undefined,
  projectId: ProjectUuid | null | undefined,
) =>
  apiClient.queryOptions('get', '/v1/tenants/{tenant_id}/projects/{project_id}/task-types', {
    params: { path: { tenant_id: tenantId ?? '', project_id: projectId ?? '' } },
  });

export const projectsQueryOptions = (tenantId: TenantUuid | null | undefined) =>
  apiClient.queryOptions(
    'get',
    LIST_PROJECTS_PATH,
    { params: { path: { tenant_id: tenantId ?? '' } } },
    { staleTime: AUTH_ME_STALE_TIME_MS },
  );

export const taskSearchQueryOptions = (
  tenantId: string,
  projectId: string,
  query: string,
  pagination: { limit?: number; offset?: number } = {},
) =>
  apiClient.queryOptions(
    'get',
    TASK_SEARCH_PATH,
    {
      params: {
        path: { tenant_id: tenantId, project_id: projectId },
        query: { q: query, ...pagination },
      },
    },
    { staleTime: TASK_SEARCH_STALE_TIME_MS, retry: false },
  );

export function useProjectsQuery(tenantId: MaybeRefOrGetter<TenantUuid | null | undefined>) {
  const resolvedTenantId = computed(() => toValue(tenantId) ?? null);

  return useQuery(
    computed(() => {
      const id = resolvedTenantId.value;
      return {
        ...projectsQueryOptions(id),
        enabled: !!id,
      };
    }),
  );
}

export const ASSIGNABLE_USERS_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/assignable-users' as const;

/**
 * タスクの担当者に指定できる利用者。
 *
 * メンバー一覧（`/members`）は使わない。あちらはメンバー管理の口で
 * プロジェクト管理者しか読めず、担当者を触れる人が候補だけ 403 になる。
 * メンバー指定のない共有プロジェクトはテナント全体へ開放されるため、返る集合も違う。
 */
export function useAssignableUsersQuery(
  // 表示用 ID をそのまま渡させない（api-path-params の規則）。解決済みの UUID を受ける
  tenantId: MaybeRefOrGetter<TenantUuid | null | undefined>,
  projectId: MaybeRefOrGetter<ProjectUuid | null | undefined>,
) {
  return useQuery(
    computed(() => {
      const tenantUuid = toValue(tenantId);
      const projectUuid = toValue(projectId);
      // 非 null は enabled で担保する（未解決のうちは問い合わせない）
      const params = {
        params: { path: { tenant_id: tenantUuid!, project_id: projectUuid! } },
      };
      return {
        queryKey: ['get', ASSIGNABLE_USERS_PATH, params],
        queryFn: async ({ signal }: { signal: AbortSignal }) => {
          const { data, error } = await fetchClient.GET(ASSIGNABLE_USERS_PATH, {
            ...params,
            signal,
          });
          if (error) throw error;
          return data;
        },
        enabled: !!tenantUuid && !!projectUuid,
        staleTime: PROJECT_SETTINGS_STALE_TIME_MS,
      };
    }),
  );
}

const USER_PROFILE_PATH = '/v1/tenants/{tenant_id}/users/{user_id}' as const;

/**
 * テナント内の利用者のプロフィール。見つからなければ `null`。
 *
 * テナントに関わらない利用者も 404 で返る（存在を明かさない）。
 * それ以外の失敗は `status` を付けて投げる（閲覧者が客分なら 403）。
 *
 * `options.staleTime` はキャッシュを新鮮と見なす間（ms）。メンションの札のカードは `Infinity` を渡し、
 * 同じ人を開き直しても取りに行かない。プロフィールの画面は渡さず、開くたびに取り直す。
 *
 * `options.abortable` を偽にすると、取得に AbortSignal を渡さない。TanStack Query は signal を使わぬ取得を、
 * 最後の購読者が外れても（カードを閉じる・別の人へ移る）中断せず、結果をキャッシュに入れる。
 * 既定は渡す（プロフィールの画面を離れたら中断する）。
 */
export function useUserProfileQuery(
  tenantId: MaybeRefOrGetter<TenantUuid | null | undefined>,
  userId: MaybeRefOrGetter<string>,
  options?: { staleTime?: number; abortable?: boolean },
) {
  return useQuery(
    computed(() => {
      const tenantUuid = toValue(tenantId);
      const userUuid = toValue(userId);
      // 非 null は enabled で担保する（未解決のうちは問い合わせない）
      const params = { params: { path: { tenant_id: tenantUuid!, user_id: userUuid } } };
      return {
        queryKey: ['get', USER_PROFILE_PATH, params],
        // signal は context の getter で、触れた時点で「使った」と見なされる（分割代入で受けない）
        queryFn: async (context: { signal: AbortSignal }) => {
          const { data, error, response } = await fetchClient.GET(USER_PROFILE_PATH, {
            ...params,
            ...(options?.abortable === false ? {} : { signal: context.signal }),
          });
          if (response.status === 404) return null;
          if (error) throw Object.assign(new Error(error.message), { status: response.status });
          return data;
        },
        enabled: !!tenantUuid && !!userUuid,
        retry: false,
        ...(options?.staleTime !== undefined ? { staleTime: options.staleTime } : {}),
      };
    }),
  );
}

export function useMeQuery(options?: { enabled?: MaybeRefOrGetter<boolean> }) {
  return apiClient.useQuery('get', '/v1/auth/me', undefined, {
    staleTime: AUTH_ME_STALE_TIME_MS,
    retry: meRetry,
    retryDelay: meRetryDelay,
    ...(options?.enabled !== undefined ? { enabled: options.enabled } : {}),
  });
}

export function useMyInvitationsQuery(options?: { enabled?: MaybeRefOrGetter<boolean> }) {
  return useInfiniteQuery({
    queryKey: ['get', MY_INVITATIONS_PATH],
    initialPageParam: null as string | null,
    queryFn: async ({ pageParam, signal }) => {
      const { data, error, response } = await fetchClient.GET(MY_INVITATIONS_PATH, {
        params: { query: { limit: MY_INVITATIONS_PAGE_SIZE, cursor: pageParam ?? undefined } },
        signal,
      });
      if (!response.ok || !data) {
        throw Object.assign(new Error(error?.message ?? 'Invitation list unavailable'), {
          status: response.status,
        });
      }
      return data;
    },
    getNextPageParam: (lastPage) =>
      typeof lastPage.next_cursor === 'string' && lastPage.next_cursor.length > 0
        ? lastPage.next_cursor
        : undefined,
    staleTime: AUTH_ME_STALE_TIME_MS,
    retry: false,
    enabled: () => toValue(options?.enabled) ?? true,
  });
}

export function useTenantAuditLogsQuery(
  tenantId: string,
  options?: { enabled?: MaybeRefOrGetter<boolean> },
) {
  const path = { tenant_id: tenantId };
  return useInfiniteQuery({
    queryKey: ['get', TENANT_AUDIT_LOGS_PATH, { params: { path } }],
    initialPageParam: null as string | null,
    queryFn: async ({ pageParam, signal }) => {
      const { data, error, response } = await fetchClient.GET(TENANT_AUDIT_LOGS_PATH, {
        params: {
          path,
          query: { limit: TENANT_AUDIT_LOGS_PAGE_SIZE, cursor: pageParam ?? undefined },
        },
        signal,
      });
      if (!response.ok || !data) {
        throw Object.assign(new Error(error?.message ?? 'Audit logs unavailable'), {
          status: response.status,
        });
      }
      return data;
    },
    getNextPageParam: (lastPage) => lastPage.next_cursor || undefined,
    retry: false,
    enabled: () => toValue(options?.enabled) ?? true,
  });
}

export function useTenantInvitationsQuery(
  tenantId: string,
  options?: { enabled?: MaybeRefOrGetter<boolean> },
) {
  const path = { tenant_id: tenantId };
  return useInfiniteQuery({
    queryKey: ['get', TENANT_INVITATIONS_PATH, { params: { path } }],
    initialPageParam: null as string | null,
    queryFn: async ({ pageParam, signal }) => {
      const { data, error, response } = await fetchClient.GET(TENANT_INVITATIONS_PATH, {
        params: {
          path,
          query: { limit: TENANT_INVITATIONS_PAGE_SIZE, cursor: pageParam ?? undefined },
        },
        signal,
      });
      if (!response.ok || !data) {
        throw Object.assign(new Error(error?.message ?? 'Tenant invitations unavailable'), {
          status: response.status,
        });
      }
      return data;
    },
    getNextPageParam: (lastPage) => lastPage.next_cursor || undefined,
    retry: false,
    enabled: () => toValue(options?.enabled) ?? true,
  });
}

export function useAcceptMyInvitationMutation() {
  return apiClient.useMutation('post', '/v1/invitations/{invitation_id}/accept');
}

export function useDeclineInvitationMutation() {
  return apiClient.useMutation('delete', '/v1/invitations/{invitation_id}');
}

/** 一覧とサイドバーの未読数は、この前方一致の queryKey でまとめて invalidate する */
export const NOTIFICATIONS_PATH = '/v1/users/me/notifications' as const;
const NOTIFICATIONS_PAGE_SIZE = 30;

async function fetchNotifications(query: { limit: number; cursor?: string }, signal: AbortSignal) {
  const { data, error, response } = await fetchClient.GET(NOTIFICATIONS_PATH, {
    params: { query },
    signal,
  });
  if (!response.ok || !data) {
    throw Object.assign(new Error(error?.message ?? 'Notification list unavailable'), {
      status: response.status,
    });
  }
  return data;
}

export function useNotificationsQuery() {
  return useInfiniteQuery({
    queryKey: ['get', NOTIFICATIONS_PATH, 'list'],
    initialPageParam: null as string | null,
    queryFn: ({ pageParam, signal }) =>
      fetchNotifications(
        { limit: NOTIFICATIONS_PAGE_SIZE, cursor: pageParam ?? undefined },
        signal,
      ),
    getNextPageParam: (lastPage) =>
      typeof lastPage.next_cursor === 'string' && lastPage.next_cursor.length > 0
        ? lastPage.next_cursor
        : undefined,
    retry: false,
  });
}

/** サイドバーの未読数。通知を届ける SSE が無いので 60 秒ごとに取り直す */
export function useUnreadNotificationCountQuery() {
  return useQuery({
    queryKey: ['get', NOTIFICATIONS_PATH, 'unread-count'],
    queryFn: async ({ signal }) => {
      const data = await fetchNotifications({ limit: 1 }, signal);
      return typeof data.unread_count === 'number' ? data.unread_count : 0;
    },
    refetchInterval: 60_000,
    staleTime: 30_000,
    retry: false,
  });
}

export function useMarkNotificationReadMutation() {
  return apiClient.useMutation('patch', '/v1/users/me/notifications/{id}/read');
}

export function useMarkAllNotificationsReadMutation() {
  return apiClient.useMutation('patch', '/v1/users/me/notifications/read-all');
}

/** 有効な OAuth ログインプロバイダー一覧（backend 起動時に固定されるため長めにキャッシュ）。 */
export function useOAuthProvidersQuery() {
  return apiClient.useQuery('get', '/v1/auth/oauth/providers', undefined, {
    staleTime: Infinity,
    retry: false,
  });
}

export const personalTokensQueryOptions = () =>
  apiClient.queryOptions('get', '/v1/personal_tokens', undefined, { retry: false });

export function usePersonalTokensQuery() {
  return apiClient.useQuery('get', '/v1/personal_tokens', undefined, { retry: false });
}

export function useCreatePersonalTokenMutation() {
  return apiClient.useMutation('post', '/v1/personal_tokens');
}

export function useRevokePersonalTokenMutation() {
  return apiClient.useMutation('delete', '/v1/personal_tokens/{id}');
}

/** MCP の OAuth の同意画面: 認可の要求を確かめ、画面に出す中身を得る。 */
export function usePreviewAuthorizationMutation() {
  return apiClient.useMutation('post', '/v1/oauth_grants/preview');
}

export function useApproveAuthorizationMutation() {
  return apiClient.useMutation('post', '/v1/oauth_grants/authorize');
}

export function useDenyAuthorizationMutation() {
  return apiClient.useMutation('post', '/v1/oauth_grants/deny');
}

/** 連携中のアプリ（自分の OAuth の許可）。 */
export const oauthGrantsQueryOptions = () =>
  apiClient.queryOptions('get', '/v1/oauth_grants', undefined, { retry: false });

export function useOAuthGrantsQuery() {
  return apiClient.useQuery('get', '/v1/oauth_grants', undefined, { retry: false });
}

export function useRevokeOAuthGrantMutation() {
  return apiClient.useMutation('delete', '/v1/oauth_grants/{id}');
}

export const devicesQueryOptions = () =>
  apiClient.queryOptions('get', '/v1/users/me/devices', undefined, { retry: false });

export function useDevicesQuery() {
  return apiClient.useQuery('get', '/v1/users/me/devices', undefined, { retry: false });
}

export function useRevokeDeviceMutation() {
  return apiClient.useMutation('delete', '/v1/users/me/devices/{id}');
}

export function useCreateDesktopAuthCodeMutation() {
  return apiClient.useMutation('post', '/v1/desktop/auth/codes');
}

/** テナント一覧の取得の定義。store・URL の解決・画面がこの 1 つを共有する（TASK-653） */
export const tenantsQueryOptions = () =>
  apiClient.queryOptions('get', '/v1/tenants', undefined, {
    staleTime: AUTH_ME_STALE_TIME_MS,
    retry: false,
  });

export function useTenantsQuery(options?: { enabled?: MaybeRefOrGetter<boolean> }) {
  return apiClient.useQuery('get', '/v1/tenants', undefined, {
    staleTime: AUTH_ME_STALE_TIME_MS,
    retry: false,
    ...(options?.enabled !== undefined ? { enabled: options.enabled } : {}),
  });
}

export const REVIEWS_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/reviews' as const;
export const REVIEW_FINDINGS_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/review-findings' as const;
export const REVIEWED_PRS_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/reviews/pull-requests' as const;
export const REVIEW_SUMMARY_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/reviews/summary' as const;

/** レビューのある PR の一覧（集計つき）。 */
export function useReviewedPullRequestsQuery(tenantId: string, projectId: string) {
  return apiClient.useQuery(
    'get',
    REVIEWED_PRS_PATH,
    { params: { path: { tenant_id: tenantId, project_id: projectId } } },
    { retry: false },
  );
}

export function useReviewRoundsQuery(
  tenantId: string,
  projectId: string,
  pr: MaybeRefOrGetter<number | null>,
) {
  return useQuery(
    computed(() => {
      const prNumber = toValue(pr);
      const path = { tenant_id: tenantId, project_id: projectId };
      return {
        ...apiClient.queryOptions(
          'get',
          REVIEWS_PATH,
          { params: { path, query: { pr: prNumber ?? 0 } } },
          { retry: false },
        ),
        queryFn: async ({ signal }: { signal: AbortSignal }) => {
          const pages = await collectPages(async (cursor) => {
            const { data, error, response } = await fetchClient.GET(REVIEWS_PATH, {
              params: {
                path,
                query: cursor ? { pr: prNumber ?? 0, cursor } : { pr: prNumber ?? 0 },
              },
              signal,
            });
            if (error) throw error;
            return { data: data!, response };
          }, signal);
          return pages.flat();
        },
        enabled: prNumber !== null,
      };
    }),
  );
}

export function useReviewFindingsQuery(
  tenantId: string,
  projectId: string,
  pr: MaybeRefOrGetter<number | null>,
) {
  return useQuery(
    computed(() => {
      const prNumber = toValue(pr);
      return {
        ...apiClient.queryOptions(
          'get',
          REVIEW_FINDINGS_PATH,
          {
            params: {
              path: { tenant_id: tenantId, project_id: projectId },
              query: { pr: prNumber ?? 0 },
            },
          },
          { retry: false },
        ),
        enabled: prNumber !== null,
      };
    }),
  );
}

export function useReviewSummaryQuery(
  tenantId: string,
  projectId: string,
  pr: MaybeRefOrGetter<number | null>,
) {
  return useQuery(
    computed(() => {
      const prNumber = toValue(pr);
      return {
        ...apiClient.queryOptions(
          'get',
          REVIEW_SUMMARY_PATH,
          {
            params: {
              path: { tenant_id: tenantId, project_id: projectId },
              query: { pr: prNumber ?? 0 },
            },
          },
          { retry: false },
        ),
        enabled: prNumber !== null,
      };
    }),
  );
}

export function useCreateReviewMutation() {
  return apiClient.useMutation('post', REVIEWS_PATH);
}

export function useUpdateFindingStateMutation() {
  return apiClient.useMutation(
    'patch',
    '/v1/tenants/{tenant_id}/projects/{project_id}/review-findings/{id}',
  );
}

export function useLoginMutation() {
  return apiClient.useMutation('post', '/v1/auth/login');
}

export function useTotpSetupMutation() {
  return apiClient.useMutation('post', '/v1/auth/2fa/totp/setup');
}

export function useTotpVerifySetupMutation() {
  return apiClient.useMutation('post', '/v1/auth/2fa/totp/verify-setup', { gcTime: 0 }); // リカバリーコードを返す。キャッシュに残さない
}

export function useVerifyTwoFactorMutation() {
  return apiClient.useMutation('post', '/v1/auth/2fa/verify');
}

export function useDeleteTotpMutation() {
  return apiClient.useMutation('delete', '/v1/auth/2fa/totp');
}

export function useRegenerateRecoveryCodesMutation() {
  return apiClient.useMutation('post', '/v1/auth/2fa/recovery-codes/regenerate', {
    gcTime: 0, // リカバリーコードを返す。キャッシュに残さない
  });
}

export function useRegisterMutation() {
  return apiClient.useMutation('post', '/v1/auth/register');
}

export function useUpdateProfileMutation() {
  return apiClient.useMutation('patch', '/v1/auth/me');
}

export function useLogoutMutation() {
  return apiClient.useMutation('post', '/v1/auth/logout');
}

export function useVerifyEmailMutation() {
  return apiClient.useMutation('post', '/v1/auth/verify-email');
}

export function useResendVerificationEmailMutation() {
  return apiClient.useMutation('post', '/v1/auth/resend-verification-email');
}

export function usePasswordResetRequestMutation() {
  return apiClient.useMutation('post', '/v1/auth/password-reset/request');
}

export function usePasswordResetVerifyMutation() {
  return apiClient.useMutation('post', '/v1/auth/password-reset/verify');
}

export function usePasswordResetCompleteMutation() {
  return apiClient.useMutation('post', '/v1/auth/password-reset/complete');
}

/** 連携済み OAuth プロバイダー。設定画面の認証方法セクションで一覧と解除に使う。 */
export const oauthConnectionsQueryOptions = () =>
  apiClient.queryOptions('get', '/v1/auth/oauth/connections', undefined, { retry: false });

export function useOAuthConnectionsQuery() {
  return apiClient.useQuery('get', '/v1/auth/oauth/connections', undefined, { retry: false });
}

/**
 * 登録済みパスキー。認証方法セクションでは件数だけ使う。
 * backend は「パスワード・OAuth 連携・パスキー」を合わせて最後の1つを守るので、
 * 解除できるかの見立てをサーバーと揃えるために数える。
 */
export function usePasskeysQuery() {
  return apiClient.useQuery('get', '/v1/auth/passkeys', undefined, { retry: false });
}

export function useDisconnectOAuthMutation() {
  return apiClient.useMutation('delete', '/v1/auth/oauth/connections/{provider}');
}

/** OAuth だけで登録した利用者の初回パスワード設定。 */
export function useSetPasswordMutation() {
  return apiClient.useMutation('post', '/v1/auth/password');
}

export function usePasswordChangeMutation() {
  return apiClient.useMutation('post', '/v1/auth/password/change');
}

export const DRIVE_FOLDERS_PATH = '/v1/tenants/{tenant_id}/drive/folders' as const;
export const DRIVE_FILES_PATH = '/v1/tenants/{tenant_id}/drive/files' as const;
export const DRIVE_FILE_PATH = '/v1/tenants/{tenant_id}/drive/files/{id}' as const;
const DRIVE_FILE_CONTENT_UPDATE_PATH = '/v1/tenants/{tenant_id}/drive/files/{id}/content' as const;
const DRIVE_FILE_TASKS_PATH = '/v1/tenants/{tenant_id}/drive/files/{id}/tasks' as const;
const DRIVE_FILE_CONTENT_PATH = '/v1/drive/files/{id}/content' as const;
// ドキュメントの共同編集（docs/dev/design/document-collab.md）
export const DRIVE_FILE_COLLAB_PATH = '/v1/tenants/{tenant_id}/drive/files/{id}/collab' as const;
export const DRIVE_FILE_COLLAB_UPDATES_PATH =
  '/v1/tenants/{tenant_id}/drive/files/{id}/collab/updates' as const;
export const DRIVE_FILE_COLLAB_AWARENESS_PATH =
  '/v1/tenants/{tenant_id}/drive/files/{id}/collab/awareness' as const;
export const DRIVE_FILE_COLLAB_FLUSH_PATH =
  '/v1/tenants/{tenant_id}/drive/files/{id}/collab/flush' as const;
/** SSE。EventSource で開くので fetchClient は通さない */
export const DRIVE_FILE_COLLAB_EVENTS_PATH =
  '/v1/tenants/{tenant_id}/drive/files/{id}/collab/events' as const;
const DRIVE_FILE_REVISIONS_PATH = '/v1/tenants/{tenant_id}/drive/files/{id}/revisions' as const;
const DRIVE_FILE_REVISION_PATH =
  '/v1/tenants/{tenant_id}/drive/files/{id}/revisions/{revision_id}' as const;

/** ドキュメント一覧の取得件数（API の上限）。 */
export const DOCUMENT_LIST_LIMIT = 200;

/** プロジェクトのルートフォルダ（ドキュメント置き場）。呼び出し側は先頭 1 件を使う。 */
export const projectRootFoldersQueryOptions = (
  tenantId: TenantUuid | null | undefined,
  projectId: ProjectUuid | null | undefined,
) =>
  apiClient.queryOptions('get', DRIVE_FOLDERS_PATH, {
    params: {
      path: { tenant_id: tenantId ?? '' },
      query: { project_id: projectId ?? '', root_only: true },
    },
  });

/** ルートフォルダ直下の `.md`（名前順）。`q` はファイル名の部分一致。 */
export const projectDocumentsQueryOptions = (
  tenantId: TenantUuid | null | undefined,
  folderId: string | null | undefined,
  q: string,
) =>
  apiClient.queryOptions('get', DRIVE_FILES_PATH, {
    params: {
      path: { tenant_id: tenantId ?? '' },
      query: {
        folder_id: folderId ?? '',
        mime_type: 'text/markdown',
        sort: 'name_asc',
        limit: DOCUMENT_LIST_LIMIT,
        ...(q ? { q } : {}),
      },
    },
  });

export const driveFileQueryOptions = (tenantId: TenantUuid | null | undefined, fileId: string) =>
  apiClient.queryOptions('get', DRIVE_FILE_PATH, {
    params: { path: { tenant_id: tenantId ?? '', id: fileId } },
  });

export const driveFileTasksQueryOptions = (
  tenantId: TenantUuid | null | undefined,
  fileId: string,
) =>
  apiClient.queryOptions('get', DRIVE_FILE_TASKS_PATH, {
    params: { path: { tenant_id: tenantId ?? '', id: fileId } },
  });

/** ドキュメントの版の一覧（新しい順、本文なし） */
export const driveFileRevisionsQueryOptions = (
  tenantId: TenantUuid | null | undefined,
  fileId: string,
) =>
  apiClient.queryOptions('get', DRIVE_FILE_REVISIONS_PATH, {
    params: { path: { tenant_id: tenantId ?? '', id: fileId } },
  });

/** ドキュメントの 1 つの版（本文つき）。版は書き換わらないこともあるが、窓の中は上書きされる */
export const driveFileRevisionQueryOptions = (
  tenantId: TenantUuid | null | undefined,
  fileId: string,
  revisionId: string,
) =>
  apiClient.queryOptions('get', DRIVE_FILE_REVISION_PATH, {
    params: { path: { tenant_id: tenantId ?? '', id: fileId, revision_id: revisionId } },
  });

const TASK_DESCRIPTION_REVISIONS_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/description-revisions' as const;
export const TASK_DESCRIPTION_REVISION_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/description-revisions/{revision_id}' as const;

/** タスクの説明の版の一覧（新しい順、本文なし） */
export const taskDescriptionRevisionsQueryOptions = (
  tenantId: TenantUuid | null | undefined,
  projectId: ProjectUuid | null | undefined,
  taskId: string,
) =>
  apiClient.queryOptions('get', TASK_DESCRIPTION_REVISIONS_PATH, {
    params: { path: { tenant_id: tenantId ?? '', project_id: projectId ?? '', id: taskId } },
  });

/** タスクの説明の 1 つの版（本文つき。版は書き換わらない） */
export const taskDescriptionRevisionQueryOptions = (
  tenantId: TenantUuid | null | undefined,
  projectId: ProjectUuid | null | undefined,
  taskId: string,
  revisionId: string,
) =>
  apiClient.queryOptions('get', TASK_DESCRIPTION_REVISION_PATH, {
    params: {
      path: {
        tenant_id: tenantId ?? '',
        project_id: projectId ?? '',
        id: taskId,
        revision_id: revisionId,
      },
    },
  });

/**
 * ファイル本文（テキスト）。配信は `Last-Modified` 付きで `Cache-Control` が無く、
 * ブラウザが経験則で古い本文を返しうるので、毎回 `ETag` で確かめさせる（`no-cache`）。
 */
export type DriveFileContent = {
  body: string;
  /** 本文と同じ応答の `ETag`。`If-Match` はこれに結び付ける（メタデータの ETag は別取得で食い違いうる） */
  etag: string | null;
};

export const driveFileContentQueryOptions = (fileId: string) => {
  const init = { params: { path: { id: fileId } } };
  return {
    queryKey: ['get', DRIVE_FILE_CONTENT_PATH, init] as const,
    queryFn: async ({ signal }: { signal: AbortSignal }): Promise<DriveFileContent> => {
      const { data, error, response } = await fetchClient.GET(DRIVE_FILE_CONTENT_PATH, {
        ...init,
        parseAs: 'text',
        cache: 'no-cache',
        signal,
      });
      if (error !== undefined) throw error;
      return { body: data, etag: response.headers.get('ETag') };
    },
  };
};

export function createTestApiClient(fetchImpl: (input: Request) => Promise<Response>) {
  return createClient<paths>(
    createFetchClient<paths>({
      baseUrl: 'http://test.local/api',
      fetch: fetchImpl,
    }),
  );
}

// ---- 管理者（認証復旧・一般登録ポリシー） ----

export function useAdminUsersQuery() {
  return apiClient.useQuery('get', '/v1/admin/users', undefined, { retry: false });
}

/** id が変わったらキーも取得先も追従する（前の利用者の認証方法を残さない）。 */
export function useAdminAuthMethodsQuery(id: MaybeRefOrGetter<string>) {
  return useQuery(
    computed(() => {
      const params = { params: { path: { id: toValue(id) } } };
      return {
        queryKey: ['get', '/v1/admin/users/{id}/auth-methods', params],
        queryFn: async ({ signal }: { signal: AbortSignal }) => {
          const { data, error } = await fetchClient.GET('/v1/admin/users/{id}/auth-methods', {
            ...params,
            signal,
          });
          if (error) throw error;
          return data!;
        },
        retry: false,
      };
    }),
  );
}

export function useAdminCreateUserMutation() {
  return apiClient.useMutation('post', '/v1/admin/users');
}

export function useAdminUpdateUserMutation() {
  return apiClient.useMutation('patch', '/v1/admin/users/{id}');
}

export function useAdminPasswordResetMutation() {
  return apiClient.useMutation('post', '/v1/admin/users/{id}/password-reset');
}

export function useAdminReset2faMutation() {
  return apiClient.useMutation('post', '/v1/admin/users/{id}/reset-2fa');
}

export function useAdminDeletePasskeyMutation() {
  return apiClient.useMutation('delete', '/v1/admin/users/{id}/passkeys/{passkey_id}');
}

export function useAdminDisconnectOAuthMutation() {
  return apiClient.useMutation('delete', '/v1/admin/users/{id}/oauth/{provider}');
}

export function useAdminSystemSettingsQuery() {
  return apiClient.useQuery('get', '/v1/admin/system/settings', undefined, { retry: false });
}

export function useAdminUpdateSystemSettingsMutation() {
  return apiClient.useMutation('patch', '/v1/admin/system/settings');
}
