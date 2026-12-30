// タスク詳細ページの server data hook (https://vike.dev/data)。
// KFM の SSR 契約 (@/lib/markup-renderer/index.ts) の消費側:
// renderDescription はここ (サーバ) で一度だけ実行し、コンポーネントは
// descriptionHtml を v-html で受けるだけにする。クライアント再パースはしない
// (markup-renderer を client へ載せると +417.5 KB — kfm-client-registry テスト参照)。
// +data は既定で server-only のため、この import が client バンドルへ入ることはない。
import type { PageContextServer } from 'vike/types';

import { API_BASE } from '#/api-base';
import type { components } from '@/generated/api';
import { renderDescription } from '@/lib/markup-renderer';

type TaskByDisplayIds = components['schemas']['TaskByDisplayIdsResponse'];
type TaskDetail = components['schemas']['TaskDetailResponse'];
type ProjectResponse = components['schemas']['ProjectResponse'];

/**
 * SSR が表示用 ID から解いた UUID。client はこれでタスクの取得をすぐ始め、テナント一覧・
 * プロジェクト一覧からの解き直しを待たない（`useTaskDetail` の `resolvedIds`）。
 * どの表示用 ID から解いたかも載せ、別の URL の値を使わぬよう client が照らし合わせる。
 */
export type ResolvedTaskIds = {
  tenantDisplayId: string;
  projectKey: string;
  tenantId: string;
  projectId: string;
};

export type TaskRoute = {
  tenant: string;
  projectKey: string;
  taskId: string;
};

export type PublicAccess = {
  attachments: boolean;
  reviews: boolean;
};

type DataBase = {
  route: TaskRoute;
  /**
   * renderDescription (サーバ) の出力。説明が無い・取得に失敗した・本文が
   * MAX_DESCRIPTION_LENGTH を超える場合は null で、
   * 表示側はプレーンテキスト表示へフォールバックする (v-html には入らない)。
   */
  descriptionHtml: string | null;
  /** renderDescription へ渡した入力そのもの（最新の task.description と照合するキー）。 */
  descriptionSource: string | null;
  /** 解けなかった（入れない・見えない・取得の失敗・時間切れ）ときは null */
  resolved: ResolvedTaskIds | null;
};

export type MemberData = DataBase & { mode: 'member' };
export type PublicTaskData = DataBase & {
  mode: 'public';
  task: TaskDetail;
  publicAccess: PublicAccess;
};
export type ErrorData = DataBase & {
  mode: 'error';
  status: number;
  message: string;
  /** /auth/me が未認証（401/403）で、サインインすれば読めるかもしれないとき */
  unauthenticated?: boolean;
};
export type Data = MemberData | PublicTaskData | ErrorData;

const MAX_DESCRIPTION_LENGTH = 100_000;
const SSR_FETCH_BUDGET_MS = 3000;

const MESSAGES: Record<number, string> = {
  401: 'このタスクを見るにはサインインが必要です。',
  403: 'このアカウントでは閲覧できません。',
  404: 'このタスクは閲覧できません。',
  429: 'アクセスが集中しています。しばらくしてから再試行してください。',
};

function messageFor(status: number, detail?: string | null): string {
  if (status === 403 && detail === 'account-suspended') {
    return 'このアカウントは停止されています。';
  }
  return MESSAGES[status] ?? 'タスクを読み込めませんでした。';
}

async function errorFromResponse(
  route: TaskRoute,
  response: Response,
  unauthenticated = false,
): Promise<ErrorData> {
  const status = response.status;
  let detail: string | null = null;
  if (status === 403) {
    try {
      const body = (await response.json()) as { message?: unknown };
      detail = typeof body.message === 'string' ? body.message : null;
    } catch {
      detail = null;
    }
  }
  const suspended = status === 403 && detail === 'account-suspended';
  return {
    mode: 'error',
    route,
    descriptionHtml: null,
    descriptionSource: null,
    resolved: null,
    status,
    message: messageFor(status, detail),
    ...(unauthenticated && !suspended ? { unauthenticated: true } : {}),
  };
}

