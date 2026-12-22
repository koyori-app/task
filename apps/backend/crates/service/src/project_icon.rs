//! プロジェクトのアイコン画像。キーと保存は `icon_image` をテナントと共有する。

use crate::db_handle::DbConn;
use bytes::Bytes;
use common::error::AppError;
use entity::projects;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, DatabaseTransaction,
    EntityTrait, QueryFilter, QuerySelect, TransactionTrait, prelude::Uuid,
};

use crate::icon_image;
use crate::storage::StorageBackend;

const PREFIX: &str = "project-icon";

pub fn key_mime(key: &str) -> Option<&'static str> {
    icon_image::key_mime(PREFIX, key)
}

pub async fn delete_object(storage: &dyn StorageBackend, key: &str) {
    icon_image::delete_object(storage, PREFIX, key).await;
}

/// 画像の差し替えと競り合っても旧画像のキーを取り違えないよう、プロジェクトの行をロックして読む。
pub async fn lock_project(
    txn: &DatabaseTransaction,
    tenant_id: Uuid,
    id: Uuid,
) -> Result<projects::Model, AppError> {
    projects::Entity::find_by_id(id)
        .filter(projects::Column::TenantId.eq(tenant_id))
        .lock_exclusive()
        .one(txn)
        .await?
        .ok_or(AppError::NotFound)
}

/// テナントの削除で一緒に消えるプロジェクトの画像キー。行をロックし、削除と競る画像の差し替えを待たせる。
/// 呼び出し側はテナントの行を先にロックしておく（プロジェクトの更新と同じ順）。
pub async fn lock_tenant_icon_keys(
    txn: &DatabaseTransaction,
    tenant_id: Uuid,
) -> Result<Vec<String>, AppError> {
    Ok(projects::Entity::find()
        .filter(projects::Column::TenantId.eq(tenant_id))
        .lock_exclusive()
        .all(txn)
        .await?
        .into_iter()
        .filter_map(|project| project.icon_storage_key)
        .collect())
}

pub async fn upload(
    db: &impl DbConn<Conn = DatabaseConnection>,
    storage: &dyn StorageBackend,
    base_url: &str,
    tenant_id: Uuid,
    id: Uuid,
    bytes: Bytes,
) -> Result<projects::Model, AppError> {
    let db = db.conn();
    let key = icon_image::store(storage, PREFIX, bytes).await?;

    let staged = async {
        let txn = db.begin().await?;
        let project = lock_project(&txn, tenant_id, id).await?;
        let old_key = project.icon_storage_key.clone();
        let mut active: projects::ActiveModel = project.into();
        active.icon_storage_key = Set(Some(key.clone()));
        active.icon_url = Set(Some(format!(
            "{}/v1/project-icons/{key}",
            base_url.trim_end_matches('/')
        )));
        active.icon_emoji = Set(None);
        let updated = active.update(&txn).await?;
        Ok::<_, AppError>((txn, updated, old_key))
    }
    .await;
    let (txn, updated, old_key) = match staged {
        Ok(staged) => staged,
        Err(error) => {
            delete_object(storage, &key).await;
            return Err(error);
        }
    };
    // COMMIT の結果が不明な場合、新旧どちらの画像が現用か判定できない。
    txn.commit().await?;
    if let Some(key) = old_key {
        delete_object(storage, &key).await;
    }
    Ok(updated)
}
