//! 担当者ごとの完了（`tasks.require_all_assignees_done`）。
//! docs/dev/features/tasks/1.core.md の「担当者」。
//!
//! 設定が on のタスクは、担当者全員が自分の分を完了にした時点で完了ステータスへ移る。
//! 完了ステータスへ直接移す経路は [`ensure_can_enter_done`] で止め、
//! 完了から戻す経路は [`reset_assignee_completions`] で全員の完了を消す。

use chrono::Utc;
use sea_orm::sea_query::{Expr, LockType};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DbErr, EntityTrait,
    PaginatorTrait, QueryFilter, QuerySelect, Value, prelude::Uuid,
};

use crate::custom_fields::ensure_required_custom_fields;
use crate::error::AppError;
use crate::events::task::{TaskEvent, TaskEventContext, dispatch};
use entity::{project_statuses, task_assignees, tasks};
use payload::tasks::{ASSIGNEES_NOT_DONE, COMPLETION_NOT_REQUIRED, TASK_ALREADY_DONE};

/// 未完了（`completed_at IS NULL`）の担当者数。
pub async fn pending_assignee_count<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
) -> Result<u64, DbErr> {
    task_assignees::Entity::find()
        .filter(task_assignees::Column::TaskId.eq(task_id))
        .filter(task_assignees::Column::CompletedAt.is_null())
        .count(db)
        .await
}

/// 未完了の担当者が残っていて、完了へ入れないタスクか。
/// 設定が off、または担当者 0 人なら false。完了へ入る経路の判定はすべてこれを使う。
pub async fn has_pending_assignees<C: ConnectionTrait>(
    db: &C,
    task: &tasks::Model,
) -> Result<bool, DbErr> {
    Ok(task.require_all_assignees_done && pending_assignee_count(db, task.id).await? > 0)
}

/// 未完了のタスクを完了ステータスへ直接移してよいか。
/// 設定が on で未完了の担当者が 1 人でもいれば 409 `assignees-not-done`。担当者 0 人は通す。
pub async fn ensure_can_enter_done<C: ConnectionTrait>(
    db: &C,
    task: &tasks::Model,
) -> Result<(), AppError> {
    if has_pending_assignees(db, task).await? {
        return Err(AppError::ConflictDetail(ASSIGNEES_NOT_DONE.into()));
    }
    Ok(())
}

/// タスクの担当者全員の `completed_at` を消す。
pub async fn reset_assignee_completions<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
) -> Result<(), DbErr> {
    task_assignees::Entity::update_many()
        .col_expr(
            task_assignees::Column::CompletedAt,
            Expr::value(Option::<chrono::DateTime<Utc>>::None),
        )
        .filter(task_assignees::Column::TaskId.eq(task_id))
        .filter(task_assignees::Column::CompletedAt.is_not_null())
        .exec(db)
        .await?;
    Ok(())
}

/// あるステータスにいる全タスクの行を `FOR NO KEY UPDATE`（後に続く `UPDATE` と同じ強さ）で取る
/// （`ORDER BY id` で取る順を固定する）。一括でタスクの完了や `status_id` を書き換える経路は、
/// 先にこれを呼んで「タスク行 → リンク行 → 担当者行」の順に揃える。
/// ステータスの削除は削除済みのタスクも移すので、削除済みのタスクの行も取る。
pub async fn lock_tasks_in_status<C: ConnectionTrait>(
    db: &C,
    status_id: Uuid,
) -> Result<(), DbErr> {
    common::db::execute_bound(
        db,
        "SELECT id FROM tasks WHERE status_id = $1 ORDER BY id FOR NO KEY UPDATE",
        vec![Value::from(status_id)],
    )
    .await?;
    Ok(())
}

/// あるステータスにいる全タスクの担当者の完了を消す（ステータスの一括移行用）。
pub async fn reset_assignee_completions_in_status<C: ConnectionTrait>(
    db: &C,
    status_id: Uuid,
) -> Result<(), DbErr> {
    common::db::execute_bound(
        db,
        "UPDATE task_assignees SET completed_at = NULL WHERE completed_at IS NOT NULL \
         AND task_id IN (SELECT id FROM tasks WHERE status_id = $1 AND deleted_at IS NULL)",
        vec![Value::from(status_id)],
    )
    .await?;
    Ok(())
}

pub struct CompletionOutcome {
    pub task: tasks::Model,
    /// 取り込み元 Issue への書き戻しの印を立てた（呼び出し側がコミット後にジョブを積む）
    pub pending_push: bool,
}

/// タスク行を `FOR NO KEY UPDATE` で取る。担当者・完了に触る経路は、必ず最初にこれを呼ぶ
/// （ロック順は「タスク行 → 担当者行」で統一する。逆順があるとデッドロックする）。
/// `FOR UPDATE` にしないのは、ほかのタスクの親やリンクが行う外部キーの検査（`KEY SHARE`）を待たせないため。
pub async fn lock_task<C: ConnectionTrait>(
    txn: &C,
    project_id: Uuid,
    task_id: Uuid,
) -> Result<tasks::Model, AppError> {
    tasks::Entity::find_by_id(task_id)
        .filter(tasks::Column::ProjectId.eq(project_id))
        .filter(tasks::Column::DeletedAt.is_null())
        .lock(LockType::NoKeyUpdate)
        .one(txn)
        .await?
        .ok_or(AppError::NotFound)
}

