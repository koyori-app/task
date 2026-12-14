//! プロジェクトのマイルストーン。

use std::collections::HashSet;

use common::ids::ProjectId;
use entity::{milestones, tasks};
use payload::milestones::{
    CreateMilestoneRequest, MilestoneDetail, TaskCounts, UpdateMilestoneRequest,
};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter,
    prelude::Uuid,
};

use crate::error::AppError;

pub async fn list_milestones<C: ConnectionTrait>(
    db: &C,
    project_id: ProjectId,
) -> Result<Vec<milestones::Model>, AppError> {
    Ok(milestones::Entity::find()
        .filter(milestones::Column::ProjectId.eq(project_id))
        .all(db)
        .await?)
}

pub async fn create_milestone<C: ConnectionTrait>(
    db: &C,
    project_id: ProjectId,
    created_by: Uuid,
    payload: CreateMilestoneRequest,
) -> Result<milestones::Model, AppError> {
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

pub async fn get_milestone<C: ConnectionTrait>(
    db: &C,
    project_id: ProjectId,
    id: Uuid,
) -> Result<MilestoneDetail, AppError> {
    let milestone = milestones::Entity::find_by_id(id)
        .filter(milestones::Column::ProjectId.eq(project_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;

    let all_tasks = tasks::Entity::find()
        .filter(tasks::Column::MilestoneId.eq(id))
        .filter(tasks::Column::DeletedAt.is_null())
        .all(db)
        .await?;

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

pub async fn update_milestone<C: ConnectionTrait>(
    db: &C,
    project_id: ProjectId,
    id: Uuid,
    payload: UpdateMilestoneRequest,
) -> Result<milestones::Model, AppError> {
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

pub async fn delete_milestone<C: ConnectionTrait>(
    db: &C,
    project_id: ProjectId,
    id: Uuid,
) -> Result<(), AppError> {
    // tasks.milestone_id cascades to NULL via FK ON DELETE SET NULL
    let result = milestones::Entity::delete_many()
        .filter(milestones::Column::Id.eq(id))
        .filter(milestones::Column::ProjectId.eq(project_id))
        .exec(db)
        .await?;
    if result.rows_affected == 0 {
        return Err(AppError::NotFound);
    }
    Ok(())
}
