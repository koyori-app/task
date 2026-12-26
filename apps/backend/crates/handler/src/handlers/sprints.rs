use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use axum_valid::Valid;
use uuid::Uuid;

use crate::AppState;
use crate::error::{AppError, ServerError};
use crate::extractors::{AuthUser, ReadCredentials};
use crate::openapi::{BadInputErrors, CrudErrors, InvalidInputError};
use payload::sprints::*;
use payload::tasks::TaskResponse;
use service::access::ReadKind;

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    tag = "Sprints",
    summary = "スプリント一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ListSprintsQuery,
    ),
    responses(
        (status = 200, description = "スプリント一覧", body = [SprintResponse]),
        CrudErrors,
    )
)]
pub async fn list_sprints(
    State(state): State<AppState>,
    credentials: ReadCredentials,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Query(q): Query<ListSprintsQuery>,
) -> Result<Json<Vec<SprintResponse>>, AppError> {
    credentials
        .authorize_read(
            &state,
            tenant_id,
            project_id,
            entity::scopes::Scope::ReadSprint,
            ReadKind::Standard,
        )
        .await?;
    Ok(Json(
        service::sprints::list_sprints(&state.db, project_id, q.status.as_deref())
            .await?
            .into_iter()
            .map(Into::into)
            .collect(),
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/",
    tag = "Sprints",
    summary = "スプリント作成",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body = CreateSprintRequest,
    responses(
        (status = 201, description = "作成されたスプリント", body = SprintResponse),
        CrudErrors,
        BadInputErrors,
    )
)]
pub async fn create_sprint(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<CreateSprintRequest>>,
) -> Result<(StatusCode, Json<SprintResponse>), AppError> {
    auth.require_scope(entity::scopes::Scope::WriteSprint)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let model =
        service::sprints::create_sprint(&state.db, project_id, auth.user_id, payload).await?;
    Ok((StatusCode::CREATED, Json(model.into())))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{id}",
    tag = "Sprints",
    summary = "スプリント取得（バーンダウン含む）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "スプリントID"),
    ),
    responses(
        (status = 200, description = "スプリント詳細", body = SprintDetail),
        CrudErrors,
    )
)]
pub async fn get_sprint(
    State(state): State<AppState>,
    credentials: ReadCredentials,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<Json<SprintDetail>, AppError> {
    let read = credentials
        .authorize_read(
            &state,
            tenant_id,
            project_id,
            entity::scopes::Scope::ReadSprint,
            ReadKind::Standard,
        )
        .await?;
    Ok(Json(
        service::sprints::get_sprint_detail(&state.db, project_id, id, &read).await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/{id}",
    tag = "Sprints",
    summary = "スプリント更新（planning のみ）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "スプリントID"),
    ),
    request_body = UpdateSprintRequest,
    responses(
        (status = 200, description = "更新後のスプリント", body = SprintResponse),
        (status = 409, description = "スプリントが planning でない", body = ServerError),
        CrudErrors,
        BadInputErrors,
    )
)]
pub async fn update_sprint(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<UpdateSprintRequest>>,
) -> Result<Json<SprintResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteSprint)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let updated = service::sprints::update_sprint(&state.db, project_id, id, payload).await?;
    Ok(Json(updated.into()))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}",
    tag = "Sprints",
    summary = "スプリント削除（planning のみ）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "スプリントID"),
    ),
    responses(
        (status = 204, description = "削除しました"),
        (status = 409, description = "スプリントが planning でない", body = ServerError),
        CrudErrors,
    )
)]
pub async fn delete_sprint(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteSprint)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    service::sprints::delete_sprint(&state.db, project_id, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/start",
    tag = "Sprints",
    summary = "スプリント開始",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "スプリントID"),
    ),
    responses(
        (status = 200, description = "開始後のスプリント", body = SprintResponse),
        (status = 409, description = "スプリントが planning でない、または進行中のスプリントがすでにある", body = ServerError),
        CrudErrors,
    )
)]
pub async fn start_sprint(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<Json<SprintResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteSprint)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let updated = service::sprints::start_sprint(&state.db, project_id, id).await?;
    Ok(Json(updated.into()))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/complete",
    tag = "Sprints",
    summary = "スプリント完了",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "スプリントID"),
    ),
    request_body = CompleteSprintRequest,
    responses(
        (status = 200, description = "完了後のスプリント", body = SprintResponse),
        (status = 409, description = "スプリントが進行中（active）でない", body = ServerError),
        CrudErrors,
    )
)]
pub async fn complete_sprint(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, Uuid)>,
    Json(payload): Json<CompleteSprintRequest>,
) -> Result<Json<SprintResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteSprint)?;
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let updated = service::sprints::complete_sprint(&state.db, project_id, id, payload).await?;
    Ok(Json(updated.into()))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/tasks",
    tag = "Sprints",
    summary = "タスクをスプリントに割り当て",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "スプリントID"),
    ),
    request_body = AssignTasksRequest,
    responses(
        (status = 200, description = "割り当て後のタスク一覧", body = [TaskResponse]),
        (status = 409, description = "スプリントが完了済み", body = ServerError),
        CrudErrors,
        InvalidInputError,
    )
)]
pub async fn assign_tasks_to_sprint(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<AssignTasksRequest>>,
) -> Result<Json<Vec<TaskResponse>>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteSprint)?;
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    Ok(Json(
        service::sprints::assign_tasks_to_sprint(&state.db, project_id, id, payload.task_ids)
            .await?,
    ))
}
