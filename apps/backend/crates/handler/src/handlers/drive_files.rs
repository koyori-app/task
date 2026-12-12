use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::{
    Json,
    body::Body,
    extract::{
        Path, Query, State,
        multipart::{Multipart, MultipartError},
    },
    http::{HeaderMap, HeaderName, StatusCode, header},
    response::Response,
};
use axum_valid::Valid;
use bytes::Bytes;
use chrono::Utc;
use futures::{SinkExt, StreamExt, channel::mpsc as fmpsc};
use sea_orm::prelude::Uuid;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, JoinType,
    PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, QueryTrait, RelationTrait,
    TransactionTrait,
};
use sha2::{Digest, Sha256};

use crate::AppState;
use crate::client_ip::ClientIp;
use crate::error::{AppError, ServerError};
use crate::extractors::{AuthUser, OptionalAuthUser};
use crate::openapi::CrudErrors;
use entity::{
    drive_files, drive_folder_shares, drive_folders, project_statuses, projects, scopes::Scope,
    task_attachments, tasks, tenants,
};
use payload::drive_files::*;
use payload::my_tasks::{MyTaskProjectInfo, MyTaskStatusInfo};
use service::access::visible_among_projects;
use service::drive::{
    can_access_project, current_storage_type, effective_quota, guess_mime, is_editable_mime,
    is_tenant_owner, lock_tenant_drive, source_mime_override, tenant_used_bytes,
    try_acquire_public_share_request,
};
use service::drive_collab::{self, CollabEvent, MAX_DOC_BYTES};
use service::drive_revisions;
use service::drive_task_links::{is_markdown, sync_body_links, unlink_body_outside_project};
use service::storage::{ByteStream, StorageError};
use std::collections::{HashMap, HashSet};

const MAX_LIST_LIMIT: u32 = 200;

pub(crate) async fn load_tenant_file(
    state: &AppState,
    tenant_id: Uuid,
    file_id: Uuid,
) -> Result<drive_files::Model, AppError> {
    load_tenant_file_conn(&state.db, tenant_id, file_id).await
}

/// トランザクション内から読むための版。ロックを取ったあとに読み直す経路で使う。
async fn load_tenant_file_conn<C: ConnectionTrait>(
    conn: &C,
    tenant_id: Uuid,
    file_id: Uuid,
) -> Result<drive_files::Model, AppError> {
    drive_files::Entity::find_by_id(file_id)
        .filter(drive_files::Column::TenantId.eq(tenant_id))
        .one(conn)
        .await?
        .ok_or(AppError::NotFound)
}

async fn load_folder_in_tenant(
    state: &AppState,
    tenant_id: Uuid,
    folder_id: Uuid,
) -> Result<drive_folders::Model, AppError> {
    load_folder_in_tenant_conn(&state.db, tenant_id, folder_id).await
}

/// トランザクション内から読むための版。ロックを取ったあとに読み直す経路で使う。
async fn load_folder_in_tenant_conn<C: ConnectionTrait>(
    conn: &C,
    tenant_id: Uuid,
    folder_id: Uuid,
) -> Result<drive_folders::Model, AppError> {
    drive_folders::Entity::find_by_id(folder_id)
        .filter(drive_folders::Column::TenantId.eq(tenant_id))
        .one(conn)
        .await?
        .ok_or(AppError::NotFound)
}

async fn folder_has_user_share(
    state: &AppState,
    folder_id: Uuid,
    user_id: Uuid,
) -> Result<bool, AppError> {
    let mut current = Some(folder_id);
    while let Some(fid) = current {
        let share = drive_folder_shares::Entity::find()
            .filter(drive_folder_shares::Column::FolderId.eq(fid))
            .filter(drive_folder_shares::Column::SharedWithUserId.eq(user_id))
            .one(&state.db)
            .await?;
        if let Some(share) = share
            && share.expires_at.map(|e| e > Utc::now()).unwrap_or(true)
        {
            return Ok(true);
        }
        let folder = drive_folders::Entity::find_by_id(fid)
            .one(&state.db)
            .await?;
        current = folder.and_then(|f| f.parent_id);
    }
    Ok(false)
}

async fn folder_has_token_share(
    state: &AppState,
    folder_id: Uuid,
    token: &str,
) -> Result<bool, AppError> {
    let mut current = Some(folder_id);
    while let Some(fid) = current {
        let share = drive_folder_shares::Entity::find()
            .filter(drive_folder_shares::Column::FolderId.eq(fid))
            .filter(drive_folder_shares::Column::ShareToken.eq(token))
            .one(&state.db)
            .await?;
        if let Some(share) = share {
            if share.expires_at.map(|e| e > Utc::now()).unwrap_or(true) {
                return Ok(true);
            }
            return Ok(false);
        }
        let folder = drive_folders::Entity::find_by_id(fid)
            .one(&state.db)
            .await?;
        current = folder.and_then(|f| f.parent_id);
    }
    Ok(false)
}

async fn can_access_file_content(
    state: &AppState,
    file: &drive_files::Model,
    auth: &OptionalAuthUser,
    share_token: Option<&str>,
) -> Result<(), AppError> {
    // 共有トークンはフォルダ単位で判定する。テナントレベルファイルも同じ経路に載せる。
    if let Some(token) = share_token.filter(|t| !t.is_empty()) {
        if let Some(folder_id) = file.folder_id
            && folder_has_token_share(state, folder_id, token).await?
        {
            return Ok(());
        }
        return Err(AppError::Forbidden);
    }

    let Some(auth_user) = &auth.0 else {
        return Err(AppError::Forbidden);
    };
    auth_user.require_scope(Scope::ReadDrive)?;
    // プロジェクトファイルの枝は所属判定（ensure_tenant_access）を通らずに通すので、2FA 強制をここで見る
    auth_user.ensure_tenant_2fa(state, file.tenant_id).await?;

    // この経路は URL に tenant_id を含まず、ファイル ID だけで引く。テナントレベルファイル
    // （project_id が NULL）を無条件に許可すると、ID を知る第三者に内容が渡るため、
    // ファイル自身の tenant_id に対してテナント境界を確認する。
    let Some(project_id) = file.project_id else {
        return auth_user
            .ensure_tenant_access(state, file.tenant_id, None)
            .await;
    };

    // PAT の束縛だけをファイル自身の tenant_id / project_id で突き合わせる。所属判定まで
    // 足すと、テナント外の受信者にも効くユーザー指定共有の経路が塞がる。
    auth_user.ensure_token_binding(file.tenant_id, Some(project_id))?;

    if is_tenant_owner(&state.db, file.tenant_id, auth_user.user_id).await? {
        return Ok(());
    }

    if can_access_project(&state.db, file.tenant_id, project_id, auth_user.user_id).await? {
        return Ok(());
    }

    if let Some(folder_id) = file.folder_id
        && folder_has_user_share(state, folder_id, auth_user.user_id).await?
    {
        return Ok(());
    }

    Err(AppError::Forbidden)
}

