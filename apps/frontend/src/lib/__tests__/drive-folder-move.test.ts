import { beforeEach, describe, expect, it, vi } from 'vitest';

const patch = vi.hoisted(() => vi.fn());
vi.mock('@/lib/api-vue-query', () => ({ fetchClient: { PATCH: patch } }));

import { moveFolder, moveFolderWithConsent } from '../drive-folder-move';

const target = { tenantId: 't1', folderId: 'f1', parentId: 'p1' };
const sourceShares = {
  user_count: 2,
  public_link_count: 1,
  folders: [{ id: 'f1', name: 'shared', user_count: 2, public_link_count: 1 }],
};
const destinationShares = {
  user_count: 1,
  public_link_count: 0,
  folders: [{ id: 'g1', name: 'dest', user_count: 1, public_link_count: 0 }],
};
const folder = { id: 'f1', name: 'shared', project_id: 'proj' };

const ok = () => ({ data: folder, response: { status: 200 } });
const conflict = (error: unknown) => ({ error, response: { status: 409 } });
const sourceConflict = () =>
  conflict({ message: 'folder-has-shares', kind: 'source_shares', source_shares: sourceShares });
const destinationConflict = () =>
  conflict({
    message: 'folder-has-shares',
    kind: 'destination_shares',
    destination_shares: destinationShares,
  });
const bothConflict = () =>
  conflict({
    message: 'folder-has-shares',
    kind: 'both',
    source_shares: sourceShares,
    destination_shares: destinationShares,
  });

beforeEach(() => patch.mockReset());

describe('moveFolder', () => {
  it('旗なしでは旗を送らない', async () => {
    patch.mockResolvedValue(ok());
    expect(await moveFolder(target)).toEqual({ kind: 'moved', folder });
    expect(patch.mock.calls[0]?.[1].body).toEqual({ parent_id: 'p1' });
  });

  it('二つの旗は別々に送る', async () => {
    patch.mockResolvedValue(ok());
    await moveFolder(target, { revokeShares: true });
    await moveFolder(target, { acceptDestinationShares: true });
    expect(patch.mock.calls[0]?.[1].body).toEqual({ parent_id: 'p1', revoke_shares: true });
    expect(patch.mock.calls[1]?.[1].body).toEqual({
      parent_id: 'p1',
      accept_destination_shares: true,
    });
  });

  it('動かす側・移し先・両方の 409 を needs-consent で返す', async () => {
    patch.mockResolvedValueOnce(sourceConflict());
    expect(await moveFolder(target)).toEqual({
      kind: 'needs-consent',
      consent: { sourceShares, destinationShares: undefined },
    });
    patch.mockResolvedValueOnce(destinationConflict());
    expect(await moveFolder(target)).toEqual({
      kind: 'needs-consent',
      consent: { sourceShares: undefined, destinationShares },
    });
    patch.mockResolvedValueOnce(bothConflict());
    expect(await moveFolder(target)).toEqual({
      kind: 'needs-consent',
      consent: { sourceShares, destinationShares },
    });
  });

  it('知らない kind の値でも、共有の本文があれば needs-consent で返す', async () => {
    patch.mockResolvedValue(
      conflict({ message: 'folder-has-shares', kind: 'future_kind', source_shares: sourceShares }),
    );
    expect(await moveFolder(target)).toEqual({
      kind: 'needs-consent',
      consent: { sourceShares, destinationShares: undefined },
    });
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

  it('動かす側の同意は revoke_shares だけを付けて撃ち直す', async () => {
    patch.mockResolvedValueOnce(sourceConflict()).mockResolvedValueOnce(ok());
    const ask = vi.fn().mockResolvedValue(true);
    expect(await moveFolderWithConsent(target, ask)).toEqual({ kind: 'moved', folder });
    expect(patch.mock.calls[1]?.[1].body).toEqual({ parent_id: 'p1', revoke_shares: true });
  });

  it('移し先の同意は accept_destination_shares だけを付けて撃ち直す', async () => {
    patch.mockResolvedValueOnce(destinationConflict()).mockResolvedValueOnce(ok());
    const ask = vi.fn().mockResolvedValue(true);
    expect(await moveFolderWithConsent(target, ask)).toEqual({ kind: 'moved', folder });
    expect(ask).toHaveBeenCalledWith({ sourceShares: undefined, destinationShares });
    expect(patch.mock.calls[1]?.[1].body).toEqual({
      parent_id: 'p1',
      accept_destination_shares: true,
    });
  });

  it('両方の 409 は一度の同意で、両方の旗を付けて撃ち直す', async () => {
    patch.mockResolvedValueOnce(bothConflict()).mockResolvedValueOnce(ok());
    const ask = vi.fn().mockResolvedValue(true);
    expect(await moveFolderWithConsent(target, ask)).toEqual({ kind: 'moved', folder });
    expect(patch.mock.calls[1]?.[1].body).toEqual({
      parent_id: 'p1',
      revoke_shares: true,
      accept_destination_shares: true,
    });
  });

  it('取り消されたら撃ち直さず、何もしない', async () => {
    patch.mockResolvedValueOnce(bothConflict());
    const ask = vi.fn().mockResolvedValue(false);
    expect(await moveFolderWithConsent(target, ask)).toEqual({ kind: 'cancelled' });
    expect(patch).toHaveBeenCalledTimes(1);
  });

  it('撃ち直しが断られたら失敗を返す', async () => {
    patch
      .mockResolvedValueOnce(sourceConflict())
      .mockResolvedValueOnce({ error: { message: 'forbidden' }, response: { status: 403 } });
    expect(await moveFolderWithConsent(target, async () => true)).toEqual({
      kind: 'failed',
      status: 403,
    });
  });
});
