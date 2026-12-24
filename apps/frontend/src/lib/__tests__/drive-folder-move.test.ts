import { beforeEach, describe, expect, it, vi } from 'vitest';

const patch = vi.hoisted(() => vi.fn());
vi.mock('@/lib/api-vue-query', () => ({ fetchClient: { PATCH: patch } }));

import { moveFolder, moveFolderWithConsent } from '../drive-folder-move';

const target = { tenantId: 't1', folderId: 'f1', parentId: 'p1' };
const shares = {
  user_count: 2,
  public_link_count: 1,
  folders: [{ id: 'f1', name: 'shared', user_count: 2, public_link_count: 1 }],
};
const folder = { id: 'f1', name: 'shared', project_id: 'proj' };

const ok = () => ({ data: folder, response: { status: 200 } });
const conflict = (error: unknown = { message: 'folder-has-shares', shares }) => ({
  error,
  response: { status: 409 },
});

beforeEach(() => patch.mockReset());

describe('moveFolder', () => {
  it('旗なしでは revoke_shares を送らない', async () => {
    patch.mockResolvedValue(ok());
    expect(await moveFolder(target)).toEqual({ kind: 'moved', folder });
    expect(patch.mock.calls[0]?.[1].body).toEqual({ parent_id: 'p1' });
  });

  it('旗ありでは revoke_shares: true を送る', async () => {
    patch.mockResolvedValue(ok());
    await moveFolder(target, { revokeShares: true });
    expect(patch.mock.calls[0]?.[1].body).toEqual({ parent_id: 'p1', revoke_shares: true });
  });

  it('共有の 409 は needs-consent で返す', async () => {
    patch.mockResolvedValue(conflict());
    expect(await moveFolder(target)).toEqual({ kind: 'needs-consent', shares });
  });

  it('共有の本文が無い 409（プロジェクトルートなど）は失敗として返す', async () => {
    patch.mockResolvedValue(conflict({ message: 'conflict' }));
    expect(await moveFolder(target)).toEqual({ kind: 'failed', status: 409 });
  });

  it('403 や通信の失敗は失敗として返す', async () => {
    patch.mockResolvedValueOnce({ error: { message: 'forbidden' }, response: { status: 403 } });
    expect(await moveFolder(target)).toEqual({ kind: 'failed', status: 403 });
    patch.mockRejectedValueOnce(new TypeError('Failed to fetch'));
    expect(await moveFolder(target)).toEqual({ kind: 'failed', status: undefined });
  });
});

describe('moveFolderWithConsent', () => {
  it('共有が無ければ尋ねずに 1 回で移る', async () => {
    patch.mockResolvedValue(ok());
    const ask = vi.fn();
    expect(await moveFolderWithConsent(target, ask)).toEqual({ kind: 'moved', folder });
    expect(ask).not.toHaveBeenCalled();
    expect(patch).toHaveBeenCalledTimes(1);
  });

  it('同意されたら旗を付けて撃ち直す', async () => {
    patch.mockResolvedValueOnce(conflict()).mockResolvedValueOnce(ok());
    const ask = vi.fn().mockResolvedValue(true);
    expect(await moveFolderWithConsent(target, ask)).toEqual({ kind: 'moved', folder });
    expect(ask).toHaveBeenCalledWith(shares);
    expect(patch).toHaveBeenCalledTimes(2);
    expect(patch.mock.calls[0]?.[1].body).toEqual({ parent_id: 'p1' });
    expect(patch.mock.calls[1]?.[1].body).toEqual({ parent_id: 'p1', revoke_shares: true });
  });

  it('取り消されたら撃ち直さず、何もしない', async () => {
    patch.mockResolvedValueOnce(conflict());
    const ask = vi.fn().mockResolvedValue(false);
    expect(await moveFolderWithConsent(target, ask)).toEqual({ kind: 'cancelled' });
    expect(patch).toHaveBeenCalledTimes(1);
  });

  it('撃ち直しが断られたら失敗を返す', async () => {
    patch
      .mockResolvedValueOnce(conflict())
      .mockResolvedValueOnce({ error: { message: 'forbidden' }, response: { status: 403 } });
    expect(await moveFolderWithConsent(target, async () => true)).toEqual({
      kind: 'failed',
      status: 403,
    });
  });
});
