import type { components } from '@/generated/api';
import { reviewDetailHref, reviewListHref } from '@/lib/review-url-state';
import { taskDetailHref } from '@/lib/task-display';

type NotificationItem = components['schemas']['NotificationItem'];

// payload の欄を読む。古い行は欄が欠けることがあるので、型どおりとみなさない。
// 文字列・数値でない値は「無い」と扱い、表示を落とさない
function field(value: unknown): string | null {
  if (typeof value === 'string') return value;
  if (typeof value === 'number' && Number.isFinite(value)) return String(value);
  return null;
}

function positiveInt(value: unknown): number | null {
  const raw = field(value);
  if (raw === null || !/^\d+$/.test(raw)) return null;
  const n = Number(raw);
  return n > 0 ? n : null;
}

const actor = (value: unknown) => field(value) || 'だれか';

/** 通知の内容を 1 文で返す。文言はメール（`notification_email.rs` の `subject_and_line`）に合わせる */
export function notificationText(item: NotificationItem): string {
  switch (item.notification_type) {
    case 'assigned':
      return `${actor(item.payload?.assigned_by)} があなたを担当に追加しました`;
    case 'mentioned':
      return `${actor(item.payload?.author)} が${item.payload?.source === 'task_description' ? '説明文' : 'コメント'}であなたにメンションしました`;
    case 'comment_added':
      return `${actor(item.payload?.author)} がコメントしました`;
    case 'status_changed':
      return `${actor(item.payload?.changed_by)} がステータスを ${field(item.payload?.from) ?? ''} から ${field(item.payload?.to) ?? ''} へ変更しました`;
    case 'deadline_soon': {
      const kind = item.payload?.kind;
      const label = kind === 'soft' ? '仮締め' : kind === 'hard' ? 'Deadline' : '期限';
      const deadline = new Date(field(item.payload?.deadline) ?? '');
      const at = Number.isNaN(deadline.getTime()) ? '' : `（${deadline.toLocaleString('ja-JP')}）`;
      return `${label}が近づいています${at}`;
    }
    case 'review_round_created':
      return `${actor(item.payload?.reviewer)} が PR #${field(item.payload?.pr_number) ?? ''} のレビュー R${field(item.payload?.round) ?? ''} を起票しました`;
    case 'review_finding_changed':
      return `${actor(item.payload?.actor)} が PR #${field(item.payload?.pr_number) ?? ''} の指摘「${field(item.payload?.title) ?? ''}」を ${field(item.payload?.from) ?? ''} から ${field(item.payload?.to) ?? ''} へ変更しました`;
    case 'pr_merged':
      return `${field(item.payload?.repo_owner) ?? ''}/${field(item.payload?.repo_name) ?? ''} の PR #${field(item.payload?.number) ?? ''}「${field(item.payload?.title) ?? ''}」がマージされました`;
    default:
      // スキーマに無い種別の行も保存されたまま返る
      return (item as { notification_type: string }).notification_type;
  }
}

/** 通知の遷移先。振り分けはメールのリンク（`notification_email.rs` の `link`）と同じ */
export function notificationHref(item: NotificationItem, tenantSlug: string | null): string | null {
  const project = item.project;
  if (!tenantSlug || !project) return null;
  let pr: number | null;
  let findingId: string | null = null;
  switch (item.notification_type) {
    case 'review_round_created':
      pr = positiveInt(item.payload?.pr_number);
      break;
    case 'review_finding_changed':
      pr = positiveInt(item.payload?.pr_number);
      findingId = field(item.payload?.finding_id);
      break;
    case 'pr_merged':
      if (item.task) return taskDetailHref(tenantSlug, project.key, item.task.seq_id);
      pr = positiveInt(item.payload?.number);
      break;
    default:
      return item.task ? taskDetailHref(tenantSlug, project.key, item.task.seq_id) : null;
  }
  if (pr === null) return reviewListHref(tenantSlug, project.key);
  const query = findingId ? `?finding=${encodeURIComponent(findingId)}` : '';
  return `${reviewDetailHref(tenantSlug, project.key, pr)}${query}`;
}

/** サイドバーに出す未読数。0 件は出さず、100 件以上は `99+` にまとめる */
export function unreadBadge(count: number): string | undefined {
  if (!(count > 0)) return undefined;
  return count >= 100 ? '99+' : String(count);
}
