import type { components } from '@/generated/api';
import { fetchClient } from '@/lib/api-vue-query';
import { UNASSIGNED_MEMBER } from '@/lib/calendar/filters';

type UnscheduledResponse = components['schemas']['UnscheduledResponse'];

export const UNSCHEDULED_PATH = '/v1/tenants/{tenant_id}/schedule/unscheduled' as const;
const UNSCHEDULED_COUNT_PATH = '/v1/tenants/{tenant_id}/schedule/unscheduled/count' as const;
/** 一ページの数。開いた一覧は、このページ単位で読む */
export const UNSCHEDULED_PAGE_LIMIT = 200;

/** 期間なしの口（件数と一覧）に共通の絞り。見えないプロジェクトは API が無視する */
export type UnscheduledFilter = {
  /** プロジェクトで絞る（プロジェクトのガント） */
  project_id?: string[];
  /** 担当者で絞る */
  user_id?: string[];
  /** 担当者のいない課題も通す */
  include_unassigned?: boolean;
};

/**
 * 選んだ担当者を期間なしの口の絞りに写す。API はガントの行と同じ規則（`matchesMembers` に担当なしの
 * 印を渡した時）で数える: 選んだ者のいずれかが担当していれば通し、担当者のいない課題は印を選んだ時だけ
 * 通す。何も選ばなければ絞らない。
 */
export function memberScope(
  memberIds: readonly string[],
): Pick<UnscheduledFilter, 'user_id' | 'include_unassigned'> {
  if (!memberIds.length) return {};
  const userIds = memberIds.filter((id) => id !== UNASSIGNED_MEMBER);
  return {
    ...(userIds.length ? { user_id: userIds } : {}),
    ...(memberIds.includes(UNASSIGNED_MEMBER) ? { include_unassigned: true } : {}),
  };
}

/** 期間の無い課題（開始予定日も締切も無い）の件数だけを引く。一覧は引かない */
export async function fetchUnscheduledCount(
  path: { tenant_id: string },
  query: UnscheduledFilter,
  signal?: AbortSignal,
): Promise<number> {
  const { data, error } = await fetchClient.GET(UNSCHEDULED_COUNT_PATH, {
    params: { path, query },
    signal,
  });
  if (error) throw error;
  return data.total;
}

/**
 * 期間の無い課題の一ページ（id 順の keyset）。権限の検めは予定の API と同じで、見えるプロジェクトの
 * 課題だけが返る。
 */
export async function fetchUnscheduledPage(
  path: { tenant_id: string },
  query: UnscheduledFilter & { limit: number },
  cursor: string | undefined,
  signal?: AbortSignal,
): Promise<UnscheduledResponse> {
  const { data, error } = await fetchClient.GET(UNSCHEDULED_PATH, {
    params: { path, query: { ...query, cursor } },
    signal,
  });
  if (error) throw error;
  return data;
}

/**
 * ガントの二つの口（予定と期間なし）に付ける、プロジェクトの絞り。プロジェクトのガントでは
 * 両方を同じプロジェクトで絞り、他のプロジェクトの課題が図にも期間なしの数にも混ざらないようにする。
 */
export function projectScope(projectId: string | null | undefined): { project_id?: string[] } {
  return projectId ? { project_id: [projectId] } : {};
}
