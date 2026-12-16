use axum::{
    Json,
    extract::{Path, Query, State},
};
use sea_orm::prelude::Uuid;

use crate::{AppState, error::AppError, extractors::AuthUser, openapi::CrudErrors};
use entity::scopes::Scope;
use payload::dashboard::*;

#[axum::debug_handler]
#[utoipa::path(
    get, path = "/dashboard", tag = "My Tasks", summary = "ホームのタスク・進捗・最近の更新",
    params(("tenant_id" = Uuid, Path, description = "テナントID"), DashboardQuery),
    responses((status = 200, description = "ダッシュボード", body = DashboardResponse), CrudErrors)
)]
pub async fn get_dashboard(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(tenant_id): Path<Uuid>,
    Query(q): Query<DashboardQuery>,
) -> Result<Json<DashboardResponse>, AppError> {
    auth.require_scope(Scope::ReadTask)?;
    auth.require_scope(Scope::ReadProject)?;
    let guest_ids = auth
        .ensure_tenant_access_or_guest_scope(&state, tenant_id)
        .await?;
    Ok(Json(
        service::dashboard::get_dashboard(&state.db, tenant_id, auth.user_id, guest_ids, &q)
            .await?,
    ))
}
