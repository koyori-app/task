//! プロジェクトのマイルストーン。

use crate::db_handle::DbConn;
use std::collections::HashSet;

use common::ids::ProjectId;
use entity::{milestones, tasks};
use payload::milestones::{
    CreateMilestoneRequest, MilestoneDetail, TaskCounts, UpdateMilestoneRequest,
};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, TransactionTrait, prelude::Uuid, sea_query::LockType,
};

use crate::error::AppError;

pub async fn list_milestones<C: DbConn>(
    db: &C,
    project_id: ProjectId,
) -> Result<Vec<milestones::Model>, AppError> {
    let db = db.conn();
    Ok(milestones::Entity::find()
        .filter(milestones::Column::ProjectId.eq(project_id))
        .all(db)
        .await?)
}

pub async fn create_milestone<C: DbConn>(
    db: &C,
    project_id: ProjectId,
    created_by: Uuid,
    payload: CreateMilestoneRequest,
) -> Result<milestones::Model, AppError> {
    let db = db.conn();
    Ok(milestones::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id.into()),
        name: Set(payload.name),
        description: Set(payload.description),
        due_date: Set(payload.due_date),
        created_by: Set(created_by),
        created_at: Set(chrono::Utc::now().into()),
        updated_at: Set(chrono::Utc::now().into()),
    }
    .insert(db)
    .await?)
}

pub async fn get_milestone<C: DbConn>(
    db: &C,
    project_id: ProjectId,
    id: Uuid,
    read: &crate::access::ProjectRead,
) -> Result<MilestoneDetail, AppError> {
    let db = db.conn();
    let milestone = milestones::Entity::find_by_id(id)
        .filter(milestones::Column::ProjectId.eq(project_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;

    let mut task_query = tasks::Entity::find()
        .filter(tasks::Column::MilestoneId.eq(id))
        .filter(tasks::Column::DeletedAt.is_null());
    if read.is_public() {
        task_query = task_query.filter(tasks::Column::MembersOnly.eq(false));
    }
    let all_tasks = task_query.all(db).await?;

    let total = all_tasks.len();
    let done = if total > 0 {
        // Fetch done statuses for this project
        let done_statuses: HashSet<Uuid> = entity::project_statuses::Entity::find()
            .filter(entity::project_statuses::Column::ProjectId.eq(project_id))
            .filter(
                entity::project_statuses::Column::Category
                    .eq(entity::project_statuses::StatusCategory::Done),
            )
            .all(db)
            .await?
            .into_iter()
            .map(|s| s.id)
            .collect();
        all_tasks
            .iter()
            .filter(|t| done_statuses.contains(&t.status_id))
            .count()
    } else {
        0
    };

    let progress_pct = (done * 100).checked_div(total).unwrap_or(0) as u32;

    Ok(MilestoneDetail {
        milestone: milestone.into(),
        progress_pct,
        task_counts: TaskCounts { total, done },
    })
}

pub async fn update_milestone<C: DbConn>(
    db: &C,
    project_id: ProjectId,
    id: Uuid,
    payload: UpdateMilestoneRequest,
) -> Result<milestones::Model, AppError> {
    let db = db.conn();
    let milestone = milestones::Entity::find_by_id(id)
        .filter(milestones::Column::ProjectId.eq(project_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    let mut active: milestones::ActiveModel = milestone.into();
    if let Some(v) = payload.name {
        active.name = Set(v);
    }
    if payload.clear_description {
        active.description = Set(None);
    } else if let Some(v) = payload.description {
        active.description = Set(Some(v));
    }
    if let Some(v) = payload.due_date {
        active.due_date = Set(v);
    }
    active.updated_at = Set(chrono::Utc::now().into());
    Ok(active.update(db).await?)
}

/// マイルストーンを消す。付いていたタスク（削除済みも）は FK の `ON DELETE SET NULL` で未設定に戻る。
pub async fn delete_milestone(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: ProjectId,
    id: Uuid,
) -> Result<(), AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    milestones::Entity::find_by_id(id)
        .filter(milestones::Column::ProjectId.eq(project_id))
        .lock(LockType::Update)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    // 外部キーの ON DELETE SET NULL はタスク行を物理順に書くので、先に ID 順で取る。削除済みのタスクも書かれるので含める
    tasks::Entity::find()
        .filter(tasks::Column::MilestoneId.eq(id))
        .order_by_asc(tasks::Column::Id)
        .lock(LockType::NoKeyUpdate)
        .all(&txn)
        .await?;
    milestones::Entity::delete_by_id(id).exec(&txn).await?;
    txn.commit().await?;
    Ok(())
}
