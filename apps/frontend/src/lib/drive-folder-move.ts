/**
 * フォルダの移動（`PATCH /v1/tenants/{tenant_id}/drive/folders/{folder_id}`）。
 *
 * プロジェクトが変わる移動で、フォルダか配下に共有（利用者指定・公開リンク）があると、サーバーは
 * 既定で 409 を返し、本文に消えることになる共有の数と置き場を載せる。利用者が同意したら
 * `revoke_shares: true` を付けて撃ち直すと、サーバーが共有を消して移す。
 *
 * 画面（フォルダを動かす操作）が出来たら、`askConsent` に `FolderMoveSharesDialog` を使う関数を
 * 渡して繋ぐ。
 */
import { fetchClient } from '@/lib/api-vue-query';
import type { components } from '@/generated/api';

const DRIVE_FOLDER_PATH = '/v1/tenants/{tenant_id}/drive/folders/{folder_id}' as const;

export type FolderMoveShares = components['schemas']['FolderMoveShares'];
type DriveFolder = components['schemas']['DriveFolderResponse'];

export type FolderMoveTarget = {
  tenantId: string;
  folderId: string;
  /** 移し先の親フォルダ。`null` でドライブ直下 */
  parentId: string | null;
};

export type FolderMoveResult =
  | { kind: 'moved'; folder: DriveFolder }
  /** 共有があって断られた。`shares` が消えることになる共有 */
  | { kind: 'needs-consent'; shares: FolderMoveShares }
  | { kind: 'cancelled' }
  | { kind: 'failed'; status: number | undefined };

/** 409 の本文から共有の一覧を取り出す。共有の衝突でない 409（プロジェクトルートの移動など）は `null`。 */
function sharesOf(body: unknown): FolderMoveShares | null {
  if (typeof body !== 'object' || body === null) return null;
  const shares = (body as { shares?: unknown }).shares;
  if (typeof shares !== 'object' || shares === null) return null;
  const { user_count, public_link_count, folders } = shares as Partial<FolderMoveShares>;
  if (
    typeof user_count !== 'number' ||
    typeof public_link_count !== 'number' ||
    !Array.isArray(folders)
  ) {
    return null;
  }
  return { user_count, public_link_count, folders };
}

/** 1 回だけ移す。共有があれば `needs-consent` で返す（消さない）。 */
export async function moveFolder(
  target: FolderMoveTarget,
  options: { revokeShares?: boolean; signal?: AbortSignal } = {},
): Promise<FolderMoveResult> {
  let result;
  try {
    result = await fetchClient.PATCH(DRIVE_FOLDER_PATH, {
      params: { path: { tenant_id: target.tenantId, folder_id: target.folderId } },
      body: {
        parent_id: target.parentId,
        ...(options.revokeShares ? { revoke_shares: true } : {}),
      },
      signal: options.signal,
    });
  } catch {
    // 通信そのものの失敗（オフライン、中継の切断）。中断は呼び出し側へそのまま伝える
    options.signal?.throwIfAborted();
    return { kind: 'failed', status: undefined };
  }
  if (!result.error) return { kind: 'moved', folder: result.data };
  if (result.response.status === 409) {
    const shares = sharesOf(result.error);
    if (shares) return { kind: 'needs-consent', shares };
  }
  return { kind: 'failed', status: result.response.status };
}

/**
 * 移す。共有があれば `askConsent` で利用者に尋ね、同意されたら共有を取り消して撃ち直す。
 * 取り消されたら何もしない（共有もフォルダも動かさない）。
 */
export async function moveFolderWithConsent(
  target: FolderMoveTarget,
  askConsent: (shares: FolderMoveShares) => Promise<boolean>,
  signal?: AbortSignal,
): Promise<FolderMoveResult> {
  const first = await moveFolder(target, { signal });
  if (first.kind !== 'needs-consent') return first;
  if (!(await askConsent(first.shares))) return { kind: 'cancelled' };
  const second = await moveFolder(target, { revokeShares: true, signal });
  // 同意の間に共有が増えても、旗付きの要求は消して移す。ここで再び尋ねる状態にはならない
  return second.kind === 'needs-consent' ? { kind: 'failed', status: 409 } : second;
}