/// プロジェクトファイルのメタデータ読み取り権限を確認する。
/// project_id が NULL（テナントレベルファイル）は常に許可。
/// プロジェクトファイルはテナントオーナー、プロジェクトメンバー、フォルダ共有受信者のみ許可。
pub(crate) async fn authorize_file_access(
    state: &AppState,
    file: &drive_files::Model,
    user: &AuthUser,
) -> Result<(), AppError> {
    let Some(project_id) = file.project_id else {
        return Ok(());
    };
    if is_tenant_owner(&state.db, file.tenant_id, user.user_id).await? {
        return Ok(());
    }
    if can_access_project(&state.db, file.tenant_id, project_id, user.user_id).await? {
        return Ok(());
    }
    if let Some(folder_id) = file.folder_id
        && folder_has_user_share(state, folder_id, user.user_id).await?
    {
        return Ok(());
    }
    Err(AppError::Forbidden)
}

/// プロジェクトファイルの書き込み権限を確認する（共有受信者は読み取り専用のため除外）。
///
/// ロックを取ったトランザクションからも呼べるように接続を受け取る。移動を伴う経路は
/// ロックの内側で読み直したファイルを渡すこと（外で認可すると、ロック待ちのあいだの
/// 移動を見落とす）。
pub(crate) async fn authorize_file_write<C: ConnectionTrait>(
    conn: &C,
    file: &drive_files::Model,
    user: &AuthUser,
) -> Result<(), AppError> {
    let Some(project_id) = file.project_id else {
        return Ok(());
    };
    if is_tenant_owner(conn, file.tenant_id, user.user_id).await? {
        return Ok(());
    }
    if can_access_project(conn, file.tenant_id, project_id, user.user_id).await? {
        return Ok(());
    }
    Err(AppError::Forbidden)
}

