const LABELS: Record<string, string> = {
  api: 'API',
  mcp: 'MCP',
  review: 'レビュー指摘の繰り延べ',
  issue_sync: 'issue の取り込み',
};

/**
 * タスクの作成の経路の表示名。画面で作った（`user`）タスクと記録の無いタスクは `null`（出さない）。
 * 知らない値（新しいサーバーが足した経路）は「自動」と出す。
 */
export function taskCreatedViaLabel(via: string | null | undefined): string | null {
  if (via == null || via === 'user') return null;
  return LABELS[via] ?? '自動';
}
