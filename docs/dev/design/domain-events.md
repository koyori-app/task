---
title: ドメインイベント
description: タスクに起きた出来事を 1 つの型で表し、アクティビティと通知への振り分けを 1 箇所で行う仕組みと、トランザクションの内外の分け方
updated: 2026-12-17
sidebar:
  order: 11
---

## 概要

タスクを変更する側は、起きた出来事を `TaskEvent` の値にして `service::events::task::dispatch` に渡す。どの副作用を出すかは `dispatch` が決める。

以前は変更のたびに、アクティビティの記録と通知を呼び出し側が個別に呼んでいた。ステータス変更は 5 箇所にあり、通知を出す箇所と出さない箇所の違いが型に現れず、呼び忘れと区別できなかった。

`dispatch` は `TaskEvent` を `match` で振り分け、ワイルドカードの腕を持たない。出来事の種類を足すと、その副作用を決めるまでコンパイルできない。

## 置き場所

service クレートの `service::events` に置く。ハンドラー・ジョブ・service の 3 層から呼べて、job クレートへの依存を作らない。

出来事の型は、何に起きたかで分ける。

| 型 | 置き場所 | 対象 |
|---|---|---|
| `TaskEvent` | `events::task` | 1 つのタスクに起きた出来事。アクティビティを積める |
| `PullRequestEvent` | `events::pull_request` | PR に起きた出来事。レビューのラウンドと指摘、PR のマージの通知。アクティビティを持たない |

レビューと PR のマージの通知は、タスクに結ばれない宛先を含むので `TaskEvent` に入れない。マージの通知も同じ性質を持つので、型の名前は `ReviewEvent` ではなく `PullRequestEvent` にする。

## トランザクションの内外

`dispatch` は、変更を書いたのと同じトランザクションを呼び出し側から受け取り、その中で DB の行を書くだけにする。自分ではトランザクションを始めず、確定もしない。変更が巻き戻れば副作用も残らない。副作用の失敗は呼び出し側へ返し、変更ごと巻き戻す。

| 置き場所 | 副作用 |
|---|---|
| トランザクションの中 | アクティビティ（`task_activities`）、通知（`notifications`）、Webhook の配信行（`webhook_deliveries`）、GitHub への書き戻しの要求（`github_issue_links.pending_push`） |
| トランザクションの外 | ジョブを起こす合図、SSE の発行 |

外に置くものは `dispatch` に入れない。ジョブを起こす合図は確定後に呼び出し側が送り、送れなくても定期のスイープが拾う。SSE は[プロジェクトのイベント](/dev/design/project-events)のミドルウェアが発行する。

出来事を書きためる専用のテーブル（outbox）は作らない。中に置く副作用はどれも、変更と同じトランザクションで書く永続の行になっている。Webhook は配信ワーカーが、書き戻しはスイープが、その行を読んで外へ送る。出来事をもう 1 段テーブルに書くと、通知が非同期になるだけで得るものが無い。

## 通知を出さない文脈

一括更新のステータス変更は通知を出さない（[タスクの通知](/dev/features/tasks/notifications)）。この例外は `TaskEventContext` の `notify` を `false` にして渡す。出来事は同じ `StatusChanged` のままで、アクティビティは積む。

## 通知設定による絞り込み

`dispatch` は、その出来事を誰に知らせうるかだけを決める。受け取る人がアプリ内やメールの通知を切っているかは見ない。設定による絞り込みは、通知を作る関数（`notifications::notify_users_if_enabled`）の中で行う。

## Issue への書き戻し

今は、呼び出し側が `mark_pending_push` をトランザクションごとに 1 回呼んでいる。これを `TaskEvent::Updated` に置き換えて `dispatch` に入れる（未実装）。

`Updated` は、題・本文・完了のどれかを変えうる保存をしたことを表す。アクティビティも通知も持たず、副作用は書き戻しの要求（`pending_push`）だけにする。今 `mark_pending_push` を呼んでいる位置で 1 回ずつ渡す。

`StatusChanged` からは書き戻しを起こさない。起こすと、題や本文の変更と重なったときに要求が二重になり、レビュー待ちへの移動のように完了かどうかが変わらない変更でも、中身の無い書き戻しが走る。

`Updated` を足すときに、`dispatch` の戻り値を、確定後に書き戻しのジョブを登録してよいかを表す値に変える（未実装）。登録は確定の後に呼び出し側が行い、失敗しても警告だけにして定期のスイープに任せる。

## 1 回だけ記録する出来事

連携に由来する出来事は、同じ配信の再送やジョブの再試行で何度も届く。`dispatch` は、出来事の種類・連携元の ID（コミットか PR）・タスクの ID から `dedupe_key` を作り、`task_activities.dedupe_key` の UNIQUE で 1 回だけ記録する。呼び出し側は鍵を渡さない。鍵の綴りは既存の行と照合するので変えない。

| 出来事 | `dedupe_key` |
|---|---|
| `CommitLinked` | `forge_commit_linked:{commit_id}:{task_id}` |
| `PullRequestLinked` | `forge_pull_request_linked:{pull_request_id}:{task_id}` |
| `PullRequestMerged` | `forge_pull_request_merged:{pull_request_id}:{task_id}` |
| `MergeEffectsAcknowledged` | `forge_merge_effects_acknowledged:{pull_request_id}:{task_id}` |

PR のリンクの解除は手の操作なので、外すたびに 1 行記録する。Issue の取り込みと同期は、Issue ごとのロックと内容のハッシュで重複を防ぐので、鍵を持たない。