fn list_limit(limit: u32) -> u32 {
    limit.clamp(1, MAX_LIST_LIMIT)
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/files",
    tag = "Drive Files",
    summary = "ドライブファイル一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ListFilesQuery,
    ),
    responses(
        (status = 200, description = "ファイル一覧", body = ListFilesResponse),
        CrudErrors,
    )
)]
pub async fn list_files(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(tenant_id): Path<Uuid>,
    Valid(Query(query)): Valid<Query<ListFilesQuery>>,
) -> Result<Json<ListFilesResponse>, AppError> {
    auth.require_scope(Scope::ReadDrive)?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;

    let limit = list_limit(query.limit);

    // フォルダ指定時: そのフォルダがプロジェクト配下なら ACL を確認する
    if let Some(folder_id) = query.folder_id {
        let folder = load_folder_in_tenant(&state, tenant_id, folder_id).await?;
        if let Some(project_id) = folder.project_id
            && !is_tenant_owner(&state.db, tenant_id, auth.user_id).await?
            && !can_access_project(&state.db, tenant_id, project_id, auth.user_id).await?
            && !folder_has_user_share(&state, folder_id, auth.user_id).await?
        {
            return Err(AppError::Forbidden);
        }
    }

    let mut selector =
        drive_files::Entity::find().filter(drive_files::Column::TenantId.eq(tenant_id));

    selector = match query.folder_id {
        Some(folder_id) => selector.filter(drive_files::Column::FolderId.eq(folder_id)),
        None => selector.filter(drive_files::Column::FolderId.is_null()),
    };
    if let Some(mime_type) = &query.mime_type {
        selector = selector.filter(
            drive_files::Column::MimeType.like(format!("{}%", common::db::escape_like(mime_type))),
        );
    }
    if let Some(q) = &query.q {
        selector = selector
            .filter(drive_files::Column::Name.ilike(format!("%{}%", common::db::escape_like(q))));
    }
    selector = match query.sort {
        DriveFileSort::CreatedAtDesc => selector.order_by_desc(drive_files::Column::CreatedAt),
        DriveFileSort::NameAsc => selector.order_by_asc(drive_files::Column::Name),
        DriveFileSort::UpdatedAtDesc => selector.order_by_desc(drive_files::Column::UpdatedAt),
    }
    // 同値の行でページの境界が揺れないよう、最後に id で順序を固定する
    .order_by_asc(drive_files::Column::Id);

    let total = selector.clone().count(&state.db).await?;
    let files = selector
        .offset(query.offset as u64)
        .limit(limit as u64)
        .all(&state.db)
        .await?;

    Ok(Json(ListFilesResponse {
        files: files.into_iter().map(Into::into).collect(),
        total,
    }))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/files",
    tag = "Drive Files",
    summary = "ドライブファイルアップロード",
    params(("tenant_id" = Uuid, Path, description = "テナントID")),
    request_body(content_type = "multipart/form-data"),
    responses(
        (status = 201, description = "作成されたファイル", body = DriveFileResponse),
        CrudErrors,
    )
)]
pub async fn upload_file(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(tenant_id): Path<Uuid>,
    mut multipart: Multipart,
) -> Result<(StatusCode, Json<DriveFileResponse>), AppError> {
    auth.require_scope(Scope::WriteDrive)?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;

    let tenant = tenants::Entity::find_by_id(tenant_id)
        .one(&state.db)
        .await?
        .ok_or(AppError::NotFound)?;

    // フィールドの順序は問わない。'file' はストリームのままストレージへ流し、
    // DB への挿入は全フィールドを読み終えてから行う。
    // ストレージへ書いたキーは、以降のどこで失敗しても最後にまとめて消す
    let mut uploaded_key: Option<String> = None;

    let result: Result<drive_files::Model, AppError> = async {
        let mut display_name: Option<String> = None;
        let mut folder_id: Option<Uuid> = None;
        // (file_id, 元のファイル名, 申告された Content-Type, 流した時点の MIME, サイズ, SHA-256, Markdown の本文)
        let mut uploaded = None;

        while let Some(field) = multipart
            .next_field()
            .await
            .map_err(multipart_to_app_error)?
        {
            match field.name() {
                Some("file") => {
                    if uploaded.is_some() {
                        return Err(AppError::BadRequest); // 'file' は 1 つだけ
                    }
                    let original_filename = field.file_name().map(str::to_string);
                    let content_type = field.content_type().map(str::to_string);

                    // ファイル名が無ければ、ここまでに届いた 'name' で推定する
                    // （確定は全フィールドを読んだ後。後ろの 'name' で変わりうる）
                    let mime_source = original_filename
                        .clone()
                        .or_else(|| display_name.clone())
                        .unwrap_or_default();
                    let mime_type = resolve_upload_mime(&mime_source, content_type.clone());

                    // クォータ事前チェック（既に上限に達していれば即拒否）
                    let used = tenant_used_bytes(&state.db, tenant_id).await?;
                    if let Some(q) = effective_quota(&tenant, &state.drive_config)
                        && used >= q
                    {
                        return Err(AppError::ContentTooLarge);
                    }

                    // 本文を流す前に落とすための先読み（'folder_id' が先に届いたときだけ）。
                    // 確定値は下の txn 内で取り直す
                    // （アップロード中にフォルダが移動すると、ここで読んだ project_id は古い）
                    if let Some(fid) = folder_id {
                        let folder = load_folder_in_tenant(&state, tenant_id, fid).await?;
                        // プロジェクトフォルダへの書き込みはオーナーかメンバーのみ
                        // （共有受信者は読み取り専用。authorize_file_write と同方針）。
                        if let Some(project_id) = folder.project_id
                            && !is_tenant_owner(&state.db, tenant_id, auth.user_id).await?
                            && !can_access_project(&state.db, tenant_id, project_id, auth.user_id)
                                .await?
                        {
                            return Err(AppError::Forbidden);
                        }
                    }

                    // Field<'a> は 'static でないため stream::unfold 不可。
                    // mpsc channel の Receiver は 'static なので ByteStream として使える。
                    // tokio::join! で pump と upload を同タスク内で並行実行する。
                    let byte_count = Arc::new(AtomicU64::new(0));
                    let counter = byte_count.clone();
                    let max_bytes = state.drive_config.upload_max_bytes;

                    let (mut tx, rx) = fmpsc::channel::<Result<Bytes, StorageError>>(8);
                    let byte_stream: ByteStream = Box::pin(rx);

                    // 本文の SHA-256 も流しながら計算する。途中で打ち切った場合は Ok(None)、
                    // multipart の読み取りに失敗した場合はそのエラーを返す。
                    // Markdown は保存後にタスク参照を抜き出すので本文も手元に残す
                    // （上限は upload_max_bytes。本文更新 API も同じ大きさをメモリに載せる）
                    let keep_body = is_markdown(&mime_type);
                    let pump = async move {
                        let mut field = field;
                        let mut hasher = Sha256::new();
                        let mut body = Vec::new();
                        loop {
                            match field.chunk().await {
                                Ok(Some(bytes)) => {
                                    let new_count = counter
                                        .fetch_add(bytes.len() as u64, Ordering::Relaxed)
                                        + bytes.len() as u64;
                                    if new_count > max_bytes {
                                        // 上限超過: エラーを送ってストリームを早期終了
                                        // （S3 の multipart はこの Err で abort する）
                                        let _ = tx
                                            .send(Err(StorageError::Other(
                                                "upload size limit exceeded".into(),
                                            )))
                                            .await;
                                        return Ok(None);
                                    }
                                    hasher.update(&bytes);
                                    if keep_body {
                                        body.extend_from_slice(&bytes);
                                    }
                                    if tx.send(Ok(bytes)).await.is_err() {
                                        return Ok(None);
                                    }
                                }
                                Ok(None) => break,
                                Err(e) => {
                                    // Display は上位メッセージだけなので、source まで出る Debug で残す
                                    let _ =
                                        tx.send(Err(StorageError::Other(format!("{e:?}")))).await;
                                    return Err(e);
                                }
                            }
                        }
                        Ok(Some((hex::encode(hasher.finalize()), body)))
                    };

                    let file_id = Uuid::new_v4();
                    let storage_key = file_id.to_string();
                    uploaded_key = Some(storage_key.clone());

                    // 長さは最後まで読むまで分からない（S3 は multipart で流す）
                    let (upload_result, pumped) = tokio::join!(
                        state
                            .storage
                            .upload(&storage_key, byte_stream, None, &mime_type),
                        pump
                    );

                    let actual_size = byte_count.load(Ordering::Relaxed);

                    let pumped = match pumped {
                        Ok(pumped) => pumped,
                        // 本文の上限超過はストレージ側のエラー（500）より先に 413 で返す
                        Err(e) if is_body_limit_error(&e) => {
                            return Err(AppError::ContentTooLarge);
                        }
                        // それ以外は従来どおり下のサイズ・ストレージ判定に任せる（空本文の 400 など）
                        Err(_) => None,
                    };

                    // サイズチェックを upload_result より先に行う。
                    // 早期中断時は upload_result がエラーになるが、
                    // actual_size > max_bytes の判定で正確な 413 を返す。
                    if actual_size == 0 {
                        return Err(AppError::BadRequest);
                    }
                    if actual_size > max_bytes {
                        return Err(AppError::ContentTooLarge);
                    }

                    upload_result.map_err(storage_to_app_error)?;
                    let Some((content_hash, body)) = pumped else {
                        // ストレージ側が成功したのに本文を最後まで読めていない（通常は起きない）
                        return Err(AppError::Internal(anyhow::anyhow!(
                            "upload stream ended before the multipart field was fully read"
                        )));
                    };
                    uploaded = Some((
                        file_id,
                        original_filename,
                        content_type,
                        mime_type,
                        actual_size,
                        content_hash,
                        body,
                    ));
                }
                Some("name") => {
                    let text = field
                        .text()
                        .await
                        .map_err(|e| AppError::Internal(e.into()))?;
                    if !text.is_empty() {
                        display_name = Some(text);
                    }
                }
                Some("folder_id") => {
                    let text = field
                        .text()
                        .await
                        .map_err(|e| AppError::Internal(e.into()))?;
                    if !text.is_empty() {
                        folder_id =
                            Some(Uuid::parse_str(text.trim()).map_err(|_| AppError::BadRequest)?);
                    }
                }
                _ => {}
            }
        }

        let Some((
            file_id,
            original_filename,
            content_type,
            streamed_mime,
            actual_size,
            content_hash,
            body,
        )) = uploaded
        else {
            return Err(AppError::BadRequest); // 'file' フィールドなし
        };
        // 'file' の時点と同じ規則で、全フィールドを読んだ後の値から決め直す。
        // ストレージ側の Content-Type は流した時点の推定のまま（配信は DB の mime_type を使う）
        let mime_type = resolve_upload_mime(
            original_filename
                .as_deref()
                .or(display_name.as_deref())
                .unwrap_or_default(),
            content_type,
        );
        let name = display_name
            .or(original_filename)
            .ok_or(AppError::BadRequest)?;
        // 流した時点では Markdown と分からず本文を残していなければ、ストレージから読み戻す
        // （大きさは upload_max_bytes 以内と確かめてある）
        let body = if is_markdown(&mime_type) && !is_markdown(&streamed_mime) {
            let mut stream = state
                .storage
                .get_stream(&file_id.to_string())
                .await
                .map_err(storage_to_app_error)?;
            let mut body = Vec::with_capacity(actual_size as usize);
            while let Some(chunk) = stream.next().await {
                body.extend_from_slice(&chunk.map_err(storage_to_app_error)?);
            }
            body
        } else {
            body
        };

        // テナント行を FOR UPDATE でロックしてクォータ確定チェックと INSERT をアトミックに実行。
        // 並行アップロードが同時にクォータチェックを通過してしまう競合を防ぐ。
        let now = Utc::now();
        let txn = state.db.begin().await?;
        // 階層の読みと挿入を直列化する。ロックの外で読むと、アップロード中に
        // フォルダが別プロジェクトへ移動していても古い project_id で入り、
        // 配下の同期が終わった後の行として残ってしまう
        lock_tenant_drive(&txn, tenant_id).await?;
        let folder_project_id = if let Some(fid) = folder_id {
            let folder = load_folder_in_tenant_conn(&txn, tenant_id, fid).await?;
            if let Some(project_id) = folder.project_id
                && !is_tenant_owner(&txn, tenant_id, auth.user_id).await?
                && !can_access_project(&txn, tenant_id, project_id, auth.user_id).await?
            {
                return Err(AppError::Forbidden);
            }
            folder.project_id
        } else {
            None
        };
        let tenant_q = tenants::Entity::find_by_id(tenant_id)
            .lock_exclusive()
            .one(&txn)
            .await?
            .ok_or(AppError::NotFound)?;
        let used_now = tenant_used_bytes(&txn, tenant_id).await?;
        if let Some(q) = effective_quota(&tenant_q, &state.drive_config)
            && used_now.saturating_add(actual_size as i64) > q
        {
            return Err(AppError::ContentTooLarge);
        }
        let model = drive_files::ActiveModel {
            id: Set(file_id),
            name: Set(name),
            size: Set(actual_size as i64),
            mime_type: Set(mime_type),
            storage_type: Set(current_storage_type()),
            storage_key: Set(file_id.to_string()),
            tenant_id: Set(tenant_id),
            project_id: Set(folder_project_id),
            uploader_id: Set(auth.user_id),
            folder_id: Set(folder_id),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            content_hash: Set(Some(content_hash)),
        };
        let saved = model.insert(&txn).await?;
        let text = String::from_utf8_lossy(&body);
        // 本文の索引は Drive の中の書き込みなので、write:task に依らず作る
        service::drive_sections::reindex(&txn, &saved, &text).await?;
        // 結び付けは task_attachments への書き込み。手動添付と同じく write:task が無ければ触れない
        if auth.require_scope(Scope::WriteTask).is_ok() {
            sync_body_links(&txn, &saved, auth.user_id, &text).await?;
        }
        txn.commit().await?;
        Ok(saved)
    }
    .await;

    match result {
        Ok(saved) => Ok((StatusCode::CREATED, Json(saved.into()))),
        Err(e) => {
            if let Some(key) = &uploaded_key {
                let _ = state.storage.delete(key).await;
            }
            Err(e)
        }
    }
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/files/{id}",
    tag = "Drive Files",
    summary = "ドライブファイルメタデータ取得",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("id" = Uuid, Path, description = "ファイルID"),
    ),
    responses(
        (status = 200, description = "ファイルメタデータ", body = DriveFileResponse),
        CrudErrors,
    )
)]
pub async fn get_file(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<DriveFileResponse>, AppError> {
    auth.require_scope(Scope::ReadDrive)?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;
    let file = load_tenant_file(&state, tenant_id, id).await?;
    authorize_file_access(&state, &file, &auth).await?;
    Ok(Json(file.into()))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/files/{id}/tasks",
    tag = "Drive Files",
    summary = "ドライブファイルに結び付いたタスク一覧",
    description = "手動の添付と本文から抽出した参照の両方を返す。呼び出し側が入れないプロジェクトのタスクは含めない",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("id" = Uuid, Path, description = "ファイルID"),
    ),
    responses(
        (status = 200, description = "結び付いたタスク", body = DriveFileTasksResponse),
        CrudErrors,
    )
)]
pub async fn list_file_tasks(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<DriveFileTasksResponse>, AppError> {
    // タスクの題・状態を返すので、タスク側の添付一覧（read:task）の絞りも越えさせない
    auth.require_scope(Scope::ReadDrive)?;
    auth.require_scope(Scope::ReadTask)?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;
    let file = load_tenant_file(&state, tenant_id, id).await?;
    authorize_file_access(&state, &file, &auth).await?;

    // 結ばれた生きているタスクがあるプロジェクト（テナントの中）だけを先に読み、見えるものに絞る。
    // タスクの本文などは読まない（TASK-632）
    let linked_live = task_attachments::Entity::find()
        .select_only()
        .column(tasks::Column::ProjectId)
        .inner_join(tasks::Entity)
        .filter(task_attachments::Column::DriveFileId.eq(file.id))
        .filter(tasks::Column::DeletedAt.is_null())
        .into_query();
    let projects: HashMap<Uuid, projects::Model> = projects::Entity::find()
        .filter(projects::Column::TenantId.eq(tenant_id))
        .filter(projects::Column::Id.in_subquery(linked_live))
        .all(&state.db)
        .await?
        .into_iter()
        .map(|p| (p.id, p))
        .collect();
    let visible: HashSet<Uuid> = if is_tenant_owner(&state.db, tenant_id, auth.user_id).await? {
        projects.keys().copied().collect()
    } else {
        let candidates: Vec<projects::Model> = projects.values().cloned().collect();
        visible_among_projects(&state.db, &candidates, auth.user_id).await?
    };
    if visible.is_empty() {
        return Ok(Json(DriveFileTasksResponse { tasks: Vec::new() }));
    }

    // 見えるプロジェクトの生きているタスクの、表示に要る列だけを、結んだ新しい順に読む
    let rows: Vec<FileTaskRow> = task_attachments::Entity::find()
        .select_only()
        .column_as(task_attachments::Column::Source, "source")
        .column_as(tasks::Column::Id, "task_id")
        .column_as(tasks::Column::Title, "title")
        .column_as(tasks::Column::SeqId, "seq_id")
        .column_as(tasks::Column::ProjectId, "project_id")
        .column_as(project_statuses::Column::Id, "status_id")
        .column_as(project_statuses::Column::Name, "status_name")
        .column_as(project_statuses::Column::Color, "status_color")
        .column_as(project_statuses::Column::Category, "status_category")
        .inner_join(tasks::Entity)
        .join(JoinType::InnerJoin, tasks::Relation::ProjectStatuses.def())
        .filter(task_attachments::Column::DriveFileId.eq(file.id))
        .filter(tasks::Column::DeletedAt.is_null())
        .filter(tasks::Column::ProjectId.is_in(visible.iter().copied()))
        .order_by_desc(task_attachments::Column::CreatedAt)
        .into_model::<FileTaskRow>()
        .all(&state.db)
        .await?;

    let tasks = rows
        .into_iter()
        .filter_map(|row| {
            let project = projects.get(&row.project_id)?;
            Some(DriveFileTaskLink {
                task_id: row.task_id,
                seq_key: format!("{}-{}", project.key, row.seq_id),
                title: row.title,
                project: MyTaskProjectInfo {
                    id: project.id,
                    name: project.name.clone(),
                    key: project.key.clone(),
                    is_personal: project.is_personal(),
                },
                status: MyTaskStatusInfo {
                    id: row.status_id,
                    name: row.status_name,
                    color: row.status_color,
                    is_done_state: row.status_category == project_statuses::StatusCategory::Done,
                },
                source: row.source.into(),
            })
        })
        .collect();

    Ok(Json(DriveFileTasksResponse { tasks }))
}

/// [`list_file_tasks`] が読む一行（添付・タスク・状態の、表示に要る列だけ）
#[derive(sea_orm::FromQueryResult)]
struct FileTaskRow {
    source: entity::task_attachments::AttachmentSource,
    task_id: Uuid,
    title: String,
    seq_id: i32,
    project_id: Uuid,
    status_id: Uuid,
    status_name: String,
    status_color: String,
    status_category: project_statuses::StatusCategory,
}

#[axum::debug_handler]
#[utoipa::path(
    patch,
    path = "/files/{id}",
    tag = "Drive Files",
    summary = "ドライブファイル更新",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("id" = Uuid, Path, description = "ファイルID"),
    ),
    request_body = UpdateFileRequest,
    responses(
        (status = 200, description = "更新されたファイル", body = DriveFileResponse),
        CrudErrors,
    )
)]
pub async fn update_file(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<UpdateFileRequest>>,
) -> Result<Json<DriveFileResponse>, AppError> {
    auth.require_scope(Scope::WriteDrive)?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;

    // 取得・認可・更新をすべて同じロックの内側で行う。ロックの外で読むと、そのフォルダが
    // 別プロジェクトへ移動している最中に古い project_id を書いてしまう。
    // **認可もロックの内側でやり直す。** 外で認可すると、ロックを待っているあいだに
    // 別のリクエストがそのファイルを自分の入れないプロジェクトへ移していても、
    // 古いモデルと古い認可結果のまま名前を変えたりルートへ持ち出したりできる
    let txn = state.db.begin().await?;
    lock_tenant_drive(&txn, tenant_id).await?;

    let file = load_tenant_file_conn(&txn, tenant_id, id).await?;
    authorize_file_write(&txn, &file, &auth).await?;

    let mut active: drive_files::ActiveModel = file.into();

    if let Some(name) = payload.name {
        active.name = Set(name);
    }

    if let Some(folder_id) = payload.folder_id {
        let project_id = if let Some(fid) = folder_id {
            let folder = load_folder_in_tenant_conn(&txn, tenant_id, fid).await?;
            // 移動先の ACL。authorize_file_write は移動「元」しか見ないので、
            // これが無いと自分が入れないプロジェクトのフォルダへ送り込める
            // （送り込んだ側は以後そのファイルを読めなくなるが、相手の
            // プロジェクトに他人のファイルを置ける）。upload と同方針
            if let Some(project_id) = folder.project_id
                && !is_tenant_owner(&txn, tenant_id, auth.user_id).await?
                && !can_access_project(&txn, tenant_id, project_id, auth.user_id).await?
            {
                return Err(AppError::Forbidden);
            }
            folder.project_id
        } else {
            None
        };
        active.folder_id = Set(folder_id);
        active.project_id = Set(project_id);
    }

    active.updated_at = Set(Utc::now().into());
    let updated = active.update(&txn).await?;
    // 別プロジェクトから移ってきたファイルの、移動元のタスクへの body 行を外す（§8.5）
    if let Some(project_id) = updated.project_id {
        unlink_body_outside_project(&txn, drive_files::Column::Id.eq(updated.id), project_id)
            .await?;
    }
    txn.commit().await?;
    Ok(Json(updated.into()))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/files/{id}/content",
    tag = "Drive Files",
    summary = "ドライブファイル本文更新",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("id" = Uuid, Path, description = "ファイルID"),
        (
            "If-Match" = Option<String>, Header,
            description = "現在の ETag（`etag` の値をそのまま。カンマ区切りで複数可、`*` は常に一致、`W/` 付きの弱い ETag は `W/` を外して比べる）。一致しなければ 412。省略時は無条件に上書きする"
        ),
    ),
    request_body = UpdateFileContentRequest,
    responses(
        (status = 200, description = "更新されたファイル", body = DriveFileResponse),
        (
            status = 400,
            description = "テキストとして編集できない MIME タイプです",
            body = ServerError
        ),
        (
            status = 412,
            description = "If-Match が現在の ETag と一致しません（他の更新が先に入っています）",
            body = ServerError
        ),
        (
            status = 413,
            description = "本文がアップロード上限またはテナントのクォータを超えています",
            body = ServerError
        ),
        CrudErrors,
    )
)]
pub async fn update_file_content(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(payload): Json<UpdateFileContentRequest>,
) -> Result<Json<DriveFileResponse>, AppError> {
    auth.require_scope(Scope::WriteDrive)?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;

    let file = load_tenant_file(&state, tenant_id, id).await?;
    authorize_file_write(&state.db, &file, &auth).await?;

    if !is_editable_mime(&file.mime_type) {
        return Err(AppError::BadRequestDetail(format!(
            "テキストとして編集できない MIME タイプです: {}",
            file.mime_type
        )));
    }

    let saved = replace_file_content(
        &state,
        &auth,
        tenant_id,
        id,
        payload.content,
        ContentGuard::IfMatch(&headers),
    )
    .await?
    // If-Match の書き込みは追い越されない（None は flush だけが返す）
    .ok_or_else(|| AppError::Internal(anyhow::anyhow!("content write was skipped")))?;
    Ok(Json(saved.into()))
}

