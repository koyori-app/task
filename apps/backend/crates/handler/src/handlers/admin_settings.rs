use crate::AppState;
use crate::client_ip::ClientIp;
use crate::error::AppError;
use crate::extractors::AdminUser;
use crate::handlers::admin_audit::record_audit;
use crate::openapi::SessionAuthErrors;
use axum::{Json, extract::State, http::HeaderMap};
use chrono::Utc;
use entity::system_settings;
use payload::admin_settings::*;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, IntoActiveModel, QueryFilter,
};

fn model_to_response(model: system_settings::Model) -> SystemSettingsResponse {
    SystemSettingsResponse {
        user_registration_enabled: model.user_registration_enabled,
        drive_default_quota_bytes: model.drive_default_quota_bytes,
        drive_system_max_quota_bytes: model.drive_system_max_quota_bytes,
    }
}

async fn load_singleton(
    db: &sea_orm::DatabaseConnection,
) -> Result<system_settings::Model, AppError> {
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

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    tag = "Admin System Settings",
    summary = "システム設定を取得",
    responses(
        (status = 200, description = "システム設定", body = SystemSettingsResponse),
        SessionAuthErrors,
    )
)]
pub async fn get_system_settings(
    _admin: AdminUser,
    State(state): State<AppState>,
) -> Result<Json<SystemSettingsResponse>, AppError> {
    let settings = load_singleton(&state.db).await?;
    Ok(Json(model_to_response(settings)))
}

#[axum::debug_handler]
#[utoipa::path(
    patch,
    path = "/",
    tag = "Admin System Settings",
    summary = "システム設定を更新",
    request_body = UpdateSystemSettingsRequest,
    responses(
        (status = 200, description = "更新後のシステム設定", body = SystemSettingsResponse),
        SessionAuthErrors,
    )
)]
pub async fn update_system_settings(
    admin: AdminUser,
    State(state): State<AppState>,
    headers: HeaderMap,
    client_ip: ClientIp,
    Json(payload): Json<UpdateSystemSettingsRequest>,
) -> Result<Json<SystemSettingsResponse>, AppError> {
    let before = load_singleton(&state.db).await?;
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
        return Ok(Json(model_to_response(before)));
    }

    validate_quota_pair(next_default, next_system_max)?;
    active.updated_at = Set(Utc::now().into());

    let updated = active.update(&state.db).await?;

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

    record_audit(
        &state.db,
        admin.user_id,
        "system.settings.update",
        "system",
        "settings",
        None,
        Some(metadata),
        &headers,
        &client_ip,
    )
    .await?;

    Ok(Json(model_to_response(updated)))
}
