//! プロジェクトのマイルストーン。

use crate::db_handle::DbConn;

use common::ids::ProjectId;
use entity::{milestones, tasks};
use payload::milestones::{
    CreateMilestoneRequest, MilestoneDetail, TaskCounts, UpdateMilestoneRequest,
};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseBackend,
    DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Statement,
    TransactionTrait, prelude::Uuid, sea_query::LockType,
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

    // ステータスが引けないタスクも全件数に入れるので LEFT JOIN にする
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            r#"
SELECT count(*) AS total,
       count(*) FILTER (WHERE s.category = 'done') AS done
FROM tasks t
LEFT JOIN project_statuses s ON s.id = t.status_id AND s.project_id = $2
WHERE t.milestone_id = $1 AND t.deleted_at IS NULL
  AND ($3 = false OR t.members_only = false)
"#,
            [
                id.into(),
                Uuid::from(project_id).into(),
                read.is_public().into(),
            ],
        ))
        .await?
        .ok_or(AppError::NotFound)?;
    let count = |column: &str| -> Result<usize, AppError> {
        usize::try_from(row.try_get::<i64>("", column)?)
            .map_err(|e| sea_orm::DbErr::Type(e.to_string()).into())
    };
    let total = count("total")?;
    let done = count("done")?;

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
