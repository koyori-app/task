//! 全文検索・バルク操作・保存済みビュー・ファイル添付。

use crate::AppState;
use crate::error::{AppError, ServerError};
use crate::extractors::{AuthUser, ReadCredentials};
use crate::handlers::tasks::resolve_task;
use crate::openapi::{BadInputErrors, CrudErrors, InvalidInputError};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use axum_valid::Valid;
use payload::task_extensions::*;
use service::access::ReadKind;
use std::collections::HashSet;
use uuid::Uuid;

const BULK_MAX_TASKS: usize = 100;

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/search",
    tag = "Tasks",
    summary = "タスク全文検索",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        SearchTasksQuery,
    ),
    responses(
        (status = 200, description = "検索結果", body = SearchTasksResponse),
        CrudErrors,
    )
)]
pub async fn search_tasks(
    State(state): State<AppState>,
    credentials: ReadCredentials,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Query(q): Query<SearchTasksQuery>,
) -> Result<Json<SearchTasksResponse>, AppError> {
    let read = credentials
        .authorize_read(
            &state,
            tenant_id,
            project_id,
            entity::scopes::Scope::ReadTask,
            ReadKind::Standard,
        )
        .await?;

    let query = service::task_search::normalize_query(&q.q)?;
    if q.offset > 10_000 {
        return Err(AppError::BadRequest);
    }

    Ok(Json(
        service::task_search::search(
            &state.db,
            project_id,
            query,
            q.limit.min(100),
            q.offset,
            &read,
        )
        .await?,
    ))
}

// CreateTaskRequest の title と同じ上限。長い入力の trigram 比較コストも抑える
fn normalize_similar_title(raw: &str) -> Result<&str, AppError> {
    let title = raw.trim();
    // NUL は Postgres の text に束縛できず、DB のエラー（500）になる
    if title.is_empty() || title.chars().count() > 255 || title.contains('\0') {
        return Err(AppError::BadRequest);
    }
    Ok(title)
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/similar",
    tag = "Tasks",
    summary = "類似タスク候補",
    description = "同一プロジェクト内で title が似ているタスクを類似度の高い順に返す。",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        SimilarTasksQuery,
    ),
    responses(
        (status = 200, description = "類似タスク候補", body = SimilarTasksResponse),
        CrudErrors,
    )
)]
pub async fn similar_tasks(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Query(q): Query<SimilarTasksQuery>,
) -> Result<Json<SimilarTasksResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::ReadTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;

    let title = normalize_similar_title(&q.title)?;

    Ok(Json(
        service::task_search::similar(
            &state.db,
            project_id,
            title,
            q.exclude_task_id,
            q.limit.min(20),
        )
        .await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/bulk",
    tag = "Tasks",
    summary = "タスク一括更新",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body = BulkUpdateRequest,
    responses(
        (status = 200, description = "一括更新結果", body = BulkUpdateResponse),
        CrudErrors,
        BadInputErrors,
    )
)]
pub async fn bulk_update_tasks(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<BulkUpdateRequest>>,
) -> Result<Json<BulkUpdateResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;

    if payload.task_ids.len() > BULK_MAX_TASKS {
        return Err(AppError::BadRequest);
    }
    if let (Some(add), Some(remove)) = (
        &payload.update.add_label_ids,
        &payload.update.remove_label_ids,
    ) {
        let remove: HashSet<&Uuid> = remove.iter().collect();
        if add.iter().any(|id| remove.contains(id)) {
            return Err(AppError::BadRequest);
        }
    }

    let mut unique_ids = payload.task_ids.clone();
    unique_ids.sort();
    unique_ids.dedup();

    let mut updated = 0u32;
    let mut failed = Vec::new();
    let mut push_task_ids = Vec::new();

    for task_id in unique_ids {
        match service::task_update::bulk_update_one(
            &state.db,
            tenant_id,
            project_id,
            task_id,
            auth.user_id,
            &payload.update,
        )
        .await
        {
            Ok(linked) => {
                if linked {
                    push_task_ids.push(task_id);
                }
                updated += 1
            }
            Err(e) => failed.push(BulkFailure {
                task_id,
                reason: service::tasks::bulk_error_reason(&e),
            }),
        }
    }
    // 1 件ずつ積むと件数ぶん DB を往復して応答が延びるので、最後にまとめて積む
    job::github_issue_sync::enqueue_pushes_best_effort(
        &state.github_issue_sync_storage,
        &state.settings,
        push_task_ids,
    )
    .await;

    Ok(Json(BulkUpdateResponse { updated, failed }))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    tag = "TaskViews",
    summary = "保存済みビュー一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    responses(
        (status = 200, description = "ビュー一覧", body = TaskViewListResponse),
        CrudErrors,
    )
)]
pub async fn list_task_views(
    State(state): State<AppState>,
    credentials: ReadCredentials,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<TaskViewListResponse>, AppError> {
    let read = credentials
        .authorize_read(
            &state,
            tenant_id,
            project_id,
            entity::scopes::Scope::ReadTask,
            ReadKind::Standard,
        )
        .await?;

    let views = service::task_views::list(&state.db, project_id, &read).await?;

    Ok(Json(TaskViewListResponse {
        views: views.into_iter().map(Into::into).collect(),
    }))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/",
    tag = "TaskViews",
    summary = "保存済みビュー作成",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body = CreateTaskViewRequest,
    responses(
        (status = 201, description = "作成されたビュー", body = ProjectTaskViewResponse),
        CrudErrors,
        InvalidInputError,
    )
)]
pub async fn create_task_view(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<CreateTaskViewRequest>>,
) -> Result<(StatusCode, Json<ProjectTaskViewResponse>), AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;

    let model = service::task_views::create(&state.db, project_id, auth.user_id, payload).await?;

    Ok((StatusCode::CREATED, Json(model.into())))
}

