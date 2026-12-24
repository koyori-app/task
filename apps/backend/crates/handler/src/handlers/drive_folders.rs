//! Drive folder CRUD, sharing, and public link handlers.

use crate::AppState;
use crate::client_ip::ClientIp;
use crate::error::{AppError, ServerError};
use crate::extractors::AuthUser;
use crate::openapi::{DriveFolderErrors, DriveFolderUpdateErrors, PublicShareErrors};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use axum_valid::Valid;
use entity::scopes::Scope;
use payload::drive_files::DriveFileResponse;
use payload::drive_folder_shares::DriveFolderShareResponse;
use payload::drive_folders::*;
use service::drive::try_acquire_public_share_request;
use service::drive_folders;
use uuid::Uuid;

// --- Folder CRUD ---

#[utoipa::path(
    get,
    path = "/",
    tag = "Drive Folders",
    summary = "ドライブフォルダ一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ListFoldersQuery,
    ),
    responses(
        (status = 200, description = "フォルダ一覧", body = [DriveFolderResponse]),
        DriveFolderErrors,
    ),
    security(("bearerAuth" = []))
)]
pub async fn list_folders(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(tenant_id): Path<Uuid>,
    Query(query): Query<ListFoldersQuery>,
) -> Result<Json<Vec<DriveFolderResponse>>, AppError> {
    auth.require_scope(Scope::ReadDrive)?;
    if query.root_only && query.parent_id.is_some() {
        return Err(AppError::BadRequest);
    }
    auth.ensure_tenant_access(&state, tenant_id, query.project_id)
        .await?;

    let folders = drive_folders::list(&state.db, tenant_id, &query).await?;
    Ok(Json(folders.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/",
    tag = "Drive Folders",
    summary = "ドライブフォルダ作成",
    params(("tenant_id" = Uuid, Path, description = "テナントID")),
    request_body = CreateFolderRequest,
    responses(
        (status = 201, description = "作成されたフォルダ", body = DriveFolderResponse),
        DriveFolderErrors,
        crate::openapi::BadInputErrors,
    ),
    security(("bearerAuth" = []))
)]
pub async fn create_folder(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(tenant_id): Path<Uuid>,
    Valid(Json(payload)): Valid<Json<CreateFolderRequest>>,
) -> Result<(StatusCode, Json<DriveFolderResponse>), AppError> {
    auth.require_scope(Scope::WriteDrive)?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;
    let model = drive_folders::create(&state.db, tenant_id, auth.user_id, payload).await?;
    Ok((StatusCode::CREATED, Json(model.into())))
}

#[utoipa::path(
    patch,
    path = "/{folder_id}",
    tag = "Drive Folders",
    summary = "ドライブフォルダ更新（名前変更・移動）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("folder_id" = Uuid, Path, description = "フォルダID"),
    ),
    request_body = UpdateFolderRequest,
    responses(
        (status = 200, description = "更新されたフォルダ", body = DriveFolderResponse),
        DriveFolderUpdateErrors,
    ),
    security(("bearerAuth" = []))
)]
pub async fn update_folder(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, folder_id)): Path<(Uuid, Uuid)>,
    Json(payload): Json<UpdateFolderRequest>,
) -> Result<Json<DriveFolderResponse>, AppError> {
    auth.require_scope(Scope::WriteDrive)?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;
    let folder =
        drive_folders::update(&state.db, tenant_id, folder_id, auth.user_id, payload).await?;
    Ok(Json(folder.into()))
}

