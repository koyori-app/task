use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use axum_valid::Valid;
use sea_orm::prelude::Uuid;

use crate::AppState;
use crate::error::AppError;
use crate::extractors::AuthUser;
use crate::handlers::tasks::resolve_task;
use crate::openapi::{BadInputErrors, CrudErrors, InvalidInputError};
use payload::task_comments::*;
use service::task_comments as svc;

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{id}/comments",
    tag = "Tasks",
    summary = "コメント一覧（スレッド構造）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    responses(
        (status = 200, description = "コメント一覧", body = CommentListResponse),
        CrudErrors,
    )
)]
pub async fn list_comments(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<Json<CommentListResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::ReadTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    Ok(Json(
        svc::list_comments(&state.db, project_id, task.id, auth.user_id).await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/comments",
    tag = "Tasks",
    summary = "コメント投稿",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    request_body = CreateCommentRequest,
    responses(
        (status = 201, description = "作成されたコメント", body = TaskCommentResponse),
        CrudErrors,
        BadInputErrors,
    )
)]
pub async fn create_comment(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
    Valid(Json(payload)): Valid<Json<CreateCommentRequest>>,
) -> Result<(StatusCode, Json<TaskCommentResponse>), AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    let response = svc::create_comment(&state.db, project_id, &task, auth.user_id, payload).await?;
    Ok((StatusCode::CREATED, Json(response)))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/{id}/comments/{cid}",
    tag = "Tasks",
    summary = "コメント編集（投稿者本人のみ）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
        ("cid" = Uuid, Path, description = "コメントID"),
    ),
    request_body = UpdateCommentRequest,
    responses(
        (status = 200, description = "更新後のコメント", body = TaskCommentResponse),
        CrudErrors,
        InvalidInputError,
    )
)]
pub async fn update_comment(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id, cid)): Path<(Uuid, Uuid, String, Uuid)>,
    Valid(Json(payload)): Valid<Json<UpdateCommentRequest>>,
) -> Result<Json<TaskCommentResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    Ok(Json(
        svc::update_comment(&state.db, project_id, task.id, cid, auth.user_id, payload).await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}/comments/{cid}",
    tag = "Tasks",
    summary = "コメント削除（ソフト、投稿者 or テナントオーナー・Admin）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
        ("cid" = Uuid, Path, description = "コメントID"),
    ),
    responses(
        (status = 204, description = "削除しました"),
        CrudErrors,
    )
)]
pub async fn delete_comment(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id, cid)): Path<(Uuid, Uuid, String, Uuid)>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    svc::delete_comment(&state.db, tenant_id, project_id, task.id, cid, auth.user_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{id}/activities",
    tag = "Tasks",
    summary = "アクティビティ一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
        ListActivitiesQuery,
    ),
    responses(
        (status = 200, description = "アクティビティ一覧", body = ActivityListResponse),
        CrudErrors,
    )
)]
pub async fn list_activities(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
    Query(q): Query<ListActivitiesQuery>,
) -> Result<Json<ActivityListResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::ReadTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    Ok(Json(svc::list_activities(&state.db, task.id, &q).await?))
}