/// 本文の書き込みに掛ける条件。ファイル行のロックと認可のやり直しの直後に見る
pub(crate) enum ContentGuard<'a> {
    /// 外部の本文更新。`If-Match` が今の ETag と違えば 412。書いたら共同編集の状態を消す
    IfMatch(&'a HeaderMap),
    /// 共同編集の flush。`seq` が書き済みの番号より新しいときだけ書く
    CollabFlush { epoch: Uuid, schema: i32, seq: i64 },
}

/// 版が 1 つも無いファイルの、書く前の本文。ストレージはロックの外で読む。
/// 返す `storage_key` と、ロックの内側で読み直したファイルのものが違えば使わない
async fn read_revision_base(
    state: &AppState,
    tenant_id: Uuid,
    id: Uuid,
    new_size: u64,
) -> Result<Option<(String, drive_revisions::Base)>, AppError> {
    if new_size as usize > MAX_DOC_BYTES {
        return Ok(None);
    }
    let file = load_tenant_file(state, tenant_id, id).await?;
    if file.size as usize > MAX_DOC_BYTES || drive_revisions::has_any(&state.db, id).await? {
        return Ok(None);
    }
    let mut stream = match state.storage.get_stream(&file.storage_key).await {
        Ok(stream) => stream,
        // 実体が無ければ残す本文も無い。版のために書き込みを止めない
        Err(StorageError::NotFound) => return Ok(None),
        Err(e) => return Err(storage_to_app_error(e)),
    };
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(&chunk.map_err(storage_to_app_error)?);
        if bytes.len() > MAX_DOC_BYTES {
            return Ok(None);
        }
    }
    Ok(Some((
        file.storage_key,
        drive_revisions::Base {
            body: String::from_utf8_lossy(&bytes).into_owned(),
            at: file.updated_at,
            editor: file.uploader_id,
        },
    )))
}