#[utoipa::path(
    delete,
    path = "/{folder_id}",
    tag = "Drive Folders",
    summary = "ドライブフォルダ削除",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("folder_id" = Uuid, Path, description = "フォルダID"),
    ),
    responses(
        (status = 204, description = "削除成功"),
        DriveFolderErrors,
    ),
    security(("bearerAuth" = []))
)]
pub async fn delete_folder(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, folder_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(Scope::WriteDrive)?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;
    drive_folders::delete(&state.db, tenant_id, folder_id, auth.user_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// --- Share APIs (authenticated) ---

#[utoipa::path(
    get,
    path = "/{folder_id}/shares",
    tag = "Drive Shares",
    summary = "フォルダ共有一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("folder_id" = Uuid, Path, description = "フォルダID"),
    ),
    responses(
        (status = 200, description = "共有一覧", body = [DriveFolderShareResponse]),
        DriveFolderErrors,
    ),
    security(("bearerAuth" = []))
)]
pub async fn list_shares(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, folder_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Vec<DriveFolderShareResponse>>, AppError> {
    auth.require_scope(Scope::ReadDrive)?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;
    let shares = drive_folders::list_shares(&state.db, tenant_id, folder_id, auth.user_id).await?;
    Ok(Json(shares.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/{folder_id}/shares",
    tag = "Drive Shares",
    summary = "フォルダ共有作成",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("folder_id" = Uuid, Path, description = "フォルダID"),
    ),
    request_body = CreateShareRequest,
    responses(
        (status = 201, description = "作成された共有", body = DriveFolderShareResponse),
        DriveFolderErrors,
    ),
    security(("bearerAuth" = []))
)]
pub async fn create_share(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, folder_id)): Path<(Uuid, Uuid)>,
    Json(payload): Json<CreateShareRequest>,
) -> Result<(StatusCode, Json<DriveFolderShareResponse>), AppError> {
    auth.require_scope(Scope::WriteDrive)?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;
    let model =
        drive_folders::create_share(&state.db, tenant_id, folder_id, auth.user_id, payload).await?;
    Ok((StatusCode::CREATED, Json(model.into())))
}

#[utoipa::path(
    delete,
    path = "/{folder_id}/shares/{share_id}",
    tag = "Drive Shares",
    summary = "フォルダ共有取り消し",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("folder_id" = Uuid, Path, description = "フォルダID"),
        ("share_id" = Uuid, Path, description = "共有ID"),
    ),
    responses(
        (status = 204, description = "削除成功"),
        DriveFolderErrors,
    ),
    security(("bearerAuth" = []))
)]
pub async fn delete_share(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, folder_id, share_id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(Scope::WriteDrive)?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;
    drive_folders::delete_share(&state.db, tenant_id, folder_id, share_id, auth.user_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// --- Public link APIs (no auth) ---
//
// path は routes 側の `.nest("/drive", ...)` 位置からの相対で書く。ここに
// `/v1/drive/...` と絶対で書くと二重連結され、`/v1/drive/v1/drive/share/{token}`
// として登録される（OpenAPI も同じ URL になり、仕様の口では 404 になる）。
// 同じ nest に載る drive_files::get_file_content が `/files/{id}/content` と
// 相対で書いているのが正しい形。

#[utoipa::path(
    get,
    path = "/share/{token}",
    tag = "Drive Shares",
    summary = "公開リンクでフォルダメタデータ取得（認証不要）",
    params(("token" = String, Path, description = "共有トークン")),
    responses(
        (status = 200, description = "フォルダメタデータ", body = PublicFolderResponse),
        (
            status = 429,
            description = "同じ接続元から同じ共有トークンへのリクエストが多すぎます（60 秒 120 回）",
            body = ServerError,
            headers(("Retry-After" = u64, description = "再試行できるまでの秒数"))
        ),
        PublicShareErrors,
    )
)]
pub async fn get_public_share_folder(
    State(state): State<AppState>,
    Path(token): Path<String>,
    client_ip: ClientIp,
) -> Result<Json<PublicFolderResponse>, AppError> {
    try_acquire_public_share_request(&state.redis_client, &client_ip.rate_limit_key(), &token)
        .await?;
    Ok(Json(drive_folders::public_folder(&state.db, &token).await?))
}

#[utoipa::path(
    get,
    path = "/share/{token}/files",
    tag = "Drive Shares",
    summary = "公開リンク経由でファイル一覧取得（認証不要）",
    params(("token" = String, Path, description = "共有トークン")),
    responses(
        (status = 200, description = "ファイル一覧", body = [DriveFileResponse]),
        (
            status = 429,
            description = "同じ接続元から同じ共有トークンへのリクエストが多すぎます（60 秒 120 回）",
            body = ServerError,
            headers(("Retry-After" = u64, description = "再試行できるまでの秒数"))
        ),
        PublicShareErrors,
    )
)]
pub async fn list_public_share_files(
    State(state): State<AppState>,
    Path(token): Path<String>,
    client_ip: ClientIp,
) -> Result<Json<Vec<DriveFileResponse>>, AppError> {
    try_acquire_public_share_request(&state.redis_client, &client_ip.rate_limit_key(), &token)
        .await?;
    let files = drive_folders::public_files(&state.db, &token).await?;
    Ok(Json(files.into_iter().map(Into::into).collect()))
}
