//! プロジェクトのラベル。
//!
//! # ロックの方針
//!
//! インポートと名前の変更は、トランザクションの最初の文で [`lock_names`] を取り、プロジェクト単位で直列にする。
//! インポートは名前の順に作るか書き、名前の変更は旧名の行を書いてから新しい名前の作成を待つ。重なると、
//! インポートが新しい名前を作った後に、名前の変更が持つ行を待って輪になる（TASK-806）。advisory は何も持たずに
//! 待つので、ほかのロックと輪にならない。作成・削除・名前を変えない更新は 1 文で 1 つしか持たないので取らない。

use crate::db_handle::DbConn;
use common::ids::ProjectId;
use entity::labels;
use payload::labels::{CreateLabelRequest, ImportConflict, ImportLabelRequest, UpdateLabelRequest};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection,
    EntityTrait, QueryFilter, TransactionTrait, prelude::Uuid, sea_query::OnConflict,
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

/// ラベルのインポートと名前の変更を、プロジェクト単位で直列にする。トランザクションの**最初の文**として呼ぶ。
async fn lock_names<C: ConnectionTrait>(txn: &C, project_id: ProjectId) -> Result<(), AppError> {
    common::db::execute_bound(
        txn,
        "SELECT pg_advisory_xact_lock(806, hashtext(?))",
        vec![project_id.to_string().into()],
    )
    .await?;
    Ok(())
}

pub async fn update_label(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: ProjectId,
    id: Uuid,
    payload: UpdateLabelRequest,
) -> Result<labels::Model, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    if payload.name.is_some() {
        lock_names(&txn, project_id).await?;
    }
    let label = labels::Entity::find_by_id(id)
        .filter(labels::Column::ProjectId.eq(project_id))
        .one(&txn)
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
    let label = active.update(&txn).await?;
    txn.commit().await?;
    Ok(label)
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
    use labels::Column;
    let db = db.conn();
    let mut items: Vec<_> = payload.labels.iter().collect();
    // 同時のインポートが互いの名前を逆の順に入れて待ち合わないよう、名前の順に入れる。
    // 安定ソートなので、同じ名前の重複は送られた順のまま（上書きでは後の方が残る）
    items.sort_by(|a, b| a.name.cmp(&b.name));
    let txn = db.begin().await?;
    lock_names(&txn, project_id).await?;
    // 飛ばすときは、今ある名前を先に読んで書かない（既存の名前への無駄な書き込みを省く）。
    // 名前の変更（`update_label`）とは上の advisory lock で直列になるので、待ちの輪はできない
    let existing: std::collections::HashSet<String> = match payload.on_conflict {
        ImportConflict::Skip => labels::Entity::find()
            .filter(Column::ProjectId.eq(project_id))
            .all(&txn)
            .await?
            .into_iter()
            .map(|label| label.name)
            .collect(),
        ImportConflict::Overwrite => Default::default(),
    };
    for item in items {
        item.validate().map_err(|_| AppError::BadRequest)?;
        if existing.contains(&item.name) {
            continue;
        }
        // 読んだ後に同時に同じ名前を作った側に負けると一意制約に当たるので、
        // 衝突は ON CONFLICT で扱う（TASK-801）
        let mut on_conflict = OnConflict::columns([Column::ProjectId, Column::Name]);
        let on_conflict = match payload.on_conflict {
            ImportConflict::Skip => on_conflict.do_nothing().to_owned(),
            ImportConflict::Overwrite => {
                let mut update = vec![Column::Color, Column::Description];
                if item.icon_emoji.is_some() {
                    update.push(Column::IconEmoji);
                }
                on_conflict.update_columns(update).to_owned()
            }
        };
        labels::Entity::insert(labels::ActiveModel {
            id: Set(Uuid::new_v4()),
            name: Set(item.name.clone()),
            description: Set(item.description.clone()),
            color: Set(item.color.clone()),
            icon_url: Set(None),
            project_id: Set(Some(project_id.into())),
            icon_emoji: Set(item.icon_emoji.clone().flatten()),
        })
        .on_conflict(on_conflict)
        .exec_without_returning(&txn)
        .await?;
    }
    txn.commit().await?;

    list_labels(db, project_id).await
}
