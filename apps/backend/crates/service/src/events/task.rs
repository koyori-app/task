//! タスクの出来事と、その副作用の振り分け（docs/dev/design/domain-events.md）。

use chrono::{DateTime, FixedOffset, NaiveDate, Utc};
use entity::{github_issue_links, task_comments, tasks, users};
use payload::task_activities::{
    ActivityEvent, CommitActivity, IssueActivity, PullRequestActivity, PullRequestRefActivity,
};
use payload::tasks::AssigneeInput;
use sea_orm::sea_query::Expr;
use sea_orm::{ActiveEnum, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, prelude::Uuid};

use super::activity::{record_activity, record_activity_once};
use super::notify::{
    notify_assigned, notify_comment_added, notify_description_mentioned, notify_mentioned,
    notify_status_changed,
};
use super::webhook::emit;
use crate::error::AppError;
use crate::forge::commits::COMMIT_LINKED_EVENT;
use crate::forge::merge_effects::{MERGE_EFFECTS_ACKNOWLEDGED_EVENT, PULL_REQUEST_MERGED_EVENT};
use crate::forge::pull_requests::PULL_REQUEST_LINKED_EVENT;
use crate::webhooks;

/// タスクに起きた出来事。変更した側はこれを作って `dispatch` に渡すだけで、
/// どの副作用を出すかは `dispatch` が決める。
// `AssigneeInput` が Debug を持たないので Clone だけ
#[derive(Clone)]
pub enum TaskEvent<'a> {
    /// 作成。担当者の通知 → 説明文のメンション → 記録 → Webhook の順に出す
    Created {
        task: &'a tasks::Model,
        status_name: &'a str,
        /// 入力の順（Webhook の `assignees` もこの順）
        assignees: &'a [AssigneeInput],
        /// 説明文で名指しされた人（`extract_mentions` の結果）
        mentioned: &'a [Uuid],
    },
    /// 説明文の編集で新しく名指しされた人。記録は無い
    DescriptionMentioned {
        mentioned: &'a [Uuid],
    },
    /// `relation_type` は追加では常に `blocks`
    RelationAdded {
        relation_type: &'a str,
        target_seq_id: i32,
    },
    /// `relation_type` は解除した向きの `blocks` か `blocked_by`
    RelationRemoved {
        relation_type: &'a str,
        target_seq_id: i32,
    },
    DescriptionRevisionDeleted {
        revision_id: Uuid,
        revision_created_at: DateTime<FixedOffset>,
        revision_editor_id: Option<Uuid>,
    },
    StatusChanged {
        from: String,
        to: String,
    },
    CompletionRuleChanged {
        require_all_assignees_done: bool,
    },
    /// `from` / `to` は `task_activities::priority_label` の綴り
    PriorityChanged {
        from: String,
        to: String,
    },
    /// 種別の名前。種別なしは None
    TaskTypeChanged {
        from: Option<String>,
        to: Option<String>,
    },
    /// `field` は `soft_deadline` か `hard_deadline`
    DeadlineChanged {
        field: &'static str,
        from: Option<DateTime<Utc>>,
        to: Option<DateTime<Utc>>,
    },
    PlannedStartChanged {
        from: Option<NaiveDate>,
        to: Option<NaiveDate>,
    },
    Archived,
    Unarchived,
    LabelAdded {
        label_id: Uuid,
        name: String,
    },
    LabelRemoved {
        label_id: Uuid,
        name: String,
    },
    /// `role` が None なのは一括更新（payload に `role` を書かず、通知もウォッチャーの登録もしない）
    AssigneeAdded {
        user_id: Uuid,
        role: Option<String>,
    },
    AssigneeRemoved {
        user_id: Uuid,
    },
    /// タスク（`comment_id` が None）かコメントの「メンバーのみ」の切り替え。
    /// 記録だけ。通知も Webhook も出さない
    VisibilityChanged {
        members_only: bool,
        comment_id: Option<Uuid>,
    },
    AssigneeCompleted {
        user_id: Uuid,
    },
    AssigneeReopened {
        user_id: Uuid,
    },
    /// コメントの投稿。投稿者は操作者
    CommentAdded {
        task: &'a tasks::Model,
        comment: &'a task_comments::Model,
        /// 本文で名指しされた人（`extract_mentions` の結果）
        mentioned: &'a [Uuid],
        /// メンションの印を今の表示名に戻した本文。Webhook に出す（印は ID を含むので生では出さない）
        plain_body: &'a str,
    },
    /// コメントの編集。通知は編集で新しく名指しされた人だけ
    CommentEdited {
        comment_id: Uuid,
        added_mentions: &'a [Uuid],
    },
    CommentDeleted {
        comment_id: Uuid,
    },
    /// 連携先の Issue からのタスクの作成
    IssueImported(IssueActivity),
    /// 連携先の Issue の変更の反映
    IssueSynced(IssueActivity),
    CommitLinked {
        commit_id: Uuid,
        activity: CommitActivity,
    },
    PullRequestLinked {
        pull_request_id: Uuid,
        activity: PullRequestActivity,
    },
    PullRequestUnlinked(PullRequestRefActivity),
    /// PR のマージによる完了。ステータスの変更は `StatusChanged` で別に渡す
    PullRequestMerged {
        pull_request_id: Uuid,
        activity: PullRequestActivity,
    },
    /// マージ時の副作用を実行しないまま確認済みにした
    MergeEffectsAcknowledged(PullRequestRefActivity),
    /// 題・本文・完了のどれかを変えうる保存をした。記録も通知も無く、
    /// 連携先の Issue への書き戻しの要求だけを立てる
    Updated,
}

