//! テナントのオーナーと `Admin` が読む監査ログ。
use axum::{
    Json,
    extract::{Path, Query, State},
};
use sea_orm::prelude::Uuid;

use crate::auth_helpers::require_tenant_admin;
use crate::{AppState, error::AppError, extractors::AuthUser, openapi::CrudErrors};
use payload::tenant_audit_logs::*;

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{tenant_id}/audit-logs",
    tag = "Tenant Audit Logs",
    summary = "テナントの監査ログ一覧",
    params(("tenant_id" = Uuid, Path), TenantAuditLogQuery),
    responses(
        (status = 200, description = "テナントの監査ログ一覧", body = TenantAuditLogListResponse),
        (status = 400, description = "cursor・from・to を読めません", body = crate::error::ServerError),
        CrudErrors,
    )
)]
pub async fn list_tenant_audit_logs(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(tenant_id): Path<Uuid>,
    Query(params): Query<TenantAuditLogQuery>,
) -> Result<Json<TenantAuditLogListResponse>, AppError> {
    // `read_api` のトークンはすべての `read:*` を満たすので、スコープではなくセッションに限る
    auth.require_session()?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;
    require_tenant_admin(&state.db, tenant_id, auth.user_id).await?;
    service::audit::list_for_tenant(&state.db, tenant_id, params)
        .await
        .map(Json)
}
