/**
 * フォルダの移動（`PATCH /v1/tenants/{tenant_id}/drive/folders/{folder_id}`）。
 *
 * プロジェクトが変わる移動で、共有があると、サーバーは既定で 409 を返し、本文に共有の数と置き場を載せる。
 * 共有は二種類ある。
 * - 動かすフォルダと配下の共有（`source_shares`）: 同意すると `revoke_shares: true` で消して移す
 * - 移し先のフォルダと祖先の共有（`destination_shares`）: 同意すると `accept_destination_shares: true` で、
 *   共有は消さずに移す（移した物がその共有から見えるようになる）
 * 両方に当たるときは、両方の同意が要る。
 *
 * 画面（フォルダを動かす操作）が出来たら、`askConsent` に `FolderMoveSharesDialog` を使う関数を
 * 渡して繋ぐ。
 */
import { fetchClient } from '@/lib/api-vue-query';
import type { components } from '@/generated/api';

const DRIVE_FOLDER_PATH = '/v1/tenants/{tenant_id}/drive/folders/{folder_id}' as const;

type FolderMoveShares = components['schemas']['FolderMoveShares'];
type DriveFolder = components['schemas']['DriveFolderResponse'];

export type FolderMoveTarget = {
  tenantId: string;
  folderId: string;
  /** 移し先の親フォルダ。`null` でドライブ直下 */
  parentId: string | null;
};

/** まだ同意を得ていない共有。無い側は `undefined` */
export type FolderMoveConsent = {
  sourceShares?: FolderMoveShares;
  destinationShares?: FolderMoveShares;
};

export type FolderMoveOptions = {
  /** 動かす側の共有を消して移すことへの同意 */
  revokeShares?: boolean;
  /** 移し先の共有から、移した物が見えるようになることへの同意 */
  acceptDestinationShares?: boolean;
  signal?: AbortSignal;
};

export type FolderMoveResult =
  | { kind: 'moved'; folder: DriveFolder }
  /** 共有があって断られた。`consent` が、まだ同意を得ていない共有 */
  | { kind: 'needs-consent'; consent: FolderMoveConsent }
  | { kind: 'cancelled' }
  | { kind: 'failed'; status: number | undefined };

function sharesOf(value: unknown): FolderMoveShares | undefined {
  if (typeof value !== 'object' || value === null) return undefined;
  const { user_count, public_link_count, folders } = value as Partial<FolderMoveShares>;
  if (
    typeof user_count !== 'number' ||
    typeof public_link_count !== 'number' ||
    !Array.isArray(folders)
  ) {
    return undefined;
  }
  return { user_count, public_link_count, folders };
}

/** 409 の本文から、同意の要る共有を取り出す。共有の衝突でない 409（プロジェクトルートなど）は `null`。 */
function consentOf(body: unknown): FolderMoveConsent | null {
  if (typeof body !== 'object' || body === null) return null;
  const { source_shares, destination_shares } = body as Record<string, unknown>;
  const consent = {
    sourceShares: sharesOf(source_shares),
    destinationShares: sharesOf(destination_shares),
  };
  return consent.sourceShares || consent.destinationShares ? consent : null;
}

/** 1 回だけ移す。同意の要る共有があれば `needs-consent` で返す（消しも移しもしない）。 */
export async function moveFolder(
  target: FolderMoveTarget,
  options: FolderMoveOptions = {},
): Promise<FolderMoveResult> {
  let result;
  try {
    result = await fetchClient.PATCH(DRIVE_FOLDER_PATH, {
      params: { path: { tenant_id: target.tenantId, folder_id: target.folderId } },
      body: {
        parent_id: target.parentId,
        ...(options.revokeShares ? { revoke_shares: true } : {}),
        ...(options.acceptDestinationShares ? { accept_destination_shares: true } : {}),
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
    const consent = consentOf(result.error);
    if (consent) return { kind: 'needs-consent', consent };
  }
  return { kind: 'failed', status: result.response.status };
}

/**
 * 移す。共有があれば `askConsent` で利用者に尋ね、同意されたら、尋ねた種類の旗を付けて撃ち直す。
 * 取り消されたら何もしない（共有もフォルダも動かさない）。
 */
export async function moveFolderWithConsent(
  target: FolderMoveTarget,
  askConsent: (consent: FolderMoveConsent) => Promise<boolean>,
  signal?: AbortSignal,
): Promise<FolderMoveResult> {
  const first = await moveFolder(target, { signal });
  if (first.kind !== 'needs-consent') return first;
  if (!(await askConsent(first.consent))) return { kind: 'cancelled' };
  const second = await moveFolder(target, {
    revokeShares: first.consent.sourceShares !== undefined,
    acceptDestinationShares: first.consent.destinationShares !== undefined,
    signal,
  });
  // 同意の間に共有が増えた場合など。ここで尋ね直さず、失敗として返す
  return second.kind === 'needs-consent' ? { kind: 'failed', status: 409 } : second;
}