impl TaskEvent<'_> {
    /// `task_activities` に書く種別と payload。形は docs/dev/features/tasks/4.collaboration.md の表。
    /// 記録の無い出来事は None
    fn activity(&self) -> Option<ActivityEvent> {
        Some(match self.clone() {
            Self::Created { .. } => ActivityEvent::TaskCreated {},
            Self::DescriptionMentioned { .. } | Self::Updated => return None,
            Self::RelationAdded {
                relation_type,
                target_seq_id,
            } => ActivityEvent::RelationAdded {
                relation_type: relation_type.to_string(),
                target_seq_id,
            },
            Self::RelationRemoved {
                relation_type,
                target_seq_id,
            } => ActivityEvent::RelationRemoved {
                relation_type: relation_type.to_string(),
                target_seq_id,
            },
            Self::DescriptionRevisionDeleted {
                revision_id,
                revision_created_at,
                revision_editor_id,
            } => ActivityEvent::DescriptionRevisionDeleted {
                revision_id,
                revision_created_at,
                revision_editor_id,
            },
            Self::StatusChanged { from, to } => ActivityEvent::StatusChanged { from, to },
            Self::CompletionRuleChanged {
                require_all_assignees_done,
            } => ActivityEvent::CompletionRuleChanged {
                require_all_assignees_done,
            },
            Self::PriorityChanged { from, to } => ActivityEvent::PriorityChanged { from, to },
            Self::TaskTypeChanged { from, to } => ActivityEvent::TaskTypeChanged { from, to },
            Self::DeadlineChanged { field, from, to } => ActivityEvent::DeadlineChanged {
                field: field.to_string(),
                from,
                to,
            },
            Self::PlannedStartChanged { from, to } => {
                ActivityEvent::PlannedStartChanged { from, to }
            }
            Self::Archived => ActivityEvent::Archived {},
            Self::Unarchived => ActivityEvent::Unarchived {},
            Self::LabelAdded { label_id, name } => ActivityEvent::LabelAdded { label_id, name },
            Self::LabelRemoved { label_id, name } => ActivityEvent::LabelRemoved { label_id, name },
            Self::AssigneeAdded { user_id, role } => ActivityEvent::AssigneeAdded { user_id, role },
            Self::AssigneeRemoved { user_id } => ActivityEvent::AssigneeRemoved { user_id },
            Self::VisibilityChanged {
                members_only,
                comment_id,
            } => ActivityEvent::VisibilityChanged {
                members_only,
                comment_id,
            },
            Self::AssigneeCompleted { user_id } => ActivityEvent::AssigneeCompleted { user_id },
            Self::AssigneeReopened { user_id } => ActivityEvent::AssigneeReopened { user_id },
            Self::CommentAdded { comment, .. } => ActivityEvent::CommentAdded {
                comment_id: comment.id,
            },
            Self::CommentEdited { comment_id, .. } => ActivityEvent::CommentEdited { comment_id },
            Self::CommentDeleted { comment_id } => ActivityEvent::CommentDeleted { comment_id },
            Self::IssueImported(activity) => ActivityEvent::GithubIssueImported(activity),
            Self::IssueSynced(activity) => ActivityEvent::GithubIssueSynced(activity),
            Self::CommitLinked { activity, .. } => ActivityEvent::ForgeCommitLinked(activity),
            Self::PullRequestLinked { activity, .. } => {
                ActivityEvent::ForgePullRequestLinked(activity)
            }
            Self::PullRequestUnlinked(activity) => {
                ActivityEvent::ForgePullRequestUnlinked(activity)
            }
            Self::PullRequestMerged { activity, .. } => {
                ActivityEvent::ForgePullRequestMerged(activity)
            }
            Self::MergeEffectsAcknowledged(activity) => {
                ActivityEvent::ForgeMergeEffectsAcknowledged(activity)
            }
        })
    }

    /// 再送や再試行でも 1 回だけ記録する出来事の鍵。何度でも記録する出来事は None。
    /// 既存の行と照合するので、綴りを変えない
    fn dedupe_key(&self, task_id: Uuid) -> Option<String> {
        let (event_type, source_id) = match self {
            Self::CommitLinked { commit_id, .. } => (COMMIT_LINKED_EVENT, commit_id),
            Self::PullRequestLinked {
                pull_request_id, ..
            } => (PULL_REQUEST_LINKED_EVENT, pull_request_id),
            Self::PullRequestMerged {
                pull_request_id, ..
            } => (PULL_REQUEST_MERGED_EVENT, pull_request_id),
            Self::MergeEffectsAcknowledged(activity) => {
                (MERGE_EFFECTS_ACKNOWLEDGED_EVENT, &activity.pull_request_id)
            }
            Self::Created { .. }
            | Self::DescriptionMentioned { .. }
            | Self::RelationAdded { .. }
            | Self::RelationRemoved { .. }
            | Self::DescriptionRevisionDeleted { .. }
            | Self::StatusChanged { .. }
            | Self::CompletionRuleChanged { .. }
            | Self::PriorityChanged { .. }
            | Self::TaskTypeChanged { .. }
            | Self::DeadlineChanged { .. }
            | Self::PlannedStartChanged { .. }
            | Self::Archived
            | Self::Unarchived
            | Self::LabelAdded { .. }
            | Self::LabelRemoved { .. }
            | Self::AssigneeAdded { .. }
            | Self::AssigneeRemoved { .. }
            | Self::VisibilityChanged { .. }
            | Self::AssigneeCompleted { .. }
            | Self::AssigneeReopened { .. }
            | Self::CommentAdded { .. }
            | Self::CommentEdited { .. }
            | Self::CommentDeleted { .. }
            | Self::IssueImported(_)
            | Self::IssueSynced(_)
            | Self::PullRequestUnlinked(_)
            | Self::Updated => return None,
        };
        Some(format!("{event_type}:{source_id}:{task_id}"))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct TaskEventContext {
    pub project_id: Uuid,
    pub task_id: Uuid,
    /// 操作者。PR のマージなど操作者のいない変更は None。
    /// コミットと PR の自動のリンクでは、そのプロジェクトを見られる作者
    pub actor_id: Option<Uuid>,
    /// false なら通知を出さない（一括更新）
    pub notify: bool,
}

/// `dispatch` の結果。
#[derive(Debug, Clone, Copy)]
pub struct Dispatched {
    /// 書き戻しの要求を立てた。確定の後で書き戻しのジョブを登録してよい
    /// （`TaskEvent::Updated` を渡し、タスクに連携先の Issue があるときだけ true）
    pub pending_push: bool,
}

/// 呼び出し側のトランザクション内で呼ぶ。DB への書き込みだけを行う
/// （ジョブの登録や外部への通信は、コミット後に呼び出し側が行う）。
pub async fn dispatch<C: ConnectionTrait>(
    txn: &C,
    ctx: &TaskEventContext,
    event: TaskEvent<'_>,
) -> Result<Dispatched, AppError> {
    let mut dispatched = Dispatched {
        pending_push: false,
    };
    // 作成だけは記録が通知の後になるので、その腕の中で書く
    if !matches!(event, TaskEvent::Created { .. }) {
        record(txn, ctx, &event).await?;
    }
    // ワイルドカードの腕を書かない。variant を足したら副作用を全部決めないとコンパイルできない
    match event {
        TaskEvent::Created {
            task,
            status_name,
            assignees,
            mentioned,
        } => {
            let actor_id = required_actor(ctx, "task_created")?;
            if ctx.notify {
                for a in assignees {
                    notify_assigned(
                        txn,
                        ctx.project_id,
                        ctx.task_id,
                        a.user_id,
                        actor_id,
                        &a.role,
                    )
                    .await?;
                }
                // 説明文の無いタスクでは呼ばない（今までどおり）
                if task.description.is_some() {
                    notify_description_mentioned(
                        txn,
                        ctx.project_id,
                        ctx.task_id,
                        mentioned,
                        actor_id,
                    )
                    .await?;
                }
            }
            record(txn, ctx, &event).await?;
            emit(
                txn,
                ctx.project_id,
                actor_id,
                webhooks::EVENT_TASK_CREATED,
                serde_json::json!({
                    "task": {
                        "id": task.id,
                        "seq_id": task.seq_id,
                        "title": &task.title,
                        "priority": task.priority.to_value(),
                        "status": status_name,
                        "assignees": assignees
                            .iter()
                            .map(|a| serde_json::json!({ "user_id": a.user_id, "role": a.role }))
                            .collect::<Vec<_>>(),
                        "hard_deadline": task.hard_deadline,
                        "created_by": task.created_by,
                    },
                }),
            )
            .await?;
        }
        TaskEvent::DescriptionMentioned { mentioned } => {
            if ctx.notify {
                let actor_id = required_actor(ctx, "mentioned")?;
                notify_description_mentioned(txn, ctx.project_id, ctx.task_id, mentioned, actor_id)
                    .await?;
            }
        }
        TaskEvent::StatusChanged { from, to } => {
            if ctx.notify {
                notify_status_changed(txn, ctx.project_id, ctx.task_id, ctx.actor_id, &from, &to)
                    .await?;
            }
        }
        TaskEvent::AssigneeAdded { user_id, role } => {
            if ctx.notify
                && let Some(role) = &role
            {
                let assigned_by = required_actor(ctx, "assignee_added")?;
                notify_assigned(txn, ctx.project_id, ctx.task_id, user_id, assigned_by, role)
                    .await?;
            }
        }
        TaskEvent::CommentAdded {
            task,
            comment,
            mentioned,
            plain_body,
        } => {
            let author_id = required_actor(ctx, "comment_added")?;
            if ctx.notify {
                // メンションが届いた人には comment_added を重ねない
                let actually_mentioned = notify_mentioned(
                    txn,
                    ctx.project_id,
                    ctx.task_id,
                    mentioned,
                    comment.id,
                    author_id,
                )
                .await?;
                notify_comment_added(
                    txn,
                    ctx.project_id,
                    ctx.task_id,
                    comment.id,
                    author_id,
                    &actually_mentioned,
                )
                .await?;
            }
            let author = users::Entity::find_by_id(author_id)
                .one(txn)
                .await?
                .ok_or_else(|| anyhow::anyhow!("comment author {} has no user row", author_id))?;
            emit(
                txn,
                ctx.project_id,
                author_id,
                webhooks::EVENT_COMMENT_CREATED,
                serde_json::json!({
                    "task": { "id": task.id, "seq_id": task.seq_id, "title": &task.title },
                    "comment": {
                        "id": comment.id,
                        "author": author.username,
                        "body": plain_body,
                    },
                }),
            )
            .await?;
        }
        TaskEvent::CommentEdited {
            comment_id,
            added_mentions,
        } => {
            // ウォッチャー全員への再通知は過剰なので、comment_added は出さない
            if ctx.notify {
                let author_id = required_actor(ctx, "comment_edited")?;
                notify_mentioned(
                    txn,
                    ctx.project_id,
                    ctx.task_id,
                    added_mentions,
                    comment_id,
                    author_id,
                )
                .await?;
            }
        }
        TaskEvent::CompletionRuleChanged { .. }
        | TaskEvent::PriorityChanged { .. }
        | TaskEvent::TaskTypeChanged { .. }
        | TaskEvent::DeadlineChanged { .. }
        | TaskEvent::PlannedStartChanged { .. }
        | TaskEvent::Archived
        | TaskEvent::Unarchived
        | TaskEvent::LabelAdded { .. }
        | TaskEvent::LabelRemoved { .. }
        | TaskEvent::AssigneeRemoved { .. }
        | TaskEvent::VisibilityChanged { .. }
        | TaskEvent::AssigneeCompleted { .. }
        | TaskEvent::AssigneeReopened { .. }
        | TaskEvent::RelationAdded { .. }
        | TaskEvent::RelationRemoved { .. }
        | TaskEvent::DescriptionRevisionDeleted { .. }
        | TaskEvent::CommentDeleted { .. }
        | TaskEvent::IssueImported(_)
        | TaskEvent::IssueSynced(_)
        | TaskEvent::CommitLinked { .. }
        | TaskEvent::PullRequestLinked { .. }
        | TaskEvent::PullRequestUnlinked(_)
        | TaskEvent::PullRequestMerged { .. }
        | TaskEvent::MergeEffectsAcknowledged(_) => {}
        TaskEvent::Updated => {
            dispatched.pending_push = mark_pending_push(txn, ctx.task_id).await?;
        }
    }
    Ok(dispatched)
}

/// 書き戻しの要求を、変更と同じトランザクションで立てる（リンクがあれば `true`）。
///
/// 確定後のジョブの登録に失敗しても要求は失われない
/// （`github::sync::find_pending_push_tasks` のスイープが拾う）。
async fn mark_pending_push<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
) -> Result<bool, sea_orm::DbErr> {
    let result = github_issue_links::Entity::update_many()
        .col_expr(github_issue_links::Column::PendingPush, Expr::value(true))
        // push_task の条件付き更新が「読み取った後に立った要求」を見分けられるよう版として進める。
        .col_expr(
            github_issue_links::Column::UpdatedAt,
            Expr::value(chrono::Utc::now()),
        )
        .filter(github_issue_links::Column::TaskId.eq(task_id))
        .exec(db)
        .await?;
    Ok(result.rows_affected > 0)
}