/// 本文を差し替え、版を残す。`None` は「flush が追い越されたので書かなかった」。
/// 呼び出し側は認可と MIME の検査を済ませておく（認可はロックの内側でやり直す）
pub(crate) async fn replace_file_content(
    state: &AppState,
    auth: &AuthUser,
    tenant_id: Uuid,
    id: Uuid,
    content: String,
    guard: ContentGuard<'_>,
) -> Result<Option<drive_files::Model>, AppError> {
    let bytes = Bytes::from(content.into_bytes());
    // 参照の抽出用（Bytes の複製は参照カウントだけ）
    let body = bytes.clone();
    let new_size = bytes.len() as u64;
    let content_hash = hex::encode(Sha256::digest(&bytes));
    if new_size > state.drive_config.upload_max_bytes {
        return Err(AppError::ContentTooLarge);
    }

    let file = load_tenant_file(state, tenant_id, id).await?;
    // mime_type はファイルの不変属性なのでロック外で読んだ値で構わない。
    let mime_type = file.mime_type.clone();
    let base = read_revision_base(state, tenant_id, id, new_size).await?;

    // 既存キーを直接上書きすると、書き込み途中で失敗したときに元の内容が壊れる
    // （ローカルバックエンドの upload は File::create で切り詰めるため）。
    // 新しいキーへ書いてから DB を差し替え、コミット後に旧キーを削除する。
    let new_storage_key = Uuid::new_v4().to_string();
    let stream: ByteStream = Box::pin(futures::stream::once(async move {
        Ok::<Bytes, StorageError>(bytes)
    }));
    state
        .storage
        .upload(&new_storage_key, stream, Some(new_size), &mime_type)
        .await
        .map_err(storage_to_app_error)?;

    // テナント行と対象ファイル行を FOR UPDATE でロックし、クォータ確定チェックと
    // UPDATE をアトミックに実行する。旧サイズ・旧ストレージキーは必ずロック取得後の
    // 値を使う。ロック前に読んだ file の値で計算・削除すると、同一ファイルへの並行更新が
    // 互いの旧サイズを差し引いて実クォータ超過を許したり、同じ旧キーを二重削除して
    // 先行処理の中間キーを孤児化する。
    let new_key_for_update = new_storage_key.clone();
    let result: Result<Option<(drive_files::Model, String, bool)>, AppError> = async {
        let txn = state.db.begin().await?;
        let tenant = tenants::Entity::find_by_id(tenant_id)
            .lock_exclusive()
            .one(&txn)
            .await?
            .ok_or(AppError::NotFound)?;
        let locked = drive_files::Entity::find_by_id(id)
            .filter(drive_files::Column::TenantId.eq(tenant_id))
            .lock_exclusive()
            .one(&txn)
            .await?
            .ok_or(AppError::NotFound)?;
        // 認可もロックの内側でやり直す。ロック前の結果で通すと、アップロードを待っている
        // あいだに別のリクエストがこのファイルを呼び出し元の入れないプロジェクトへ移しても、
        // 本文とストレージキーを差し替えられる（窓はロック待ちではなくアップロード完走ぶん）。
        // ここで弾いた場合はアップロード済みの新キーが下の Err 枝で消える
        authorize_file_write(&txn, &locked, auth).await?;
        let (discarded, flush) = match guard {
            ContentGuard::IfMatch(headers) => {
                // ロック後の値と比べる。ロック前に比べると、同じ ETag を持った並行更新が
                // 両方とも通って後勝ちになる
                if header_matches(headers, header::IF_MATCH, &file_etag(&locked)) == Some(false) {
                    return Err(AppError::PreconditionFailed);
                }
                // 外部の更新が勝つ。共同編集の状態は捨て、編集中の人は本文から作り直す
                (drive_collab::discard(&txn, id).await?, None)
            }
            ContentGuard::CollabFlush { epoch, schema, seq } => {
                match drive_collab::mark_flushed(&txn, id, epoch, schema, seq).await? {
                    Some(mark) => (false, Some(mark)),
                    // 新しい番号の flush が先に書いている
                    None => return Ok(None),
                }
            }
        };
        // 読んだ後に本文が変わっていれば、その書き込みが自分で版を作っている
        let base = base
            .filter(|(key, _)| *key == locked.storage_key)
            .map(|(_, base)| base);
        let old_storage_key = locked.storage_key.clone();
        let used_now = tenant_used_bytes(&txn, tenant_id).await?;
        // 差し替え後の使用量 = 現在の合計 − ロック時点の旧サイズ + 新サイズ
        let projected = used_now
            .saturating_sub(locked.size)
            .saturating_add(new_size as i64);
        if let Some(quota) = effective_quota(&tenant, &state.drive_config)
            && projected > quota
        {
            return Err(AppError::ContentTooLarge);
        }

        let mut active: drive_files::ActiveModel = locked.into();
        active.size = Set(new_size as i64);
        active.storage_key = Set(new_key_for_update);
        active.storage_type = Set(current_storage_type());
        active.content_hash = Set(Some(content_hash));
        active.updated_at = Set(Utc::now().into());
        let saved = active.update(&txn).await?;
        let text = String::from_utf8_lossy(&body);
        // 本文の索引は write:task に依らず作り直す
        service::drive_sections::reindex(&txn, &saved, &text).await?;
        // アップロードと同じく write:task が無ければ既存の行にも触れない
        if auth.require_scope(Scope::WriteTask).is_ok() {
            sync_body_links(&txn, &saved, auth.user_id, &text).await?;
        }
        // 版の編集者は、flush ならその間に更新を送った人（flush した人だけではない）
        let (editors, roll) = match &flush {
            Some(mark) if !mark.editor_ids.is_empty() => {
                (mark.editor_ids.clone(), mark.revision_id)
            }
            Some(mark) => (vec![auth.user_id], mark.revision_id),
            None => (vec![auth.user_id], None),
        };
        let revision = drive_revisions::record(
            &txn,
            id,
            &text,
            &editors,
            roll,
            base,
            state.drive_config.revision_roll_window,
        )
        .await?;
        if flush.is_some()
            && let Some(revision) = revision
        {
            drive_collab::after_revision(&txn, id, revision).await?;
        }
        txn.commit().await?;
        Ok(Some((saved, old_storage_key, discarded)))
    }
    .await;

    match result {
        Ok(Some((saved, old_storage_key, discarded))) => {
            // DB は新キーを指しているので旧データは不要。削除に失敗しても更新自体は成立している。
            let _ = state.storage.delete(&old_storage_key).await;
            if discarded
                && let Err(e) =
                    drive_collab::publish(&state.redis_client, id, &CollabEvent::Reset).await
            {
                // 受け手は次の POST の 409 か再接続で気づく
                tracing::warn!(file_id = %id, error = %e, "drive collab reset publish failed");
            }
            Ok(Some(saved))
        }
        Ok(None) => {
            let _ = state.storage.delete(&new_storage_key).await;
            Ok(None)
        }
        Err(e) => {
            let _ = state.storage.delete(&new_storage_key).await;
            Err(e)
        }
    }
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/files/{id}",
    tag = "Drive Files",
    summary = "ドライブファイル削除",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("id" = Uuid, Path, description = "ファイルID"),
    ),
    responses(
        (status = 204, description = "削除完了"),
        CrudErrors,
    )
)]
pub async fn delete_file(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(Scope::WriteDrive)?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;

    // 取得・認可・削除を同じトランザクションの内側で行う。別々の接続で読んでから消すと、
    // その間に別のリクエストがこのファイルを呼び出し元の入れないプロジェクトへ移しても、
    // 古い認可結果のまま消せる（update_file と同じ筋）
    let txn = state.db.begin().await?;
    let locked = drive_files::Entity::find_by_id(id)
        .filter(drive_files::Column::TenantId.eq(tenant_id))
        .lock_exclusive()
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    authorize_file_write(&txn, &locked, &auth).await?;
    let storage_key = locked.storage_key.clone();
    drive_files::Entity::delete_by_id(id).exec(&txn).await?;
    txn.commit().await?;

    // 実体の削除はコミット後。失敗しても行はもう無いので、更新自体は成立させる
    let _ = state.storage.delete(&storage_key).await;
    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/files/{id}/content",
    tag = "Drive Files",
    summary = "ドライブファイル内容配信",
    params(
        ("id" = Uuid, Path, description = "ファイルID"),
        ContentQuery,
        (
            "If-None-Match" = Option<String>, Header,
            description = "手元の ETag（カンマ区切りで複数可、`*` は常に一致）。一致すれば 304 を本文なしで返す"
        ),
    ),
    responses(
        (
            status = 200,
            description = "ファイルバイナリ",
            headers(
                ("ETag" = String, description = "本文の ETag（応答 JSON の `etag` と同じ値）"),
                ("Last-Modified" = String, description = "updated_at（RFC 7231 形式）"),
            )
        ),
        (
            status = 304,
            description = "If-None-Match が現在の ETag と一致した（本文なし）",
            headers(("ETag" = String, description = "本文の ETag"))
        ),
        (
            status = 429,
            description = "同じ接続元から同じ共有トークンへの（`token` 付きの）リクエストが多すぎます（60 秒 120 回）",
            body = ServerError,
            headers(("Retry-After" = u64, description = "再試行できるまでの秒数"))
        ),
        CrudErrors,
    )
)]
pub async fn get_file_content(
    State(state): State<AppState>,
    auth: OptionalAuthUser,
    Path(id): Path<Uuid>,
    Query(query): Query<ContentQuery>,
    headers: HeaderMap,
    client_ip: ClientIp,
) -> Result<Response, AppError> {
    // 共有トークンの枝（can_access_file_content と同じ判定）だけ数える。認証済みの経路は対象外
    if let Some(token) = query.token.as_deref().filter(|t| !t.is_empty()) {
        try_acquire_public_share_request(&state.redis_client, &client_ip.rate_limit_key(), token)
            .await?;
    }
    let file = drive_files::Entity::find_by_id(id)
        .one(&state.db)
        .await?
        .ok_or(AppError::NotFound)?;

    can_access_file_content(&state, &file, &auth, query.token.as_deref()).await?;

    let etag = file_etag(&file);
    let last_modified = file
        .updated_at
        .with_timezone(&Utc)
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string();
    let response = Response::builder()
        .header(header::ETAG, etag.as_str())
        .header(header::LAST_MODIFIED, last_modified);

    if header_matches(&headers, header::IF_NONE_MATCH, &etag) == Some(true) {
        return response
            .status(StatusCode::NOT_MODIFIED)
            .body(Body::empty())
            .map_err(|e| AppError::Internal(e.into()));
    }

    let stream = state
        .storage
        .get_stream(&file.storage_key)
        .await
        .map_err(storage_to_app_error)?;

    let body = Body::from_stream(stream);
    // mime_type はアップロード時のクライアント申告に由来しうる（text/html も保存できる）。
    // inline で返すとブラウザが API と同一オリジンで内容を実行してしまうため、常に attachment で配信する。
    let disposition = format!("attachment; filename=\"{}\"", sanitize_filename(&file.name));

    response
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, file.mime_type.as_str())
        .header(header::CONTENT_DISPOSITION, disposition)
        .body(body)
        .map_err(|e| AppError::Internal(e.into()))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/usage",
    tag = "Drive Files",
    summary = "ドライブ使用量・クォータ取得",
    params(("tenant_id" = Uuid, Path, description = "テナントID")),
    responses(
        (status = 200, description = "使用量", body = DriveUsageResponse),
        CrudErrors,
    )
)]
pub async fn get_drive_usage(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(tenant_id): Path<Uuid>,
) -> Result<Json<DriveUsageResponse>, AppError> {
    auth.require_scope(Scope::ReadDrive)?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;

    let tenant = tenants::Entity::find_by_id(tenant_id)
        .one(&state.db)
        .await?
        .ok_or(AppError::NotFound)?;
    let used_bytes = tenant_used_bytes(&state.db, tenant_id).await?;
    let quota = effective_quota(&tenant, &state.drive_config);

    Ok(Json(DriveUsageResponse {
        used_bytes,
        quota_bytes: quota,
        system_max_bytes: state.drive_config.system_max_bytes_opt(),
        unlimited: quota.is_none(),
    }))
}

