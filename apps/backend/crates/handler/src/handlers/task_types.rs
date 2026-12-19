use crate::AppState;
use crate::error::{AppError, ServerError};
use crate::extractors::ProjectAccess;
use crate::openapi::{BadInputErrors, CrudErrors, InvalidInputError};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use axum_valid::Valid;
use payload::task_types::*;
use sea_orm::prelude::Uuid;

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    tag = "Task Types",
    summary = "プロジェクトのタスク種別一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    responses(
        (status = 200, description = "並び順（position の昇順）のタスク種別一覧", body = [TaskTypeResponse]),
        CrudErrors,
    )
)]
pub async fn list_task_types(
    State(state): State<AppState>,
    access: ProjectAccess,
) -> Result<Json<Vec<TaskTypeResponse>>, AppError> {
    access.auth.require_scope(entity::scopes::Scope::ReadTask)?;
    let list = service::task_types::list_task_types(&state.db, access.project_id()).await?;
    Ok(Json(list.into_iter().map(Into::into).collect()))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/",
    tag = "Task Types",
    summary = "タスク種別作成",
    description = "並び順は末尾に付く。同じプロジェクトに同名の種別があると 409",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body = CreateTaskTypeRequest,
    responses(
        (status = 201, description = "作成されたタスク種別", body = TaskTypeResponse),
        (status = 409, description = "同じ名前のタスク種別がプロジェクトにすでにある（一意制約の違反）", body = ServerError),
        CrudErrors,
        BadInputErrors,
    )
)]
pub async fn create_task_type(
    State(state): State<AppState>,
    access: ProjectAccess,
    Valid(Json(payload)): Valid<Json<CreateTaskTypeRequest>>,
) -> Result<(StatusCode, Json<TaskTypeResponse>), AppError> {
    access
        .auth
        .require_scope(entity::scopes::Scope::WriteTask)?;
    let created =
        service::task_types::create_task_type(&state.db, access.project_id(), payload).await?;
    Ok((StatusCode::CREATED, Json(created.into())))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/{id}",
    tag = "Task Types",
    summary = "タスク種別更新",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "タスク種別ID"),
    ),
    request_body = UpdateTaskTypeRequest,
    responses(
        (status = 200, description = "更新後のタスク種別", body = TaskTypeResponse),
        (status = 409, description = "変更後の名前のタスク種別がプロジェクトにすでにある（一意制約の違反）", body = ServerError),
        CrudErrors,
        InvalidInputError,
    )
)]
pub async fn update_task_type(
    State(state): State<AppState>,
    access: ProjectAccess,
    Path((_, _, id)): Path<(Uuid, Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<UpdateTaskTypeRequest>>,
) -> Result<Json<TaskTypeResponse>, AppError> {
    access
        .auth
        .require_scope(entity::scopes::Scope::WriteTask)?;
    let updated =
        service::task_types::update_task_type(&state.db, access.project_id(), id, payload).await?;
    Ok(Json(updated.into()))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/reorder",
    tag = "Task Types",
    summary = "タスク種別の並び順一括更新",
    description = "プロジェクトの全種別の ID を、並べたい順に過不足なく渡す。足りない・余る・重複する・別プロジェクトの ID が混ざると 400",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body = ReorderTaskTypesRequest,
    responses(
        (status = 200, description = "並び替え後のタスク種別一覧", body = [TaskTypeResponse]),
        CrudErrors,
    )
)]
pub async fn reorder_task_types(
    State(state): State<AppState>,
    access: ProjectAccess,
    Json(payload): Json<ReorderTaskTypesRequest>,
) -> Result<Json<Vec<TaskTypeResponse>>, AppError> {
    access
        .auth
        .require_scope(entity::scopes::Scope::WriteTask)?;
    let list =
        service::task_types::reorder_task_types(&state.db, access.project_id(), payload).await?;
    Ok(Json(list.into_iter().map(Into::into).collect()))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}",
    tag = "Task Types",
    summary = "タスク種別削除",
    description = "付いていたタスクは残り、種別が未設定に戻る",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "タスク種別ID"),
    ),
    responses(
        (status = 204, description = "削除しました"),
        CrudErrors,
    )
)]
pub async fn delete_task_type(
    State(state): State<AppState>,
    access: ProjectAccess,
    Path((_, _, id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    access
        .auth
        .require_scope(entity::scopes::Scope::WriteTask)?;
    service::task_types::delete_task_type(&state.db, access.project_id(), id).await?;
    Ok(StatusCode::NO_CONTENT)
}
