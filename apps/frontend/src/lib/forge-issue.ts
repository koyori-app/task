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

/** もう一度反映するための案内。保存し直しても反映できる見込みが無ければ null */
export function pushFailureHint(status: number | null | undefined): string | null {
  switch (status) {
    case 422:
      return 'タスクを直して保存すると、もう一度反映します。';
    case 403:
      return '権限を直してからタスクの説明文を保存すると、もう一度反映します。';
    default:
      return null;
  }
}