#[axum::debug_handler]
#[utoipa::path(
    patch,
    path = "/quota",
    tag = "Drive Files",
    summary = "ドライブクォータ設定",
    params(("tenant_id" = Uuid, Path, description = "テナントID")),
    request_body = UpdateQuotaRequest,
    responses(
        (status = 200, description = "更新後の使用量情報", body = DriveUsageResponse),
        CrudErrors,
    )
)]
pub async fn update_drive_quota(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(tenant_id): Path<Uuid>,
    Json(payload): Json<UpdateQuotaRequest>,
) -> Result<Json<DriveUsageResponse>, AppError> {
    auth.require_scope(Scope::WriteTenant)?;
    let tenant = auth.ensure_tenant_owner(&state, tenant_id).await?;

    if let Some(quota_bytes) = payload.quota_bytes {
        if quota_bytes < 0 {
            return Err(AppError::BadRequest);
        }
        if let Some(system_max) = state.drive_config.system_max_bytes_opt()
            && quota_bytes > system_max
        {
            return Err(AppError::BadRequest);
        }
    }

    let mut active: tenants::ActiveModel = tenant.into();
    active.drive_quota_bytes = Set(payload.quota_bytes);
    let updated = active.update(&state.db).await?;

    let used_bytes = tenant_used_bytes(&state.db, tenant_id).await?;
    let quota = effective_quota(&updated, &state.drive_config);

    Ok(Json(DriveUsageResponse {
        used_bytes,
        quota_bytes: quota,
        system_max_bytes: state.drive_config.system_max_bytes_opt(),
        unlimited: quota.is_none(),
    }))
}