#[axum::debug_handler]
#[utoipa::path(
    patch,
    path = "/{view_id}",
    tag = "TaskViews",
    summary = "保存済みビュー更新",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("view_id" = Uuid, Path, description = "ビューID"),
    ),
    request_body = UpdateTaskViewRequest,
    responses(
        (status = 200, description = "更新されたビュー", body = ProjectTaskViewResponse),
        CrudErrors,
        InvalidInputError,
    )
)]
pub async fn update_task_view(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, view_id)): Path<(Uuid, Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<UpdateTaskViewRequest>>,
) -> Result<Json<ProjectTaskViewResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;

    let updated = service::task_views::update(
        &state.db,
        tenant_id,
        project_id,
        view_id,
        auth.user_id,
        payload,
    )
    .await?;
    Ok(Json(updated.into()))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{view_id}",
    tag = "TaskViews",
    summary = "保存済みビュー削除",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("view_id" = Uuid, Path, description = "ビューID"),
    ),
    responses(
        (status = 204, description = "削除成功"),
        CrudErrors,
    )
)]
pub async fn delete_task_view(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, view_id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;

    service::task_views::delete(&state.db, tenant_id, project_id, view_id, auth.user_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{id}/attachments",
    tag = "Tasks",
    summary = "タスク添付ファイル一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID（UUID または連番ID）"),
    ),
    responses(
        (status = 200, description = "添付ファイル一覧", body = TaskAttachmentListResponse),
        CrudErrors,
    )
)]
pub async fn list_task_attachments(
    State(state): State<AppState>,
    credentials: ReadCredentials,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<Json<TaskAttachmentListResponse>, AppError> {
    let read = credentials
        .authorize_read(
            &state,
            tenant_id,
            project_id,
            entity::scopes::Scope::ReadTask,
            ReadKind::Attachments,
        )
        .await?;
    let task = service::tasks::resolve_read_task(&state.db, &read, &id).await?;

    let attachments =
        service::task_attachments::list_public_for_task(&state.db, &read, task.id).await?;

    Ok(Json(TaskAttachmentListResponse { attachments }))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/attachments",
    tag = "Tasks",
    summary = "タスクにファイルを添付",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID（UUID または連番ID）"),
    ),
    request_body = AttachFileRequest,
    responses(
        (status = 201, description = "添付完了", body = TaskAttachmentResponse),
        (
            status = 200,
            description = "本文から付いていた添付（`source = body`）を手動へ昇格した",
            body = TaskAttachmentResponse
        ),
        (status = 409, description = "すでに手動で添付済み、または本文の保存と競合した", body = ServerError),
        CrudErrors,
    )
)]
pub async fn attach_task_file(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
    Valid(Json(payload)): Valid<Json<AttachFileRequest>>,
) -> Result<(StatusCode, Json<TaskAttachmentResponse>), AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;

    let (created, model, file) = service::task_attachments::attach(
        &state.db,
        tenant_id,
        project_id,
        task.id,
        auth.user_id,
        payload.drive_file_id,
    )
    .await?;
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };

    Ok((
        status,
        Json(TaskAttachmentResponse::from_parts(model, file)),
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}/attachments/{attachment_id}",
    tag = "Tasks",
    summary = "タスク添付を解除",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID（UUID または連番ID）"),
        ("attachment_id" = Uuid, Path, description = "添付ID"),
    ),
    responses(
        (status = 204, description = "解除成功"),
        (
            status = 409,
            description = "本文から抽出した参照（`source = body`）は本文を編集して外す",
            body = ServerError
        ),
        CrudErrors,
    )
)]
pub async fn detach_task_file(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id, attachment_id)): Path<(Uuid, Uuid, String, Uuid)>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;

    service::task_attachments::detach(&state.db, tenant_id, task.id, attachment_id, auth.user_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_similar_title_trims_and_limits_by_char_count() {
        assert!(matches!(
            normalize_similar_title(" \t\n　"),
            Err(AppError::BadRequest)
        ));
        assert!(matches!(
            normalize_similar_title("  ログイン画面  "),
            Ok("ログイン画面")
        ));
        // 上限はバイト数ではなく文字数
        let max = "あ".repeat(255);
        assert!(matches!(normalize_similar_title(&max), Ok(t) if t == max));
        assert!(matches!(
            normalize_similar_title(&"あ".repeat(256)),
            Err(AppError::BadRequest)
        ));
        assert!(matches!(
            normalize_similar_title("a\0b"),
            Err(AppError::BadRequest)
        ));
    }
}

#[axum::debug_handler]
#[utoipa::path(get, path = "/facets", tag = "Tasks", summary = "条件式の候補件数", params(("tenant_id" = Uuid, Path), ("project_id" = Uuid, Path)), responses((status = 200, body = payload::task_query::TaskFacetsResponse, description = "条件式の候補件数"), CrudErrors))]
pub async fn list_task_facets(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<payload::task_query::TaskFacetsResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::ReadTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    Ok(Json(
        service::task_query::facets::facets(&state.db, project_id).await?,
    ))
}