/// タスクと本人の担当者行をロック付き（タスク行 → 担当者行の順）で取る。
/// 同時に 2 人が完了にしても、担当者の追加・削除と重なっても、このロックで直列になる。
/// 担当者が既に外されていれば 404。
async fn lock_task_and_assignee<C: ConnectionTrait>(
    txn: &C,
    project_id: Uuid,
    task_id: Uuid,
    user_id: Uuid,
) -> Result<(tasks::Model, task_assignees::Model), AppError> {
    let task = lock_task(txn, project_id, task_id).await?;
    if !task.require_all_assignees_done {
        return Err(AppError::ConflictDetail(COMPLETION_NOT_REQUIRED.into()));
    }
    let assignee = task_assignees::Entity::find()
        .filter(task_assignees::Column::TaskId.eq(task_id))
        .filter(task_assignees::Column::UserId.eq(user_id))
        .lock(LockType::Update)
        .one(txn)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok((task, assignee))
}

/// 自分の分を完了にする。最後の 1 人なら、既定の完了ステータスへ移す。
/// 呼び出し側がトランザクションを開いて commit する。
pub async fn complete_assignee<C: ConnectionTrait>(
    txn: &C,
    project_id: Uuid,
    task_id: Uuid,
    user_id: Uuid,
) -> Result<CompletionOutcome, AppError> {
    // 移す先（既定の完了）はタスク行より先に取る。最後の 1 人でなければ使わない
    let done = crate::statuses::lock_default_done_status(txn, project_id).await?;
    let (task, assignee) = lock_task_and_assignee(txn, project_id, task_id, user_id).await?;
    let ctx = TaskEventContext {
        project_id,
        task_id,
        actor_id: Some(user_id),
        notify: true,
    };

    if assignee.completed_at.is_none() {
        let mut active: task_assignees::ActiveModel = assignee.into();
        active.completed_at = Set(Some(Utc::now().into()));
        active.update(txn).await?;
        dispatch(txn, &ctx, TaskEvent::AssigneeCompleted { user_id }).await?;
    }

    let current = project_statuses::Entity::find_by_id(task.status_id)
        .one(txn)
        .await?;
    let already_done = current.as_ref().is_some_and(|s| s.is_done());
    if already_done || pending_assignee_count(txn, task_id).await? > 0 {
        return Ok(CompletionOutcome {
            task,
            pending_push: false,
        });
    }

    let done = done.ok_or(AppError::Conflict)?;
    // 直接移すときと同じ条件。未入力なら全体が巻き戻り、最後の人の完了も記録されない
    ensure_required_custom_fields(txn, project_id, task_id, None).await?;

    let from = current.map(|s| s.name).unwrap_or_default();
    let now = Utc::now();
    let completed_at = task.completed_at;
    let mut active: tasks::ActiveModel = task.into();
    active.status_id = Set(done.id);
    active.completed_at = Set(crate::statuses::completed_at_in(&done, completed_at));
    let auto_progress = crate::task_progress::enabled(txn, project_id).await?;
    crate::task_progress::apply(&mut active, Some((false, true)), auto_progress, None);
    active.updated_at = Set(now.into());
    let task = active.update(txn).await?;
    dispatch(
        txn,
        &ctx,
        TaskEvent::StatusChanged {
            from,
            to: done.name,
        },
    )
    .await?;
    let pending_push = dispatch(txn, &ctx, TaskEvent::Updated).await?.pending_push;
    Ok(CompletionOutcome { task, pending_push })
}

/// 自分の分の完了を取り消す。タスクが完了済みの間は取り消せない（先にステータスを戻す）。
pub async fn reopen_assignee<C: ConnectionTrait>(
    txn: &C,
    project_id: Uuid,
    task_id: Uuid,
    user_id: Uuid,
) -> Result<tasks::Model, AppError> {
    let (task, assignee) = lock_task_and_assignee(txn, project_id, task_id, user_id).await?;

    let current = project_statuses::Entity::find_by_id(task.status_id)
        .one(txn)
        .await?;
    if current.is_some_and(|s| s.is_done()) {
        return Err(AppError::ConflictDetail(TASK_ALREADY_DONE.into()));
    }

    if assignee.completed_at.is_some() {
        let mut active: task_assignees::ActiveModel = assignee.into();
        active.completed_at = Set(None);
        active.update(txn).await?;
        let ctx = TaskEventContext {
            project_id,
            task_id,
            actor_id: Some(user_id),
            notify: true,
        };
        dispatch(txn, &ctx, TaskEvent::AssigneeReopened { user_id }).await?;
    }
    Ok(task)
}
