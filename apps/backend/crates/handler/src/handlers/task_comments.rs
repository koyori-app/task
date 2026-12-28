use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use axum_valid::Valid;
use uuid::Uuid;

use crate::AppState;
use crate::error::AppError;
use crate::extractors::{AuthUser, ReadCredentials};
use crate::handlers::tasks::resolve_task;
use crate::openapi::{BadInputErrors, CrudErrors, InvalidInputError};
use payload::task_comments::*;
use payload::tasks::Visibility;
use service::access::ReadKind;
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
        ListCommentsQuery,
    ),
    responses(
        (status = 200, description = "コメント一覧（続きは X-Next-Cursor）", body = CommentListResponse),
        (status = 400, description = "cursor が不正", body = crate::error::ServerError),
        CrudErrors,
    )
)]
pub async fn list_comments(
    State(state): State<AppState>,
    credentials: ReadCredentials,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
    Query(q): Query<ListCommentsQuery>,
) -> Result<Response, AppError> {
    let read = credentials
        .authorize_read(
            &state,
            tenant_id,
            project_id,
            entity::scopes::Scope::ReadTask,
            ReadKind::Standard,
        )
        .await?;
    let task = service::tasks::resolve_read_task(&state.db, &read, &id).await?;
    let (list, next_cursor) =
        svc::list_comments(&state.db, project_id, task.id, &read, q.cursor.as_deref()).await?;
    let mut response = Json(list).into_response();
    if let Some(cursor) = next_cursor {
        response.headers_mut().insert(
            "x-next-cursor",
            cursor
                .parse()
                .map_err(|_| AppError::Internal(anyhow::anyhow!("invalid cursor")))?,
        );
    }
    Ok(response)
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
    credentials: ReadCredentials,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
    Query(q): Query<ListActivitiesQuery>,
) -> Result<Json<ActivityListResponse>, AppError> {
    let read = credentials
        .authorize_read(
            &state,
            tenant_id,
            project_id,
            entity::scopes::Scope::ReadTask,
            ReadKind::Standard,
        )
        .await?;
    let task = service::tasks::resolve_read_task(&state.db, &read, &id).await?;
    Ok(Json(
        svc::list_activities(&state.db, project_id, task.id, &q, &read).await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/{id}/comments/{cid}/visibility",
    tag = "Tasks",
    summary = "コメントの表示制限を切り替える",
    description = "コメントの投稿者かプロジェクトの Admin 以上が切り替えられる。メンバーのみにすると、公開読み取りのゲストには親の制限と合わせて見えなくなる。",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
        ("cid" = Uuid, Path, description = "コメントID"),
    ),
    request_body = Visibility,
    responses(
        (status = 200, description = "更新後の表示制限", body = Visibility),
        CrudErrors,
    )
)]
pub async fn set_comment_visibility(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: axum::http::HeaderMap,
    client_ip: crate::client_ip::ClientIp,
    Path((tenant_id, project_id, id, cid)): Path<(Uuid, Uuid, String, Uuid)>,
    Json(payload): Json<Visibility>,
) -> Result<Json<Visibility>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    Ok(Json(
        service::public_access::set_visibility(
            &state.db,
            auth.access_subject(),
            tenant_id,
            project_id,
            task.id,
            Some(cid),
            payload,
            crate::handlers::admin_audit::audit_origin(&headers, &client_ip),
        )
        .await?,
    ))
}