function isUuid(value: string): boolean {
  return /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(value);
}

/** 空・ドットセグメント・区切り文字を含むパス要素を拒否する。 */
function validSegment(value: string): boolean {
  return (
    value.length > 0 && value !== '.' && value !== '..' && !/[\/\\?#%\u0000-\u001f]/.test(value)
  );
}

function header(headers: Record<string, string> | null | undefined, name: string) {
  if (!headers) return undefined;
  const key = Object.keys(headers).find((k) => k.toLowerCase() === name);
  return key ? headers[key] : undefined;
}

function requestHeaders(pageContext: PageContextServer): Record<string, string> {
  const result: Record<string, string> = {};
  const cookie = header(pageContext.headers, 'cookie');
  if (cookie) result.cookie = cookie;
  const authorization = header(pageContext.headers, 'authorization');
  if (authorization) result.authorization = authorization;
  const forwarded = header(pageContext.headers, 'x-forwarded-for');
  if (forwarded) result['x-forwarded-for'] = forwarded;
  return result;
}

async function fetchRaw(url: string, headers: Record<string, string>, signal: AbortSignal) {
  return fetch(url, { headers, signal, redirect: 'manual' });
}

function emptyData(route: TaskRoute, mode: 'member'): MemberData {
  return { mode, route, descriptionHtml: null, descriptionSource: null, resolved: null };
}

function errorData(route: TaskRoute, status: number): ErrorData {
  return {
    mode: 'error',
    route,
    descriptionHtml: null,
    descriptionSource: null,
    resolved: null,
    status,
    message: messageFor(status),
  };
}

async function renderDescriptionFor(
  description: string,
  task: TaskDetail,
  tenantDisplayId: string,
  // 公開の画面は favicon を出さない（favicon の API が認証を要するため）
  linkFavicons = true,
): Promise<{ descriptionHtml: string | null; descriptionSource: string | null }> {
  if (!description || description.length > MAX_DESCRIPTION_LENGTH) {
    return { descriptionHtml: null, descriptionSource: null };
  }
  try {
    return {
      descriptionHtml: await renderDescription(description, {
        scope: `task-${task.id}`,
        taskRef: { tenant: tenantDisplayId },
        mentions: task.mentions ?? {},
        mentionTenant: tenantDisplayId,
        linkFavicons,
      }),
      descriptionSource: description,
    };
  } catch (error) {
    // 描画だけの失敗は原文のプレーンテキスト表示へ倒す（v-html には入れない）
    console.error('[task-description-data] render failed', error);
    return { descriptionHtml: null, descriptionSource: description };
  }
}

export async function data(pageContext: PageContextServer): Promise<Data> {
  const tenantDisplayId = String(pageContext.routeParams?.tenant ?? '');
  const projectKey = String(pageContext.routeParams?.projectKey ?? '');
  const taskId = String(pageContext.routeParams?.taskId ?? '');
  const route: TaskRoute = { tenant: tenantDisplayId, projectKey, taskId };

  if (!validSegment(tenantDisplayId) || !validSegment(projectKey) || !validSegment(taskId)) {
    return errorData(route, 404);
  }
  // 経路キーと連番キーの不一致を拒否する（ENG-42 を別のプロジェクトの URL で開かない）
  if (!isUuid(taskId)) {
    const dash = taskId.lastIndexOf('-');
    if (dash <= 0 || taskId.slice(0, dash) !== projectKey) {
      return errorData(route, 404);
    }
    if (!/^\d+$/.test(taskId.slice(dash + 1))) {
      return errorData(route, 404);
    }
  }

  const headers = requestHeaders(pageContext);
  const signal = AbortSignal.timeout(SSR_FETCH_BUDGET_MS);

  // 1. 認証済みなら既存の逆引きを先に使う
  let meStatus: number | null = null;
  try {
    const me = await fetchRaw(`${API_BASE}/v1/auth/me`, headers, signal);
    meStatus = me.status;
  } catch (error) {
    console.error('[task-description-data] SSR auth check failed', error);
    return errorData(route, 0);
  }

  if (meStatus >= 200 && meStatus < 300) {
    const path = [tenantDisplayId, projectKey, taskId].map(encodeURIComponent);
    try {
      const response = await fetchRaw(
        `${API_BASE}/v1/tenants/by-display-id/${path[0]}/projects/by-key/${path[1]}/tasks/${path[2]}`,
        headers,
        signal,
      );
      if (response.ok) {
        const task = (await response.json()) as TaskByDisplayIds;
        const resolved: ResolvedTaskIds = {
          tenantDisplayId,
          projectKey,
          tenantId: task.tenant_id,
          projectId: task.project_id,
        };
        const rendered = await renderDescriptionFor(task.description ?? '', task, tenantDisplayId);
        return { mode: 'member', route, resolved, ...rendered };
      }
      // 404 だけ公開へ倒す。scope 拒否などの 403 は匿名で再試行しない
      if (response.status !== 404) {
        return emptyData(route, 'member');
      }
    } catch (error) {
      console.error('[task-description-data] SSR data failed', error);
      return emptyData(route, 'member');
    }
  } else if (meStatus !== 401 && meStatus !== 403) {
    // 通信失敗・5xx・429 は公開へ倒さずエラーとして見せる
    return errorData(route, meStatus);
  }

  // 2. 公開の逆引きへ（同じ資格情報で）
  const unauthenticated = meStatus === 401 || meStatus === 403;
  if (!isUuid(taskId)) {
    try {
      const response = await fetchRaw(
        `${API_BASE}/v1/public/${encodeURIComponent(tenantDisplayId)}/tasks/${encodeURIComponent(taskId)}`,
        headers,
        signal,
      );
      if (!response.ok) {
        return await errorFromResponse(route, response, unauthenticated);
      }
      const publicAccess: PublicAccess = {
        attachments: response.headers.get('x-public-attachments') === 'true',
        reviews: response.headers.get('x-public-reviews') === 'true',
      };
      const body = (await response.json()) as TaskByDisplayIds;
      const resolved: ResolvedTaskIds = {
        tenantDisplayId,
        projectKey,
        tenantId: body.tenant_id,
        projectId: body.project_id,
      };
      const rendered = await renderDescriptionFor(
        body.description ?? '',
        body,
        tenantDisplayId,
        false,
      );
      return { mode: 'public', route, resolved, task: body, publicAccess, ...rendered };
    } catch (error) {
      console.error('[task-description-data] SSR public task failed', error);
      return errorData(route, 0);
    }
  }

  // UUID の URL は /public のプロジェクトで解決してから既存の get_task を使う
  try {
    const projectResponse = await fetchRaw(
      `${API_BASE}/v1/public/${encodeURIComponent(tenantDisplayId)}/projects/${encodeURIComponent(projectKey)}`,
      headers,
      signal,
    );
    if (!projectResponse.ok) {
      return await errorFromResponse(route, projectResponse, unauthenticated);
    }
    const publicAccess: PublicAccess = {
      attachments: projectResponse.headers.get('x-public-attachments') === 'true',
      reviews: projectResponse.headers.get('x-public-reviews') === 'true',
    };
    const project = (await projectResponse.json()) as ProjectResponse;
    const taskResponse = await fetchRaw(
      `${API_BASE}/v1/tenants/${project.tenant_id}/projects/${project.id}/tasks/${encodeURIComponent(taskId)}`,
      headers,
      signal,
    );
    if (!taskResponse.ok) {
      return await errorFromResponse(route, taskResponse, unauthenticated);
    }
    const task = (await taskResponse.json()) as TaskDetail;
    const resolved: ResolvedTaskIds = {
      tenantDisplayId,
      projectKey,
      tenantId: project.tenant_id,
      projectId: project.id,
    };
    const rendered = await renderDescriptionFor(
      task.description ?? '',
      task,
      tenantDisplayId,
      false,
    );
    return { mode: 'public', route, resolved, task, publicAccess, ...rendered };
  } catch (error) {
    console.error('[task-description-data] SSR public project failed', error);
    return errorData(route, 0);
  }
}
