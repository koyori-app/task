//! タスクの担当者（一覧・追加・ロール変更・削除・自分の分の完了と取り消し）。

use crate::db_handle::DbConn;
use sea_orm::sea_query::LockType;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QuerySelect, TransactionTrait, prelude::Uuid,
};

use common::error::AppError;
use entity::{task_assignees, tasks};
use payload::tasks::AddAssigneeRequest;

use crate::access::require_assignable;
use crate::events::task::{TaskEvent, TaskEventContext, dispatch};
use crate::task_completion;

pub async fn list<C: DbConn>(
    db: &C,
    task_id: Uuid,
) -> Result<Vec<task_assignees::Model>, AppError> {
    let db = db.conn();
    let assignees = task_assignees::Entity::find()
        .filter(task_assignees::Column::TaskId.eq(task_id))
        .all(db)
        .await?;
    Ok(assignees)
}

pub async fn add(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: Uuid,
    project_id: Uuid,
    task_id: Uuid,
    actor_id: Uuid,
    payload: &AddAssigneeRequest,
) -> Result<task_assignees::Model, AppError> {
    let db = db.conn();
    let role = payload.role.clone();
    let txn = db.begin().await?;
    // 活動が参照する操作者の行は、タスクの行より先に取る（強制削除と同じ向き。service::user_guard）
    crate::user_guard::ensure_active_actor(&txn, actor_id).await?;
    require_assignable(&txn, tenant_id, project_id, payload.user_id).await?;
    // 「自分の分の完了」と重なっても判定がずれないよう、先にタスク行をロックする
    crate::task_completion::lock_task(&txn, project_id, task_id).await?;
    let duplicate = task_assignees::Entity::find()
        .filter(task_assignees::Column::TaskId.eq(task_id))
        .filter(task_assignees::Column::UserId.eq(payload.user_id))
        .one(&txn)
        .await?;
    if duplicate.is_some() {
        return Err(AppError::Conflict);
    }
    let assignee = task_assignees::ActiveModel {
        id: Set(Uuid::new_v4()),
        task_id: Set(task_id),
        user_id: Set(payload.user_id),
        role: Set(role.clone()),
        assigned_at: Set(chrono::Utc::now().into()),
        completed_at: Set(None),
    }
    .insert(&txn)
    .await?;
    let ctx = TaskEventContext {
        project_id,
        task_id,
        actor_id: Some(actor_id),
        notify: true,
    };
    let event = TaskEvent::AssigneeAdded {
        user_id: payload.user_id,
        role: Some(role),
    };
    dispatch(&txn, &ctx, event).await?;
    txn.commit().await?;
    Ok(assignee)
}

pub async fn update_role(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: Uuid,
    task_id: Uuid,
    user_id: Uuid,
    role: String,
) -> Result<task_assignees::Model, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    crate::task_completion::lock_task(&txn, project_id, task_id).await?;
    let assignee = task_assignees::Entity::find()
        .filter(task_assignees::Column::TaskId.eq(task_id))
        .filter(task_assignees::Column::UserId.eq(user_id))
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    let mut active: task_assignees::ActiveModel = assignee.into();
    active.role = Set(role);
    let updated = active.update(&txn).await?;
    txn.commit().await?;
    Ok(updated)
}

pub async fn remove(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: Uuid,
    task_id: Uuid,
    user_id: Uuid,
    actor_id: Uuid,
) -> Result<(), AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    // 活動が参照する操作者の行は、タスクの行より先に取る（強制削除と同じ向き。service::user_guard）
    crate::user_guard::ensure_active_actor(&txn, actor_id).await?;
    // 完了処理と同じ順（タスク行 → 担当者行）でロックする
    crate::task_completion::lock_task(&txn, project_id, task_id).await?;
    let assignee = task_assignees::Entity::find()
        .filter(task_assignees::Column::TaskId.eq(task_id))
        .filter(task_assignees::Column::UserId.eq(user_id))
        .lock(LockType::Update)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    task_assignees::Entity::delete_by_id(assignee.id)
        .exec(&txn)
        .await?;
    let ctx = TaskEventContext {
        project_id,
        task_id,
        actor_id: Some(actor_id),
        notify: true,
    };
    dispatch(&txn, &ctx, TaskEvent::AssigneeRemoved { user_id }).await?;
    txn.commit().await?;
    Ok(())
}

/// 自分の担当分を完了にする（本人かどうかは呼び出し側が確かめる）。
pub async fn complete(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: Uuid,
    task_id: Uuid,
    user_id: Uuid,
) -> Result<task_completion::CompletionOutcome, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    // 活動が参照する操作者の行は、タスクの行より先に取る（強制削除と同じ向き。service::user_guard）
    crate::user_guard::ensure_active_actor(&txn, user_id).await?;
    let outcome = task_completion::complete_assignee(&txn, project_id, task_id, user_id).await?;
    txn.commit().await?;
    Ok(outcome)
}

/// 自分の担当分の完了を取り消す（本人かどうかは呼び出し側が確かめる）。
pub async fn reopen(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: Uuid,
    task_id: Uuid,
    user_id: Uuid,
) -> Result<tasks::Model, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    // 活動が参照する操作者の行は、タスクの行より先に取る（強制削除と同じ向き。service::user_guard）
    crate::user_guard::ensure_active_actor(&txn, user_id).await?;
    let task = task_completion::reopen_assignee(&txn, project_id, task_id, user_id).await?;
    txn.commit().await?;
    Ok(task)
}
