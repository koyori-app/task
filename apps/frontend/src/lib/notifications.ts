import type { components } from '@/generated/api';
import { reviewDetailHref, reviewListHref } from '@/lib/review-url-state';
import { taskDetailHref } from '@/lib/task-display';

type NotificationItem = components['schemas']['NotificationItem'];

// payload は API で型が無い。文字列・数値でない値は「無い」と扱い、表示を落とさない
function field(payload: unknown, key: string): string | null {
  if (typeof payload !== 'object' || payload === null) return null;
  const value = (payload as Record<string, unknown>)[key];
  if (typeof value === 'string') return value;
  if (typeof value === 'number' && Number.isFinite(value)) return String(value);
  return null;
}

function positiveInt(payload: unknown, key: string): number | null {
  const raw = field(payload, key);
  if (raw === null || !/^\d+$/.test(raw)) return null;
  const n = Number(raw);
  return n > 0 ? n : null;
}

const actor = (payload: unknown, key: string) => field(payload, key) || 'だれか';

/** 通知の内容を 1 文で返す。文言はメール（`notification_email.rs` の `subject_and_line`）に合わせる */
export function notificationText(item: NotificationItem): string {
  const p = item.payload;
  switch (item.notification_type) {
    case 'assigned':
      return `${actor(p, 'assigned_by')} があなたを担当に追加しました`;
    case 'mentioned':
      return `${actor(p, 'author')} が${field(p, 'source') === 'task_description' ? '説明文' : 'コメント'}であなたにメンションしました`;
    case 'comment_added':
      return `${actor(p, 'author')} がコメントしました`;
    case 'status_changed':
      return `${actor(p, 'changed_by')} がステータスを ${field(p, 'from') ?? ''} から ${field(p, 'to') ?? ''} へ変更しました`;
    case 'deadline_soon': {
      const kind = field(p, 'kind');
      const label = kind === 'soft' ? '仮締め' : kind === 'hard' ? 'Deadline' : '期限';
      const deadline = new Date(field(p, 'deadline') ?? '');
      const at = Number.isNaN(deadline.getTime()) ? '' : `（${deadline.toLocaleString('ja-JP')}）`;
      return `${label}が近づいています${at}`;
    }
    case 'review_round_created':
      return `${actor(p, 'reviewer')} が PR #${field(p, 'pr_number') ?? ''} のレビュー R${field(p, 'round') ?? ''} を起票しました`;
    case 'review_finding_changed':
      return `${actor(p, 'actor')} が PR #${field(p, 'pr_number') ?? ''} の指摘「${field(p, 'title') ?? ''}」を ${field(p, 'from') ?? ''} から ${field(p, 'to') ?? ''} へ変更しました`;
    case 'pr_merged':
      return `${field(p, 'repo_owner') ?? ''}/${field(p, 'repo_name') ?? ''} の PR #${field(p, 'number') ?? ''}「${field(p, 'title') ?? ''}」がマージされました`;
    default:
      return item.notification_type;
  }
}

/** 通知の遷移先。振り分けはメールのリンク（`notification_email.rs` の `link`）と同じ */
export function notificationHref(item: NotificationItem, tenantSlug: string | null): string | null {
  const project = item.project;
  if (!tenantSlug || !project) return null;
  const p = item.payload;
  const type = item.notification_type;
  const isReview = type === 'review_round_created' || type === 'review_finding_changed';
  if (isReview || (type === 'pr_merged' && !item.task)) {
    const pr = positiveInt(p, type === 'pr_merged' ? 'number' : 'pr_number');
    if (pr === null) return reviewListHref(tenantSlug, project.key);
    const findingId = type === 'review_finding_changed' ? field(p, 'finding_id') : null;
    const query = findingId ? `?finding=${encodeURIComponent(findingId)}` : '';
    return `${reviewDetailHref(tenantSlug, project.key, pr)}${query}`;
  }
  return item.task ? taskDetailHref(tenantSlug, project.key, item.task.seq_id) : null;
}

/** サイドバーに出す未読数。0 件は出さず、100 件以上は `99+` にまとめる */
export function unreadBadge(count: number): string | undefined {
  if (!(count > 0)) return undefined;
  return count >= 100 ? '99+' : String(count);
}
