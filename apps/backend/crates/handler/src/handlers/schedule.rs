use axum::{
    Json,
    extract::{Path, State},
};
use axum_extra::extract::Query;
use sea_orm::prelude::Uuid;

use crate::{AppState, error::AppError, extractors::AuthUser, openapi::CrudErrors};
use entity::scopes::Scope;
use payload::schedule::*;

#[axum::debug_handler]
#[utoipa::path(
    get, path = "/{tenant_id}/schedule", tag = "Schedule",
    summary = "期間に重なるタスク・スプリント・マイルストーン",
    params(("tenant_id" = Uuid, Path, description = "テナントID"), ScheduleQuery),
    responses((status = 200, description = "スケジュール", body = ScheduleResponse), CrudErrors)
)]
pub async fn get_schedule(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(tenant_id): Path<Uuid>,
    Query(q): Query<ScheduleQuery>,
) -> Result<Json<ScheduleResponse>, AppError> {
    auth.require_scope(Scope::ReadTask)?;
    let guest_ids = auth
        .ensure_tenant_access_or_guest_scope(&state, tenant_id)
        .await?;
    Ok(Json(
        service::schedule::get_schedule(&state.db, tenant_id, auth.user_id, guest_ids, &q).await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    get, path = "/{tenant_id}/schedule/unscheduled", tag = "Schedule",
    summary = "開始予定日も締切も持たないタスク",
    params(("tenant_id" = Uuid, Path, description = "テナントID"), UnscheduledQuery),
    responses((status = 200, description = "期間の無いタスク", body = UnscheduledResponse), CrudErrors)
)]
pub async fn get_unscheduled(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(tenant_id): Path<Uuid>,
    Query(q): Query<UnscheduledQuery>,
) -> Result<Json<UnscheduledResponse>, AppError> {
    auth.require_scope(Scope::ReadTask)?;
    let guest_ids = auth
        .ensure_tenant_access_or_guest_scope(&state, tenant_id)
        .await?;
    Ok(Json(
        service::schedule::get_unscheduled(&state.db, tenant_id, auth.user_id, guest_ids, &q)
            .await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    get, path = "/{tenant_id}/schedule/unscheduled/count", tag = "Schedule",
    summary = "開始予定日も締切も持たないタスクの件数",
    params(("tenant_id" = Uuid, Path, description = "テナントID"), UnscheduledCountQuery),
    responses((status = 200, description = "期間の無いタスクの件数", body = UnscheduledCountResponse), CrudErrors)
)]
pub async fn get_unscheduled_count(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(tenant_id): Path<Uuid>,
    Query(q): Query<UnscheduledCountQuery>,
) -> Result<Json<UnscheduledCountResponse>, AppError> {
    auth.require_scope(Scope::ReadTask)?;
    let guest_ids = auth
        .ensure_tenant_access_or_guest_scope(&state, tenant_id)
        .await?;
    Ok(Json(
        service::schedule::get_unscheduled_count(&state.db, tenant_id, auth.user_id, guest_ids, &q)
            .await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{tenant_id}/schedule/relations",
    tag = "Schedule",
    summary = "期間内のタスク同士のブロッキング関係",
    params(("tenant_id" = Uuid, Path, description = "テナントID"), ScheduleQuery),
    responses((status = 200, description = "スケジュールの関係", body = ScheduleRelationsResponse), CrudErrors)
)]
pub async fn get_schedule_relations(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(tenant_id): Path<Uuid>,
    Query(q): Query<ScheduleQuery>,
) -> Result<Json<ScheduleRelationsResponse>, AppError> {
    auth.require_scope(Scope::ReadTask)?;
    let guest_ids = auth
        .ensure_tenant_access_or_guest_scope(&state, tenant_id)
        .await?;
    Ok(Json(
        service::schedule::get_schedule_relations(
            &state.db,
            tenant_id,
            auth.user_id,
            guest_ids,
            &q,
        )
        .await?,
    ))
}