/// ステータスに居る生存タスクの書き戻しの要求を一括で立て、リンクのあったタスクの ID を返す。
///
/// ステータスの分類の変更・削除で完了が変わるときに使う。タスク行をロックした後、
/// `status_id` を書き換える前に呼ぶ（移した後に引くと、前から居たタスクまで混ざる）。
/// ID を引数に並べると Postgres の上限（65,535 個）を超えうるので副問い合わせにする。
pub(crate) async fn request_push_in_status<C: ConnectionTrait>(
    txn: &C,
    status_id: Uuid,
) -> Result<Vec<Uuid>, AppError> {
    // UPDATE は走査の順で行を取るので、先に ID 順で取る（連携の解除・付け替えでリンク行を
    // 消す経路も ID 順に取る。順が食い違うとデッドロックする）
    common::db::execute_bound(
        txn,
        "SELECT id FROM github_issue_links \
         WHERE task_id IN (SELECT id FROM tasks WHERE status_id = $1 AND deleted_at IS NULL) \
         ORDER BY id FOR NO KEY UPDATE",
        vec![status_id.into()],
    )
    .await?;
    let rows = txn
        .query_all_raw(sea_orm::Statement::from_sql_and_values(
            txn.get_database_backend(),
            "UPDATE github_issue_links SET pending_push = TRUE, updated_at = $2 \
             WHERE task_id IN (SELECT id FROM tasks WHERE status_id = $1 AND deleted_at IS NULL) \
             RETURNING task_id",
            [status_id.into(), chrono::Utc::now().into()],
        ))
        .await?;
    rows.iter()
        .map(|row| row.try_get::<Uuid>("", "task_id").map_err(Into::into))
        .collect()
}

