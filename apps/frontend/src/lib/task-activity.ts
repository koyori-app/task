import type { components } from '@/generated/api';
import { PRIORITY_CONFIG, type ApiPriority } from '@/lib/task-display';

export type ActivityItem = components['schemas']['ActivityItem'];

/**
 * 履歴の優先度（backend の `priority_label`。`critical_fire` の形）の表示を引く。
 * `PRIORITY_CONFIG` のキーは `CriticalFire` の形なので揃えて引く。未知の値は null出す。
 */
export function priorityConfigOf(value: string) {
  const key = value.replace(/(?:^|_)([a-z])/g, (_, c: string) => c.toUpperCase());
  return PRIORITY_CONFIG[key as ApiPriority] ?? null;
}

function priorityLabel(value: string): string {
  return priorityConfigOf(value)?.label ?? value;
}

/** `payload` の文字列の欄を読む。古い行は欄が欠けることがあるので、型どおりとみなさない */
function str(value: unknown): string | null {
  return typeof value === 'string' ? value : null;
}

/** `payload` の番号の欄（Issue・PR）を読む。正の整数でなければ null */
function issueNumber(value: unknown): number | null {
  return typeof value === 'number' && Number.isInteger(value) && value > 0 ? value : null;
}

/**
 * 履歴 1 件の表示文言。
 *
 * `event_type` と `payload` は backend が積んだ生の値なので、画面に出す文へ変換する。
 * 未知の `event_type` は落とさず「操作しました」で出す（履歴が欠けるより、
 * 何か起きたことが分かる方がよい）。
 */
export function activityText(item: ActivityItem): string {
  switch (item.event_type) {
    case 'task_created':
      return 'タスクを作成しました';
    case 'github_issue_imported':
    case 'github_issue_synced': {
      const owner = str(item.payload?.repo_owner);
      const repo = str(item.payload?.repo_name);
      const number = issueNumber(item.payload?.issue_number);
      // `host` は Forgejo と GitLab の取り込み・同期が積む。無い履歴は GitHub。
      // `lib/forge-host.ts` はこのファイルの `httpUrl` を読むので、循環を避けてここで分ける
      const host =
        item.payload?.host === 'forgejo'
          ? 'Forgejo'
          : item.payload?.host === 'gitlab'
            ? 'GitLab'
            : 'GitHub';
      const source =
        owner && repo && number ? `${host} Issue（${owner}/${repo}#${number}）` : `${host} Issue`;
      return item.event_type === 'github_issue_imported'
        ? `${source}からタスクを作成しました`
        : `${source}からタスクを同期しました`;
    }
    case 'status_changed': {
      const to = str(item.payload?.to);
      return to ? `ステータスを ${to} に変更しました` : 'ステータスを変更しました';
    }
    case 'priority_changed': {
      const to = str(item.payload?.to);
      return to ? `優先度を ${priorityLabel(to)} に変更しました` : '優先度を変更しました';
    }
    case 'task_type_changed': {
      const to = str(item.payload?.to);
      return to ? `種別を ${to} に変更しました` : '種別を外しました';
    }
    case 'label_added':
    case 'label_removed': {
      const name = str(item.payload?.name);
      const target = name ? `ラベル「${name}」` : 'ラベル';
      return item.event_type === 'label_added'
        ? `${target}を追加しました`
        : `${target}を外しました`;
    }
    case 'deadline_changed': {
      const field = item.payload?.field === 'hard_deadline' ? 'ハード期限' : '期限';
      const to = str(item.payload?.to);
      return to ? `${field}を ${to.slice(0, 10)} に変更しました` : `${field}を外しました`;
    }
    case 'planned_start_changed': {
      // 日付だけの値（YYYY-MM-DD）。Date を通すとタイムゾーンで日がずれるので文字列のまま整形する
      const to = str(item.payload?.to);
      return to
        ? `開始予定日を ${to.replaceAll('-', '/')} に変更しました`
        : '開始予定日を解除しました';
    }
    case 'assignee_added':
      return '担当者を追加しました';
    case 'assignee_removed':
      return '担当者を外しました';
    case 'assignee_completed':
      return '自分の担当分を完了にしました';
    case 'assignee_reopened':
      return '自分の担当分の完了を取り消しました';
    case 'completion_rule_changed':
      return item.payload?.require_all_assignees_done === true
        ? '担当者全員の完了を必須にしました'
        : '担当者全員の完了の必須を解除しました';
    case 'relation_added':
      // backend は blocked_by で追加しても type を "blocks" に正規化して記録する。
      // type から向きは分からないので、相手だけを示す
      return typeof item.payload?.target_seq_id === 'number'
        ? `タスク #${item.payload.target_seq_id} との依存関係を追加しました`
        : '関連タスクを追加しました';
    case 'relation_removed': {
      // 解除は実際の向きを記録する
      const type = item.payload?.type;
      const target =
        typeof item.payload?.target_seq_id === 'number'
          ? `タスク #${item.payload.target_seq_id} `
          : '';
      if (type === 'blocks') return `${target}をブロックする関係を解除しました`;
      if (type === 'blocked_by') return `${target}にブロックされる関係を解除しました`;
      return '関連タスクを外しました';
    }
    case 'comment_added':
      return 'コメントしました';
    case 'comment_edited':
      return 'コメントを編集しました';
    case 'comment_deleted':
      return 'コメントを削除しました';
    case 'description_revision_deleted':
      return '説明の変更履歴から版を削除しました';
    case 'archived':
      return 'タスクをアーカイブしました';
    case 'unarchived':
      return 'タスクのアーカイブを解除しました';
    case 'visibility_changed': {
      const target = typeof item.payload?.comment_id === 'string' ? 'コメント' : 'タスク';
      return item.payload?.members_only === true
        ? `${target}をメンバーのみにしました`
        : `${target}のメンバーのみを解除しました`;
    }
    case 'forge_merge_effects_acknowledged': {
      const number = issueNumber(item.payload?.number);
      const pr = number ? `PR #${number}` : 'PR';
      return `${pr} の自動完了を未適用のまま確認済みにしました`;
    }
    default:
      return '操作しました';
  }
}

