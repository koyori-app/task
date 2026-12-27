import type { components } from '@/generated/api';

/** 表示に使う欄だけ。`metadata` は API の型が unknown なので、読む前に形を確かめる */
type AuditLog = Pick<
  components['schemas']['TenantAuditLogResponse'],
  'action' | 'actor_id' | 'resource_type' | 'resource_id' | 'metadata' | 'resource_user'
>;

const ACTION_LABELS = new Map([
  ['tenant.update', 'テナントの設定を変更'],
  ['tenant.require_2fa.update', '2 段階認証の必須化を変更'],
  ['tenant.drive_quota.update', 'Drive の容量を変更'],
  ['tenant.public_projects.update', 'プロジェクトの公開の許可を変更'],
  ['tenant.project.public_access.update', 'プロジェクトの公開設定を変更'],
  ['tenant.pat.revoke_all', 'API トークンを一括失効'],
  ['tenant.member.add', 'メンバーを追加'],
  ['tenant.member.role.change', 'ロールを変更'],
  ['tenant.member.remove', 'メンバーを除外'],
  ['tenant.invitation.create', '招待を送信'],
  ['tenant.invitation.resend', '招待を再送'],
  ['tenant.invitation.revoke', '招待を取り消し'],
  ['bot.created', 'BOT を作成'],
  ['bot.suspended', 'BOT を停止'],
  ['bot.resumed', 'BOT を再開'],
  ['bot.token_issued', 'BOT のトークンを発行'],
  ['bot.token_revoked', 'BOT のトークンを取り消し'],
]);

const FIELD_LABELS = new Map([
  ['name', '名前'],
  ['description', '説明'],
  ['icon_url', 'アイコン'],
  ['icon_emoji', 'アイコン'],
]);

function metadataOf(log: AuditLog): Record<string, unknown> {
  const metadata: unknown = log.metadata;
  return typeof metadata === 'object' && metadata !== null ? { ...metadata } : {};
}

const text = (value: unknown) => (typeof value === 'string' && value ? value : null);

function quota(value: unknown): string | null {
  if (value === null) return '既定';
  if (value === 0) return '無制限';
  return typeof value === 'number' ? `${value.toLocaleString('ja-JP')} bytes` : null;
}

/** 操作の表示名。知らない `action` はそのまま出す */
export function auditActionLabel(log: AuditLog): string {
  // 操作者も対象も本人なので、ほかの人による追加・除外と分ける
  if (log.action === 'tenant.member.add' && metadataOf(log).invitation_id) {
    return '招待を承諾して参加';
  }
  if (log.action === 'tenant.member.remove' && log.actor_id === log.resource_id) {
    return 'テナントから離脱';
  }
  return ACTION_LABELS.get(log.action) ?? log.action;
}

/** 対象の表示名。名前を引けなければ ID を出す */
export function auditTargetLabel(log: AuditLog): string {
  const metadata = metadataOf(log);
  switch (log.resource_type) {
    case 'tenant':
      return 'テナント';
    case 'user':
      return text(metadata.username) ?? log.resource_user?.username ?? log.resource_id;
    case 'bot':
      return log.resource_user?.username ?? log.resource_id;
    case 'tenant_invitation':
      return text(metadata.email) ?? log.resource_id;
    default:
      return log.resource_id;
  }
}

/** 変化を 1 行で返す。無いか、読めなければ null */
export function auditDetail(log: AuditLog): string | null {
  const metadata = metadataOf(log);
  const { before, after } = metadata;
  switch (log.action) {
    case 'tenant.update': {
      if (!Array.isArray(metadata.changed_fields)) return null;
      const labels = metadata.changed_fields.flatMap((field) => FIELD_LABELS.get(field) ?? []);
      return [...new Set(labels)].join('・') || null;
    }
    case 'tenant.require_2fa.update':
      if (typeof after !== 'boolean') return null;
      return after ? '必須にした' : '必須をやめた';
    case 'tenant.drive_quota.update': {
      const [from, to] = [quota(before), quota(after)];
      return from && to ? `${from} → ${to}` : null;
    }
    case 'tenant.pat.revoke_all': {
      const { revoked_count: revoked, unbound_count: unbound } = metadata;
      if (typeof revoked !== 'number' || typeof unbound !== 'number') return null;
      return `失効 ${revoked} 件、このテナントでの利用を解除 ${unbound} 件`;
    }
    case 'tenant.member.add':
      return text(after);
    case 'tenant.member.role.change': {
      const [from, to] = [text(before), text(after)];
      return from && to ? `${from} → ${to}` : null;
    }
    case 'tenant.member.remove':
      return text(before);
    case 'tenant.invitation.create':
    case 'tenant.invitation.resend':
    case 'tenant.invitation.revoke':
      return text(metadata.role);
    default:
      return null;
  }
}
