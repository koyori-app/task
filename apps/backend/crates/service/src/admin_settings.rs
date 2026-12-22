//! システム設定（`system_settings` の 1 行）の読み取りと更新。

use crate::db_handle::DbConn;
use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, IntoActiveModel, QueryFilter,
    prelude::Uuid,
};

use common::error::AppError;
use entity::system_settings;
use payload::admin_settings::UpdateSystemSettingsRequest;

use crate::audit::AuditOrigin;

pub async fn load<C: DbConn>(db: &C) -> Result<system_settings::Model, AppError> {
    let db = db.conn();
    system_settings::Entity::find()
        .filter(system_settings::Column::Singleton.eq(true))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)
}

fn validate_quota_pair(default_bytes: i64, system_max_bytes: i64) -> Result<(), AppError> {
    if default_bytes < 0 || system_max_bytes < 0 {
        return Err(AppError::BadRequest);
    }
    if system_max_bytes > 0 && default_bytes > system_max_bytes {
        return Err(AppError::BadRequest);
    }
    Ok(())
}

/// 設定を更新して監査ログを残し、更新後の行を返す。変更が無ければ読んだ行をそのまま返す。
pub async fn update<C: DbConn>(
    db: &C,
    actor_id: Uuid,
    payload: UpdateSystemSettingsRequest,
    origin: AuditOrigin,
) -> Result<system_settings::Model, AppError> {
    let db = db.conn();
    let before = load(db).await?;
    let mut active = before.clone().into_active_model();
    let mut changed_fields: Vec<&str> = Vec::new();

    let mut next_default = before.drive_default_quota_bytes;
    let mut next_system_max = before.drive_system_max_quota_bytes;

    if let Some(v) = payload.user_registration_enabled {
        if v != before.user_registration_enabled {
            changed_fields.push("user_registration_enabled");
        }
        active.user_registration_enabled = Set(v);
    }
    if let Some(v) = payload.drive_default_quota_bytes {
        if v != before.drive_default_quota_bytes {
            changed_fields.push("drive_default_quota_bytes");
        }
        next_default = v;
        active.drive_default_quota_bytes = Set(v);
    }
    if let Some(v) = payload.drive_system_max_quota_bytes {
        if v != before.drive_system_max_quota_bytes {
            changed_fields.push("drive_system_max_quota_bytes");
        }
        next_system_max = v;
        active.drive_system_max_quota_bytes = Set(v);
    }

    if changed_fields.is_empty() {
        return Ok(before);
    }

    validate_quota_pair(next_default, next_system_max)?;
    active.updated_at = Set(Utc::now().into());

    let updated = active.update(db).await?;

    let metadata = serde_json::json!({
        "changed_fields": changed_fields,
        "before": {
            "user_registration_enabled": before.user_registration_enabled,
            "drive_default_quota_bytes": before.drive_default_quota_bytes,
            "drive_system_max_quota_bytes": before.drive_system_max_quota_bytes,
        },
        "after": {
            "user_registration_enabled": updated.user_registration_enabled,
            "drive_default_quota_bytes": updated.drive_default_quota_bytes,
            "drive_system_max_quota_bytes": updated.drive_system_max_quota_bytes,
        },
    });

    crate::audit::record(
        db,
        actor_id,
        "system.settings.update",
        "system",
        "settings",
        None,
        Some(metadata),
        origin,
    )
    .await?;

    Ok(updated)
}