/** http(s) の URL だけを返す（`javascript:` 等をリンクにしない）。 */
export function httpUrl(url: string): string | null {
  return /^https?:\/\//i.test(url) ? url : null;
}

export type CommitActivity = {
  /** ホスト上のアカウント名。無ければ git の author 名 */
  author: string;
  shortSha: string;
  /** メッセージの先頭行 */
  message: string;
  /** http(s) 以外は null（`javascript:` 等をリンクにしない） */
  url: string | null;
};

/** `forge_commit_linked` の表示要素。それ以外の履歴は null。 */
export function commitActivity(item: ActivityItem): CommitActivity | null {
  if (item.event_type !== 'forge_commit_linked') return null;
  return {
    author: str(item.payload?.author_handle) || str(item.payload?.author_name) || '',
    shortSha: (str(item.payload?.sha) ?? '').slice(0, 7),
    message: str(item.payload?.message) ?? '',
    url: httpUrl(str(item.payload?.html_url) ?? ''),
  };
}

export type PullRequestActivity = {
  /** ホスト上の PR 作成者 */
  author: string;
  /** 番号が読めなければ null */
  number: number | null;
  title: string;
  /** http(s) 以外は null */
  url: string | null;
  /** リンクを外した履歴（`forge_pull_request_unlinked`）。主語は外した人 */
  unlinked: boolean;
  /** 手でリンクした履歴（`source = manual`）。主語はリンクした人。`source` の無い旧い行は false */
  manual: boolean;
  /** マージでタスクを完了した履歴（`forge_pull_request_merged`）。操作者はいない */
  merged: boolean;
};

/**
 * `forge_pull_request_linked` / `forge_pull_request_unlinked` / `forge_pull_request_merged` の
 * 表示要素。それ以外の履歴は null。
 */
export function pullRequestActivity(item: ActivityItem): PullRequestActivity | null {
  const unlinked = item.event_type === 'forge_pull_request_unlinked';
  const merged = item.event_type === 'forge_pull_request_merged';
  if (!unlinked && !merged && item.event_type !== 'forge_pull_request_linked') return null;
  // 外した履歴の型には題と作者が無いが、載っていれば出す
  const payload: Partial<components['schemas']['PullRequestActivity']> | undefined = item.payload;
  return {
    author: str(payload?.author_handle) ?? '',
    number: issueNumber(payload?.number),
    title: str(payload?.title) ?? '',
    url: httpUrl(str(payload?.html_url) ?? ''),
    unlinked,
    manual: item.event_type === 'forge_pull_request_linked' && payload?.source === 'manual',
    merged,
  };
}

/**
 * 履歴の主語。コミット・PR のリンクはシステムが積み、連携済みユーザーに結べないことが多いので、
 * ホスト上の作者名で補う。
 */
export function activityActor(item: ActivityItem): string {
  if (item.user) return item.user.name;
  return commitActivity(item)?.author || pullRequestActivity(item)?.author || 'システム';
}

/** 「1分前」形式。1 日以上は日付にする（履歴は古いものほど絶対時刻の方が読みやすい）。 */
export function relativeTime(iso: string, now: Date = new Date()): string {
  const then = new Date(iso);
  if (Number.isNaN(then.getTime())) return '';
  const diffMs = now.getTime() - then.getTime();
  if (diffMs < 60_000) return 'たった今';
  const minutes = Math.floor(diffMs / 60_000);
  if (minutes < 60) return `${minutes}分前`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}時間前`;
  return then.toLocaleDateString('ja-JP', { year: 'numeric', month: 'numeric', day: 'numeric' });
}
