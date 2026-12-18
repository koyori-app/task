use crate::AppState;
use crate::error::{AppError, ServerError};
use crate::extractors::AuthUser;
use crate::handlers::tasks::resolve_task;
use crate::openapi::{CrudErrors, InvalidInputError};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use axum_valid::Valid;
use payload::time_tracking::*;
use sea_orm::prelude::Uuid;

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{id}/time-logs",
    tag = "Tasks",
    summary = "作業時間ログ一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    responses(
        (status = 200, description = "ログ一覧", body = [TimeLogResponse]),
        CrudErrors,
    )
)]
pub async fn list_time_logs(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<Json<Vec<TimeLogResponse>>, AppError> {
    auth.require_scope(entity::scopes::Scope::ReadTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    let logs = service::time_tracking::list_time_logs(&state.db, task.id).await?;
    Ok(Json(logs.into_iter().map(Into::into).collect()))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/time-logs",
    tag = "Tasks",
    summary = "手動作業時間ログ追加",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    request_body = CreateTimeLogRequest,
    responses(
        (status = 201, description = "作成されたログ", body = TimeLogResponse),
        CrudErrors,
        InvalidInputError,
    )
)]
pub async fn create_time_log(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
    Valid(Json(payload)): Valid<Json<CreateTimeLogRequest>>,
) -> Result<(StatusCode, Json<TimeLogResponse>), AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    let log =
        service::time_tracking::create_time_log(&state.db, task.id, auth.user_id, payload).await?;
    Ok((StatusCode::CREATED, Json(log.into())))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/{id}/time-logs/{log_id}",
    tag = "Tasks",
    summary = "作業時間ログ編集（自分のログのみ）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
        ("log_id" = Uuid, Path, description = "ログID"),
    ),
    request_body = UpdateTimeLogRequest,
    responses(
        (status = 200, description = "更新後のログ", body = TimeLogResponse),
        CrudErrors,
        InvalidInputError,
    )
)]
pub async fn update_time_log(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id, log_id)): Path<(Uuid, Uuid, String, Uuid)>,
    Valid(Json(payload)): Valid<Json<UpdateTimeLogRequest>>,
) -> Result<Json<TimeLogResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    let log = service::time_tracking::update_time_log(
        &state.db,
        tenant_id,
        task.id,
        log_id,
        auth.user_id,
        payload,
    )
    .await?;
    Ok(Json(log.into()))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}/time-logs/{log_id}",
    tag = "Tasks",
    summary = "作業時間ログ削除（自分 or テナントオーナー・Admin）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
        ("log_id" = Uuid, Path, description = "ログID"),
    ),
    responses(
        (status = 204, description = "削除しました"),
        CrudErrors,
    )
)]
pub async fn delete_time_log(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id, log_id)): Path<(Uuid, Uuid, String, Uuid)>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    service::time_tracking::delete_time_log(&state.db, tenant_id, task.id, log_id, auth.user_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{id}/time-logs/summary",
    tag = "Tasks",
    summary = "作業時間サマリー",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    responses(
        (status = 200, description = "工数サマリー", body = TimeLogSummaryResponse),
        CrudErrors,
    )
)]
pub async fn get_time_summary(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<Json<TimeLogSummaryResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::ReadTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    Ok(Json(
        service::time_tracking::time_summary(&state.db, &task).await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/timer/start",
    tag = "Tasks",
    summary = "タイマー開始",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    responses(
        (status = 201, description = "開始されたタイマー", body = TaskTimerResponse),
        (status = 409, description = "このタスクで自分のタイマーがすでに動いている", body = ServerError),
        CrudErrors,
    )
)]
pub async fn start_timer(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<(StatusCode, Json<TaskTimerResponse>), AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    let timer = service::time_tracking::start_timer(&state.db, task.id, auth.user_id).await?;
    Ok((StatusCode::CREATED, Json(timer.into())))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/timer/stop",
    tag = "Tasks",
    summary = "タイマー停止 → ログ生成",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    responses(
        (status = 200, description = "生成されたログ", body = TimeLogResponse),
        (status = 409, description = "このタスクで自分のタイマーが動いていない", body = ServerError),
        CrudErrors,
    )
)]
pub async fn stop_timer(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<Json<TimeLogResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    let log = service::time_tracking::stop_timer(&state.db, task.id, auth.user_id).await?;
    Ok(Json(log.into()))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{id}/timer/status",
    tag = "Tasks",
    summary = "タイマー状態取得",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    responses(
        (status = 200, description = "タイマー状態", body = TimerStatusResponse),
        CrudErrors,
    )
)]
pub async fn get_timer_status(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<Json<TimerStatusResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::ReadTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    Ok(Json(
        service::time_tracking::timer_status(&state.db, task.id, auth.user_id).await?,
    ))
}