async fn record<C: ConnectionTrait>(
    txn: &C,
    ctx: &TaskEventContext,
    event: &TaskEvent<'_>,
) -> Result<(), AppError> {
    if let Some(activity) = event.activity() {
        match event.dedupe_key(ctx.task_id) {
            Some(key) => {
                record_activity_once(txn, ctx.task_id, ctx.actor_id, &activity, &key).await?
            }
            None => record_activity(txn, ctx.task_id, ctx.actor_id, &activity).await?,
        }
    }
    Ok(())
}

/// 通知と Webhook は操作者を `Uuid` で取る。今の経路では操作者がいつもいる
fn required_actor(ctx: &TaskEventContext, what: &str) -> Result<Uuid, AppError> {
    ctx.actor_id
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!("{what} には操作者が要る")))
}

/// 前後のラベルの (id, 名前) の差分から、1 ラベルにつき 1 件ずつ
/// `LabelAdded` / `LabelRemoved` を渡す。集合が変わらなければ何もしない。
pub async fn dispatch_label_diff<C: ConnectionTrait>(
    txn: &C,
    ctx: &TaskEventContext,
    before: &[(Uuid, String)],
    after: &[(Uuid, String)],
) -> Result<(), AppError> {
    let before_ids: std::collections::HashSet<Uuid> = before.iter().map(|(id, _)| *id).collect();
    let after_ids: std::collections::HashSet<Uuid> = after.iter().map(|(id, _)| *id).collect();
    for (id, name) in after.iter().filter(|(id, _)| !before_ids.contains(id)) {
        let event = TaskEvent::LabelAdded {
            label_id: *id,
            name: name.clone(),
        };
        dispatch(txn, ctx, event).await?;
    }
    for (id, name) in before.iter().filter(|(id, _)| !after_ids.contains(id)) {
        let event = TaskEvent::LabelRemoved {
            label_id: *id,
            name: name.clone(),
        };
        dispatch(txn, ctx, event).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // 画面と既存の行がこの形を読む。種別名と payload を出来事ごとに固定する
    #[test]
    fn activity_shapes_are_fixed() {
        let id = Uuid::nil();
        let at: DateTime<Utc> = "2026-01-02T03:04:05Z".parse().unwrap();
        let day: NaiveDate = "2026-01-02".parse().unwrap();
        let cases = [
            (
                TaskEvent::StatusChanged {
                    from: "Backlog".into(),
                    to: "Done".into(),
                },
                "status_changed",
                json!({ "from": "Backlog", "to": "Done" }),
            ),
            (
                TaskEvent::CompletionRuleChanged {
                    require_all_assignees_done: true,
                },
                "completion_rule_changed",
                json!({ "require_all_assignees_done": true }),
            ),
            (
                TaskEvent::PriorityChanged {
                    from: "low".into(),
                    to: "critical_fire".into(),
                },
                "priority_changed",
                json!({ "from": "low", "to": "critical_fire" }),
            ),
            (
                TaskEvent::TaskTypeChanged {
                    from: None,
                    to: Some("Bug".into()),
                },
                "task_type_changed",
                json!({ "from": null, "to": "Bug" }),
            ),
            (
                TaskEvent::DeadlineChanged {
                    field: "hard_deadline",
                    from: Some(at),
                    to: None,
                },
                "deadline_changed",
                json!({ "field": "hard_deadline", "from": at, "to": null }),
            ),
            (
                TaskEvent::PlannedStartChanged {
                    from: None,
                    to: Some(day),
                },
                "planned_start_changed",
                json!({ "from": null, "to": day }),
            ),
            (TaskEvent::Archived, "archived", json!({})),
            (TaskEvent::Unarchived, "unarchived", json!({})),
            (
                TaskEvent::LabelAdded {
                    label_id: id,
                    name: "bug".into(),
                },
                "label_added",
                json!({ "label_id": id, "name": "bug" }),
            ),
            (
                TaskEvent::LabelRemoved {
                    label_id: id,
                    name: "bug".into(),
                },
                "label_removed",
                json!({ "label_id": id, "name": "bug" }),
            ),
            (
                TaskEvent::AssigneeAdded {
                    user_id: id,
                    role: Some("reviewer".into()),
                },
                "assignee_added",
                json!({ "user_id": id, "role": "reviewer" }),
            ),
            // 一括更新は role を書かない
            (
                TaskEvent::AssigneeAdded {
                    user_id: id,
                    role: None,
                },
                "assignee_added",
                json!({ "user_id": id }),
            ),
            (
                TaskEvent::AssigneeRemoved { user_id: id },
                "assignee_removed",
                json!({ "user_id": id }),
            ),
            (
                TaskEvent::VisibilityChanged {
                    members_only: false,
                    comment_id: None,
                },
                "visibility_changed",
                json!({ "members_only": false }),
            ),
            (
                TaskEvent::VisibilityChanged {
                    members_only: true,
                    comment_id: Some(id),
                },
                "visibility_changed",
                json!({ "members_only": true, "comment_id": id }),
            ),
            (
                TaskEvent::AssigneeCompleted { user_id: id },
                "assignee_completed",
                json!({ "user_id": id }),
            ),
            (
                TaskEvent::AssigneeReopened { user_id: id },
                "assignee_reopened",
                json!({ "user_id": id }),
            ),
            (
                TaskEvent::RelationAdded {
                    relation_type: "blocks",
                    target_seq_id: 7,
                },
                "relation_added",
                json!({ "type": "blocks", "target_seq_id": 7 }),
            ),
            (
                TaskEvent::RelationRemoved {
                    relation_type: "blocked_by",
                    target_seq_id: 7,
                },
                "relation_removed",
                json!({ "type": "blocked_by", "target_seq_id": 7 }),
            ),
            (
                TaskEvent::DescriptionRevisionDeleted {
                    revision_id: id,
                    revision_created_at: at.fixed_offset(),
                    revision_editor_id: None,
                },
                "description_revision_deleted",
                json!({
                    "revision_id": id,
                    "revision_created_at": at.fixed_offset(),
                    "revision_editor_id": null,
                }),
            ),
        ];
        for (event, event_type, payload) in cases {
            assert_eq!(
                event.activity().map(ActivityEvent::into_row),
                Some((event_type.to_string(), payload.clone())),
                "{event_type} {payload}"
            );
            assert_eq!(
                event.dedupe_key(id),
                None,
                "{event_type} は何度でも記録する"
            );
        }
        // コメントの投稿は Model を借りるので、ほかの出来事と別に見る
        let at_fixed = at.fixed_offset();
        let comment = task_comments::Model {
            id,
            task_id: id,
            user_id: id,
            body: "本文".into(),
            parent_comment_id: None,
            created_at: at_fixed,
            updated_at: at_fixed,
            deleted_at: None,
            members_only: false,
        };
        let task = tasks::Model {
            id,
            project_id: id,
            seq_id: 1,
            title: "題".into(),
            description: None,
            status_id: id,
            priority: tasks::TaskPriority::Medium,
            progress_pct: 0,
            progress_before_done: None,
            parent_task_id: None,
            milestone_id: None,
            sprint_id: None,
            soft_deadline: None,
            hard_deadline: None,
            planned_start_on: None,
            require_all_assignees_done: false,
            task_type_id: None,
            estimated_minutes: None,
            is_archived: false,
            created_by: id,
            created_at: at_fixed,
            updated_at: at_fixed,
            completed_at: None,
            deleted_at: None,
            members_only: false,
            created_via: None,
            search_vector: None,
        };
        let comment_cases = [
            (
                TaskEvent::CommentAdded {
                    task: &task,
                    comment: &comment,
                    mentioned: &[],
                    plain_body: "本文",
                },
                "comment_added",
            ),
            (
                TaskEvent::CommentEdited {
                    comment_id: id,
                    added_mentions: &[],
                },
                "comment_edited",
            ),
            (
                TaskEvent::CommentDeleted { comment_id: id },
                "comment_deleted",
            ),
        ];
        for (event, event_type) in comment_cases {
            assert_eq!(
                event.activity().map(ActivityEvent::into_row),
                Some((event_type.to_string(), json!({ "comment_id": id }))),
                "{event_type}"
            );
            assert_eq!(
                event.dedupe_key(id),
                None,
                "{event_type} は何度でも記録する"
            );
        }
        // 説明文のメンションは記録を持たない
        let none = TaskEvent::DescriptionMentioned { mentioned: &[id] };
        assert!(none.activity().is_none());
        assert!(none.dedupe_key(id).is_none());
        // 保存は書き戻しの要求だけで、記録を持たない
        assert!(TaskEvent::Updated.activity().is_none());
        assert!(TaskEvent::Updated.dedupe_key(id).is_none());
    }

    // 連携の payload の形は `payload::task_activities` の試験が固定する。ここは種別と鍵の綴りを見る
    #[test]
    fn forge_kinds_and_dedupe_keys_are_fixed() {
        let source: Uuid = "0197a5b0-0000-7000-8000-000000000001".parse().unwrap();
        let task: Uuid = "0197a5b0-0000-7000-8000-000000000002".parse().unwrap();
        let issue = IssueActivity {
            repo_owner: "acme".into(),
            repo_name: "backend".into(),
            issue_number: 12,
            host: None,
        };
        let commit = CommitActivity {
            host: "github".into(),
            sha: "60cdd77".into(),
            message: "fix: 直す".into(),
            author_handle: "octo".into(),
            author_name: "Octo Cat".into(),
            html_url: "https://example.com/commit/60cdd77".into(),
        };
        let pull_request = PullRequestActivity {
            host: "github".into(),
            number: 5,
            title: "feat: x".into(),
            author_handle: "octo".into(),
            html_url: "https://example.com/pull/5".into(),
            state: "open".into(),
            source: None,
        };
        let pull_request_ref = PullRequestRefActivity {
            host: "github".into(),
            number: 5,
            html_url: "https://example.com/pull/5".into(),
            pull_request_id: source,
        };
        let keyed = |event_type: &str| {
            Some(format!(
                "{event_type}:0197a5b0-0000-7000-8000-000000000001:0197a5b0-0000-7000-8000-000000000002"
            ))
        };
        let cases = [
            (
                TaskEvent::IssueImported(issue.clone()),
                "github_issue_imported",
                None,
            ),
            (TaskEvent::IssueSynced(issue), "github_issue_synced", None),
            (
                TaskEvent::CommitLinked {
                    commit_id: source,
                    activity: commit,
                },
                COMMIT_LINKED_EVENT,
                keyed("forge_commit_linked"),
            ),
            (
                TaskEvent::PullRequestLinked {
                    pull_request_id: source,
                    activity: pull_request.clone(),
                },
                PULL_REQUEST_LINKED_EVENT,
                keyed("forge_pull_request_linked"),
            ),
            (
                TaskEvent::PullRequestMerged {
                    pull_request_id: source,
                    activity: pull_request,
                },
                PULL_REQUEST_MERGED_EVENT,
                keyed("forge_pull_request_merged"),
            ),
            (
                TaskEvent::PullRequestUnlinked(pull_request_ref.clone()),
                crate::forge::pull_requests::PULL_REQUEST_UNLINKED_EVENT,
                None,
            ),
            (
                TaskEvent::MergeEffectsAcknowledged(pull_request_ref),
                MERGE_EFFECTS_ACKNOWLEDGED_EVENT,
                keyed("forge_merge_effects_acknowledged"),
            ),
        ];
        for (event, event_type, key) in cases {
            let row = event.activity().map(ActivityEvent::into_row);
            assert_eq!(row.map(|(kind, _)| kind).as_deref(), Some(event_type));
            assert_eq!(event.dedupe_key(task), key, "{event_type}");
        }
    }
}