`TaskEventContext` の `project_id` には、連携を受けたプロジェクトではなく、タスクのプロジェクトを渡す。コミットや PR の参照はテナントの中で解決するので、2 つは違うことがある。

## 個別の呼び出しを塞ぐ

全部の領域を移した後、アクティビティの記録・通知の作成・配信行の登録・`pending_push` の更新を行う関数を `service::events` の子モジュールへ移し、`pub(super)` にする。`events` の外から直接呼ぶとコンパイルできなくなり、共通の関数を呼ぶ抜け道が無くなる。`task_activities` などの entity を直接 INSERT する書き方までは塞げないので、レビューで見る。

期限が近いタスクの通知は、変更ではなく時刻の経過で起きるので出来事にしない。専用の関数だけを公開する。

## 移した領域

| 領域 | 出来事 | 副作用 |
|---|---|---|
| ステータス変更（単体更新、一括更新、担当者の完了、PR のマージ、レビュー待ちへの移動） | `StatusChanged` | アクティビティ `status_changed`、ウォッチャーへの通知（一括更新を除く） |
| タスクの項目（完了ルール・優先度・種別・期限・開始予定・アーカイブ） | `CompletionRuleChanged`、`PriorityChanged`、`TaskTypeChanged`、`DeadlineChanged`、`PlannedStartChanged`、`Archived`、`Unarchived` | アクティビティだけ |
| ラベル（単体更新、一括更新） | `LabelAdded`、`LabelRemoved`（`dispatch_label_diff` が前後の差分から 1 ラベルずつ渡す） | アクティビティだけ |
| 担当者（単体更新、担当者の追加と削除、一括更新、自分の分の完了と取り消し） | `AssigneeAdded`、`AssigneeRemoved`、`AssigneeCompleted`、`AssigneeReopened` | アクティビティ。`AssigneeAdded` は、ロールがあり通知する文脈なら担当者をウォッチャーに登録し、本人でなければ `assigned` を通知する。一括更新はロールを持たず、通知もウォッチャーの登録もしない |
| タスクの作成（単体作成、一括作成） | `Created` | 担当者ごとにウォッチャーへ登録し、本人でなければ `assigned` を通知する。説明文で名指しされた人をウォッチャーに登録し `mentioned` を通知する。続けてアクティビティ `task_created` を記録し、`task.created` の Webhook を積む（記録が通知の後になるのはこの出来事だけ） |
| 説明文のメンション（単体更新） | `DescriptionMentioned` | 新しく名指しされた人をウォッチャーに登録し `mentioned` を通知する。アクティビティは無い |
| 関連（追加・解除） | `RelationAdded`、`RelationRemoved` | アクティビティだけ |
| 説明文の版の削除 | `DescriptionRevisionDeleted` | アクティビティだけ（監査ログは呼び出し側が書く） |
| 連携（コミットのリンク、PR のリンクと解除、マージによる完了、マージの効果の確認、Issue の取り込みと同期） | `CommitLinked`、`PullRequestLinked`、`PullRequestUnlinked`、`PullRequestMerged`、`MergeEffectsAcknowledged`、`IssueImported`、`IssueSynced` | アクティビティだけ。通知も Webhook も出さない |
| コメント（投稿・編集・削除） | `CommentAdded`、`CommentEdited`、`CommentDeleted` | アクティビティ `comment_added`・`comment_edited`・`comment_deleted`。投稿では、名指しされた人をウォッチャーに登録して `mentioned` を通知し、残りのウォッチャー（投稿者と `mentioned` を実際に受け取った人を除く）へ `comment_added` を通知し、`comment.created` の Webhook を積む。Webhook の本文はメンションの印を今の表示名に戻したもので、呼び出し側が作って渡す。編集では新しく名指しされた人だけに `mentioned` を通知し、`comment_added` は出さない。削除はアクティビティだけ |

`PullRequestEvent` は `service::events::pull_request::dispatch` に渡す。アクティビティは積まない。

| 領域 | 出来事 | 副作用 |
|---|---|---|
| レビューのラウンドの起票と引き継ぎ | `ReviewRoundCreated` | 関係者と `review_round_any` の購読者（操作者を除く）へ `review_round_created` を通知し、`review.round_created` の Webhook を積む。payload は 1 回だけ組み、通知と Webhook で共有する |
| レビュー指摘の状態の遷移 | `ReviewFindingChanged` | 関係者（操作者を除く）へ `review_finding_changed` を通知し、`review.finding_changed` の Webhook を積む。payload は通知と Webhook で共有する |
| 起票の後で PR の作者が分かった（要約のジョブ） | `ReviewAuthorResolved` | 作者 1 人へ `review_round_created` を通知する。同じラウンドを通知済みなら何もしない。Webhook は出さない |
| PR のマージ | `Merged` | `pr_merged` を 1 人 1 通で通知する。候補はリンク先の生存タスクの担当者とウォッチャーを先、レビュアーを後に並べ、可視性と通知設定を通った最初の候補のプロジェクトとタスクに結ぶ。落ちた候補は通知済みにしない |

残りの領域は、次の順に移す。

1. Issue への書き戻し。`Updated` を足し、個別の呼び出しを塞ぐ

移す前の副作用は、統合テスト `domain_event_effects_integration` が操作ごとに固定している。移すときは、このテストの期待値を変えずに通す。

`task_activities.event_type` は文字列の列のままにし、既存の行は書き換えない。書く側は `payload::task_activities::ActivityEvent` で種別と `payload` を組む。読む側は型へ読み直さず、保存された値をそのまま返す。
