//! 未認証でも引ける表示用 ID の逆引き（`/v1/public/...`）。
//!
//! 既存の認証必須の逆引き（`tasks::get_task_by_display_ids`）とは別の口で、認証成功時も
//! 公開が有効でなければ 404 にする。成功時は有効な追加設定を応答ヘッダーで返す。

use axum::{
    Json,
    extract::{Path, State},
    http::HeaderValue,
    response::{IntoResponse, Response},
};

use crate::AppState;
use crate::error::{AppError, ServerError};
use crate::extractors::ReadCredentials;
use crate::openapi::CrudErrors;
use entity::scopes::Scope;
use payload::projects::ProjectResponse;
use payload::tasks::TaskByDisplayIdsResponse;
use service::access::{ProjectRead, ReadKind};

fn with_public_options(mut response: Response, read: &ProjectRead) -> Response {
    let options = read.public_options();
    let attachments = options.is_some_and(|o| o.attachments);
    let reviews = options.is_some_and(|o| o.reviews);
    response.headers_mut().insert(
        "x-public-attachments",
        HeaderValue::from_static(if attachments { "true" } else { "false" }),
    );
    response.headers_mut().insert(
        "x-public-reviews",
        HeaderValue::from_static(if reviews { "true" } else { "false" }),
    );
    response
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{display_id}/projects/{key}",
    operation_id = "get_public_project",
    tag = "Public",
    summary = "表示用 ID で公開プロジェクトを取得",
    description = "テナントの表示用 ID とプロジェクトのキーから公開プロジェクトを返す。公開が無効なら 404。認証済みなら read:tenant と read:project が要る。",
    params(
        ("display_id" = String, Path, description = "テナントの表示用 ID"),
        ("key" = String, Path, description = "プロジェクトのキー"),
    ),
    responses(
        (status = 200, description = "公開プロジェクト", body = ProjectResponse),
        (status = 401, description = "認証に失敗しました", body = ServerError),
        (status = 404, description = "見つからないか公開されていません", body = ServerError),
        CrudErrors,
    )
)]
pub async fn get_public_project(
    State(state): State<AppState>,
    credentials: ReadCredentials,
    Path((display_id, key)): Path<(String, String)>,
) -> Result<Response, AppError> {
    let scopes = [Scope::ReadTenant, Scope::ReadProject];
    credentials
        .check_read_preconditions(&state, &scopes)
        .await?;
    let (tenant_id, project_id) =
        service::tasks::find_public_project_by_display_ids(&state.db, &display_id, &key).await?;
    let read = credentials
        .authorize_read_scopes_prechecked(&state, tenant_id, project_id, &scopes, ReadKind::Lookup)
        .await?;
    let project = service::projects::find_project(&state.db, tenant_id, project_id).await?;
    let response = service::project_responses::build_project_response(&state.db, project).await?;
    Ok(with_public_options(Json(response).into_response(), &read))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{display_id}/tasks/{task_ref}",
    operation_id = "get_public_task",
    tag = "Public",
    summary = "表示用 ID で公開タスクを取得",
    description = "テナントの表示用 ID と `KEY-N` から公開タスクを返す。公開が無効、表示制限付き、UUID の指定は 404。認証済みなら read:tenant・read:project・read:task が要る。",
    params(
        ("display_id" = String, Path, description = "テナントの表示用 ID"),
        ("task_ref" = String, Path, description = "タスク参照（KEY-N）"),
    ),
    responses(
        (status = 200, description = "公開タスク", body = TaskByDisplayIdsResponse),
        (status = 401, description = "認証に失敗しました", body = ServerError),
        (status = 404, description = "見つからないか公開されていません", body = ServerError),
        CrudErrors,
    )
)]
pub async fn get_public_task(
    State(state): State<AppState>,
    credentials: ReadCredentials,
    Path((display_id, task_ref)): Path<(String, String)>,
) -> Result<Response, AppError> {
    let scopes = [Scope::ReadTenant, Scope::ReadProject, Scope::ReadTask];
    credentials
        .check_read_preconditions(&state, &scopes)
        .await?;
    let (key, _) = split_display_task_ref(&task_ref)?;
    let (tenant_id, project_id) =
        service::tasks::find_public_project_by_display_ids(&state.db, &display_id, key).await?;
    let read = credentials
        .authorize_read_scopes_prechecked(&state, tenant_id, project_id, &scopes, ReadKind::Lookup)
        .await?;
    let task =
        service::tasks::resolve_public_task_by_key(&state.db, project_id, key, &task_ref).await?;
    let detail = service::task_responses::build_task_detail_response_read(
        &state.db, project_id, task, &read,
    )
    .await?;
    let body = TaskByDisplayIdsResponse {
        tenant_id,
        task: detail,
    };
    Ok(with_public_options(Json(body).into_response(), &read))
}

/// タスク参照からプロジェクトキーを取る。最後のハイフンで分け、連番の形を先に確かめる。
fn split_display_task_ref(task_ref: &str) -> Result<(&str, i32), AppError> {
    let Some((key, num)) = task_ref.rsplit_once('-') else {
        return Err(AppError::NotFound);
    };
    if key.is_empty() || num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AppError::NotFound);
    }
    let seq: i32 = num.parse().map_err(|_| AppError::NotFound)?;
    if seq <= 0 {
        return Err(AppError::NotFound);
    }
    Ok((key, seq))
}
