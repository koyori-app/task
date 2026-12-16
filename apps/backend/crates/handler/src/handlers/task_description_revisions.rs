//! タスクの説明文の変更履歴（版）。タスクを読める人が読め、版の編集者本人と
//! プロジェクトを管理できる人が消せる。

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use chrono::Utc;
use uuid::Uuid;

use super::admin_audit::audit_origin;
use super::project_members::project_admin_ground;
use super::tasks::resolve_task;
use crate::{
    AppState, client_ip::ClientIp, error::AppError, extractors::AuthUser, openapi::CrudErrors,
};
use entity::scopes::Scope;
use payload::task_description_revisions::*;
use service::task_description_revisions;

#[utoipa::path(
    get,
    path = "/{id}/description-revisions",
    tag = "Tasks",
    summary = "説明の変更履歴の一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID（UUID または連番ID）"),
    ),
    responses(
        (status = 200, description = "版の一覧（新しい順、本文なし）", body = ListTaskDescriptionRevisionsResponse),
        CrudErrors,
    )
)]
pub async fn list_task_description_revisions(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<Json<ListTaskDescriptionRevisionsResponse>, AppError> {
    auth.require_scope(Scope::ReadTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    let rows = task_description_revisions::list(&state.db, task.id).await?;
    let users =
        service::account::user_summaries(&state.db, rows.iter().filter_map(|row| row.editor_id))
            .await?;
    let is_admin = project_admin_ground(&state.db, tenant_id, project_id, auth.user_id)
        .await?
        .is_some();
    let revisions = rows
        .into_iter()
        .enumerate()
        .map(|(index, row)| TaskDescriptionRevisionSummary {
            id: row.id,
            created_at: row.created_at.with_timezone(&Utc),
            editor: row.editor_id.and_then(|id| users.get(&id).cloned()),
            // 先頭は最新の版（現在の説明文と同じ）なので消せない
            can_delete: index > 0 && (is_admin || row.editor_id == Some(auth.user_id)),
        })
        .collect();
    Ok(Json(ListTaskDescriptionRevisionsResponse { revisions }))
}

#[utoipa::path(
    get,
    path = "/{id}/description-revisions/{revision_id}",
    tag = "Tasks",
    summary = "説明の版を取得",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID（UUID または連番ID）"),
        ("revision_id" = Uuid, Path, description = "版のID"),
    ),
    responses(
        (status = 200, description = "版（本文つき）", body = TaskDescriptionRevisionResponse),
        CrudErrors,
    )
)]
pub async fn get_task_description_revision(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id, revision_id)): Path<(Uuid, Uuid, String, Uuid)>,
) -> Result<Json<TaskDescriptionRevisionResponse>, AppError> {
    auth.require_scope(Scope::ReadTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    let row = task_description_revisions::get(&state.db, task.id, revision_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let users = service::account::user_summaries(&state.db, row.editor_id).await?;
    Ok(Json(TaskDescriptionRevisionResponse {
        id: row.id,
        created_at: row.created_at.with_timezone(&Utc),
        editor: row.editor_id.and_then(|id| users.get(&id).cloned()),
        body: row.body,
    }))
}

#[utoipa::path(
    delete,
    path = "/{id}/description-revisions/{revision_id}",
    tag = "Tasks",
    summary = "説明の版を履歴から削除",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID（UUID または連番ID）"),
        ("revision_id" = Uuid, Path, description = "版のID"),
    ),
    responses(
        (status = 204, description = "削除しました"),
        (
            status = 409,
            description = "最新の版（現在の説明と同じ）は削除できない",
            body = crate::error::ServerError
        ),
        CrudErrors,
    )
)]
pub async fn delete_task_description_revision(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    client_ip: ClientIp,
    Path((tenant_id, project_id, id, revision_id)): Path<(Uuid, Uuid, String, Uuid)>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    task_description_revisions::delete_revision(
        &state.db,
        tenant_id,
        project_id,
        task.id,
        revision_id,
        auth.user_id,
        audit_origin(&headers, &client_ip),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
