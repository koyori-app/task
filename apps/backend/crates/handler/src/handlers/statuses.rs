use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use axum_valid::Valid;
use uuid::Uuid;

use crate::AppState;
use crate::error::{AppError, ServerError};
use crate::extractors::{AuthUser, ReadCredentials};
use crate::openapi::{BadInputErrors, CrudErrors};
use payload::statuses::*;
use service::access::ReadKind;

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    tag = "Statuses",
    summary = "カスタムステータス一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    responses(
        (status = 200, description = "ステータス一覧（position 順）", body = [ProjectStatusResponse]),
        CrudErrors,
    )
)]
pub async fn list_statuses(
    State(state): State<AppState>,
    credentials: ReadCredentials,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Vec<ProjectStatusResponse>>, AppError> {
    credentials
        .authorize_read(
            &state,
            tenant_id,
            project_id,
            entity::scopes::Scope::ReadTask,
            ReadKind::Standard,
        )
        .await?;
    let (project, statuses) = service::statuses::list_statuses(&state.db, project_id).await?;
    Ok(Json(
        statuses
            .into_iter()
            .map(|status| ProjectStatusResponse::from_parts(status, &project))
            .collect(),
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/",
    tag = "Statuses",
    summary = "カスタムステータス作成",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body = CreateStatusRequest,
    responses(
        (status = 201, description = "作成されたステータス", body = ProjectStatusResponse),
        (status = 409, description = "同じ名前のステータスがプロジェクトにすでにある（一意制約の違反）", body = ServerError),
        CrudErrors,
        BadInputErrors,
    )
)]
pub async fn create_status(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<CreateStatusRequest>>,
) -> Result<(StatusCode, Json<ProjectStatusResponse>), AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let (status, project) =
        service::statuses::create_status(&state.db, project_id, payload).await?;
    Ok((
        StatusCode::CREATED,
        Json(ProjectStatusResponse::from_parts(status, &project)),
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/{id}",
    tag = "Statuses",
    summary = "カスタムステータス更新",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "ステータスID"),
    ),
    request_body = UpdateStatusRequest,
    responses(
        (status = 200, description = "更新後のステータス", body = ProjectStatusResponse),
        (status = 409, description = "変更後の名前のステータスがプロジェクトにすでにある（一意制約の違反）", body = ServerError),
        CrudErrors,
        BadInputErrors,
    )
)]
pub async fn update_status(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<UpdateStatusRequest>>,
) -> Result<Json<ProjectStatusResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let (updated, project, push_task_ids) =
        service::statuses::update_status(&state.db, project_id, id, payload).await?;
    enqueue_pushes(&state, push_task_ids).await;
    Ok(Json(ProjectStatusResponse::from_parts(updated, &project)))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/reorder",
    tag = "Statuses",
    summary = "ステータス並び順一括更新",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body = ReorderRequest,
    responses(
        (status = 200, description = "並び替え後のステータス一覧", body = [ProjectStatusResponse]),
        CrudErrors,
    )
)]
pub async fn reorder_statuses(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Json(payload): Json<ReorderRequest>,
) -> Result<Json<Vec<ProjectStatusResponse>>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let (project, updated) =
        service::statuses::reorder_statuses(&state.db, project_id, payload).await?;
    Ok(Json(
        updated
            .into_iter()
            .map(|status| ProjectStatusResponse::from_parts(status, &project))
            .collect(),
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}",
    tag = "Statuses",
    summary = "カスタムステータス削除",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "ステータスID"),
        ("migrate_to_status_id" = Option<Uuid>, Query, description = "移行先ステータスID（タスクが存在する場合は必須）"),
    ),
    responses(
        (status = 204, description = "削除しました"),
        CrudErrors,
    )
)]
pub async fn delete_status(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, Uuid)>,
    axum::extract::Query(q): axum::extract::Query<DeleteStatusQuery>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let push_task_ids =
        service::statuses::delete_status(&state.db, project_id, id, q.migrate_to_status_id).await?;
    enqueue_pushes(&state, push_task_ids).await;
    Ok(StatusCode::NO_CONTENT)
}

/// 完了が変わったタスクの書き戻しのジョブを、確定の後にまとめて積む（失敗はスイープに任せる）
async fn enqueue_pushes(state: &AppState, task_ids: Vec<Uuid>) {
    job::github_issue_sync::enqueue_pushes_best_effort(
        &state.github_issue_sync_storage,
        &state.settings,
        task_ids,
    )
    .await;
}
