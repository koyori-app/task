use crate::AppState;
use crate::client_ip::ClientIp;
use crate::error::AppError;
use crate::extractors::AdminUser;
use crate::handlers::admin_audit::audit_origin;
use crate::openapi::SessionAuthErrors;
use axum::{Json, extract::State, http::HeaderMap};
use entity::system_settings;
use payload::admin_settings::*;
use service::admin_settings;

fn model_to_response(model: system_settings::Model) -> SystemSettingsResponse {
    SystemSettingsResponse {
        user_registration_enabled: model.user_registration_enabled,
        drive_default_quota_bytes: model.drive_default_quota_bytes,
        drive_system_max_quota_bytes: model.drive_system_max_quota_bytes,
    }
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
    let settings = admin_settings::load(&state.db).await?;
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
    let updated = admin_settings::update(
        &state.db,
        admin.user_id,
        payload,
        audit_origin(&headers, &client_ip),
    )
    .await?;
    Ok(Json(model_to_response(updated)))
}
