use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};

use crate::{AppState, error::AppError, extractors::AdminUser, openapi::CrudErrors};
use payload::admin_audit_logs::*;

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    tag = "Admin Audit Logs",
    summary = "監査ログ一覧（管理者）",
    params(AuditLogQuery),
    responses(
        (status = 200, description = "監査ログ一覧", body = AuditLogListResponse),
        CrudErrors,
    )
)]
pub async fn list_audit_logs(
    State(state): State<AppState>,
    _admin: AdminUser,
    _headers: HeaderMap,
    Query(params): Query<AuditLogQuery>,
) -> Result<Json<AuditLogListResponse>, AppError> {
    Ok(Json(service::audit::list(&state.db, &params).await?))
}