fn sanitize_filename(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c == '"' || c == '\r' || c == '\n' {
                '_'
            } else {
                c
            }
        })
        .collect()
}

/// 条件付きリクエストのヘッダーを評価する。ヘッダーが無ければ `None`、
/// あれば（複数行ならどれか 1 行が）現在の ETag に一致するか。
/// UTF-8 として読めない値は一致しない扱い。
fn header_matches(headers: &HeaderMap, name: HeaderName, etag: &str) -> Option<bool> {
    let mut values = headers.get_all(name).iter().peekable();
    values.peek()?;
    Some(values.any(|v| v.to_str().is_ok_and(|s| etag_matches(s, etag))))
}

/// 本文の上限超過は 413。それ以外は従来どおり 500 だが、ログに source まで残す
fn multipart_to_app_error(err: MultipartError) -> AppError {
    if is_body_limit_error(&err) {
        AppError::ContentTooLarge
    } else {
        AppError::Internal(err.into())
    }
}

/// `MultipartError::status()` は 1 段しか剥がさず、`RequestBodyLimitLayer` 側の上限
/// （`axum::Error` に二重に包まれる）を 500 と判定するので、source を辿って探す
fn is_body_limit_error(err: &MultipartError) -> bool {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(err);
    while let Some(e) = source {
        if e.is::<http_body_util::LengthLimitError>() {
            return true;
        }
        source = e.source();
    }
    false
}

/// アップロードの MIME。ソースコード拡張子はクライアント申告より上書き表を優先する。
/// ブラウザは .ts を video/mp2t のように申告することがあり、
/// それを保存すると本文編集エンドポイントが弾いてしまう。
fn resolve_upload_mime(source: &str, content_type: Option<String>) -> String {
    source_mime_override(source)
        .map(str::to_string)
        .or(content_type)
        .unwrap_or_else(|| guess_mime(source))
}

fn storage_to_app_error(err: StorageError) -> AppError {
    match err {
        StorageError::InvalidKey => AppError::BadRequest,
        other => AppError::Internal(other.into()),
    }
}
