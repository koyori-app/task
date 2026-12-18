import { describe, expect, it } from 'vitest';
import { auditActionLabel, auditDetail, auditTargetLabel } from '../tenant-audit-log';

type Log = Parameters<typeof auditActionLabel>[0];

const log = (action: string, metadata: unknown = null, overrides: Partial<Log> = {}) =>
  ({
    action,
    resource_type: 'tenant',
    resource_id: 'target-id',
    resource_user: null,
    ...overrides,
    metadata,
  }) as Log;

const user = { id: 'u-1', username: '今の名前', avatar_url: null };

describe('監査ログの表示', () => {
  it.each([
    [
      'tenant.update',
      { changed_fields: ['name', 'description', 'icon_emoji', 'icon_url'], before: {}, after: {} },
      'テナントの設定を変更',
      '名前・説明・アイコン',
    ],
    [
      'tenant.require_2fa.update',
      { before: false, after: true },
      '2 段階認証の必須化を変更',
      '必須にした',
    ],
    [
      'tenant.require_2fa.update',
      { before: true, after: false },
      '2 段階認証の必須化を変更',
      '必須をやめた',
    ],
    [
      'tenant.drive_quota.update',
      { before: null, after: 1048576 },
      'Drive の容量を変更',
      '既定 → 1,048,576 bytes',
    ],
    [
      'tenant.drive_quota.update',
      { before: 1048576, after: 0 },
      'Drive の容量を変更',
      '1,048,576 bytes → 無制限',
    ],
    [
      'tenant.pat.revoke_all',
      { revoked_count: 3, unbound_count: 1 },
      'API トークンを一括失効',
      '失効 3 件、このテナントでの利用を解除 1 件',
    ],
    ['tenant.member.add', { before: null, after: 'Member' }, 'メンバーを追加', 'Member'],
    [
      'tenant.member.add',
      { before: null, after: 'Admin', invitation_id: 'i', invited_by: 'u-9' },
      '招待を承諾して参加',
      'Admin',
    ],
    [
      'tenant.member.role.change',
      { before: 'Member', after: 'Admin' },
      'ロールを変更',
      'Member → Admin',
    ],
    ['tenant.member.remove', { before: 'Viewer', after: null }, 'メンバーを除外', 'Viewer'],
    ['tenant.invitation.create', { email: 'a@example.com', role: 'Admin' }, '招待を送信', 'Admin'],
    ['tenant.invitation.resend', { email: 'a@example.com', role: 'Admin' }, '招待を再送', 'Admin'],
    [
      'tenant.invitation.revoke',
      { email: 'a@example.com', role: 'Admin' },
      '招待を取り消し',
      'Admin',
    ],
    ['bot.created', null, 'BOT を作成', null],
    ['bot.suspended', null, 'BOT を停止', null],
    ['bot.resumed', null, 'BOT を再開', null],
    ['bot.token_issued', { token_id: 't' }, 'BOT のトークンを発行', null],
    ['bot.token_revoked', { token_id: 't' }, 'BOT のトークンを取り消し', null],
    ['tenant.unknown', { after: 'x' }, 'tenant.unknown', null],
  ])('%s %j', (action, metadata, label, detail) => {
    expect(auditActionLabel(log(action, metadata))).toBe(label);
    expect(auditDetail(log(action, metadata))).toBe(detail);
  });

  it('自分で抜けた行は、除外と分けて出す', () => {
    const metadata = { before: 'Member', after: null };
    const own = { actor_id: 'target-id' };
    expect(auditActionLabel(log('tenant.member.remove', metadata, own))).toBe('テナントから離脱');
  });

  it.each([
    'tenant.update',
    'tenant.require_2fa.update',
    'tenant.drive_quota.update',
    'tenant.pat.revoke_all',
    'tenant.member.add',
    'tenant.member.role.change',
    'tenant.member.remove',
    'tenant.invitation.create',
  ])('%s は metadata が想定と違っても例外にしない', (action) => {
    for (const metadata of [
      null,
      undefined,
      [],
      'text',
      {},
      { changed_fields: 1, before: [], after: {}, role: 2 },
      { changed_fields: ['unknown', null] },
    ]) {
      expect(auditDetail(log(action, metadata))).toBeNull();
    }
  });

  it.each([
    ['tenant', {}, null, 'テナント'],
    ['user', { username: '当時の名前' }, user, '当時の名前'],
    ['user', {}, user, '今の名前'],
    ['user', null, null, 'target-id'],
    ['bot', { token_id: 't' }, user, '今の名前'],
    ['bot', null, null, 'target-id'],
    ['tenant_invitation', { email: 'a@example.com' }, null, 'a@example.com'],
    ['tenant_invitation', [], null, 'target-id'],
    ['other', {}, null, 'target-id'],
  ])('対象 %s %j', (resource_type, metadata, resource_user, expected) => {
    expect(auditTargetLabel(log('x', metadata, { resource_type, resource_user }))).toBe(expected);
  });
});
