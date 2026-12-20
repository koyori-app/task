//! プロジェクトのラベル。

use crate::db_handle::DbConn;
use common::ids::ProjectId;
use entity::labels;
use payload::labels::{CreateLabelRequest, ImportConflict, ImportLabelRequest, UpdateLabelRequest};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter,
    TransactionTrait, prelude::Uuid,
};
use validator::Validate;

use crate::error::AppError;

pub async fn list_labels<C: DbConn>(
    db: &C,
    project_id: ProjectId,
) -> Result<Vec<labels::Model>, AppError> {
    let db = db.conn();
    Ok(labels::Entity::find()
        .filter(labels::Column::ProjectId.eq(project_id))
        .all(db)
        .await?)
}

pub async fn create_label<C: DbConn>(
    db: &C,
    project_id: ProjectId,
    payload: CreateLabelRequest,
) -> Result<labels::Model, AppError> {
    let db = db.conn();
    Ok(labels::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set(payload.name),
        description: Set(payload.description),
        color: Set(payload.color),
        icon_url: Set(payload.icon_url),
        project_id: Set(Some(project_id.into())),
        icon_emoji: Set(payload.icon_emoji),
    }
    .insert(db)
    .await?)
}

pub async fn update_label<C: DbConn>(
    db: &C,
    project_id: ProjectId,
    id: Uuid,
    payload: UpdateLabelRequest,
) -> Result<labels::Model, AppError> {
    let db = db.conn();
    let label = labels::Entity::find_by_id(id)
        .filter(labels::Column::ProjectId.eq(project_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    let mut active: labels::ActiveModel = label.into();
    if let Some(v) = payload.name {
        active.name = Set(v);
    }
    if let Some(v) = payload.description {
        active.description = Set(v);
    }
    if let Some(v) = payload.color {
        active.color = Set(v);
    }
    if payload.clear_icon_url {
        active.icon_url = Set(None);
    } else if let Some(v) = payload.icon_url {
        active.icon_url = Set(Some(v));
    }
    if payload.clear_icon_emoji {
        active.icon_emoji = Set(None);
    } else if let Some(v) = payload.icon_emoji {
        active.icon_emoji = Set(Some(v));
    }
    Ok(active.update(db).await?)
}

pub async fn delete_label<C: DbConn>(
    db: &C,
    project_id: ProjectId,
    id: Uuid,
) -> Result<(), AppError> {
    let db = db.conn();
    let result = labels::Entity::delete_many()
        .filter(labels::Column::Id.eq(id))
        .filter(labels::Column::ProjectId.eq(project_id))
        .exec(db)
        .await?;
    if result.rows_affected == 0 {
        return Err(AppError::NotFound);
    }
    Ok(())
}

pub async fn import_labels(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: ProjectId,
    payload: ImportLabelRequest,
) -> Result<Vec<labels::Model>, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    for item in &payload.labels {
        item.validate().map_err(|_| AppError::BadRequest)?;
        let existing = labels::Entity::find()
            .filter(labels::Column::ProjectId.eq(project_id))
            .filter(labels::Column::Name.eq(&item.name))
            .one(&txn)
            .await?;

        match existing {
            Some(l) => {
                if matches!(payload.on_conflict, ImportConflict::Overwrite) {
                    let mut active: labels::ActiveModel = l.into();
                    active.color = Set(item.color.clone());
                    active.description = Set(item.description.clone());
                    if let Some(icon_emoji) = &item.icon_emoji {
                        active.icon_emoji = Set(icon_emoji.clone());
                    }
                    active.update(&txn).await?;
                }
            }
            None => {
                labels::ActiveModel {
                    id: Set(Uuid::new_v4()),
                    name: Set(item.name.clone()),
                    description: Set(item.description.clone()),
                    color: Set(item.color.clone()),
                    icon_url: Set(None),
                    project_id: Set(Some(project_id.into())),
                    icon_emoji: Set(item.icon_emoji.clone().flatten()),
                }
                .insert(&txn)
                .await?;
            }
        }
    }
    txn.commit().await?;

    list_labels(db, project_id).await
}
