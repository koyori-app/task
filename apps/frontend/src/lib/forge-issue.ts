/** 書き戻しをやめた理由。状態コードに当てはまらなければ null */
export function pushFailureReason(status: number | null | undefined): string | null {
  switch (status) {
    case 422:
      return '内容が受け付けられませんでした（本文が長すぎるなど）';
    case 403:
      return '書き込む権限がありません（権限の変更、リポジトリのアーカイブなど）';
    case 404:
    case 410:
      return 'Issue が見つかりません';
    case null:
    case undefined:
      return 'この Issue は同期の対象でなくなりました';
    default:
      return null;
  }
}

/** もう一度反映するための案内。先に直せるものが無ければ null */
export function pushFailureHint(status: number | null | undefined): string | null {
  switch (status) {
    case 422:
      return 'タスクを直して保存すると、もう一度反映します。';
    case 403:
      return '権限を直してから「もう一度反映」を押してください。';
    case null:
    case undefined:
      return 'Issue を同期の対象に戻してから「もう一度反映」を押してください。';
    default:
      return null;
  }
}
