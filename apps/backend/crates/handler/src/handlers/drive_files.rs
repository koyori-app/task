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
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::AppState;
use crate::auth_helpers::require_tenant_admin;
use crate::client_ip::ClientIp;
use crate::error::{AppError, ServerError};
use crate::extractors::{AuthUser, ReadCredentials};
use crate::handlers::admin_audit::audit_origin;
use crate::openapi::{CrudErrors, InvalidInputError};
use entity::{drive_files, scopes::Scope};
use payload::drive_files::*;
use service::drive::{
    guess_mime, is_editable_mime, source_mime_override, try_acquire_public_share_request,
    validate_entry_name,
};
pub(crate) use service::drive_files::ContentGuard;
use service::drive_files::{ContentWriter, UploadedFile, storage_to_app_error};
use service::drive_task_links::is_markdown;
use service::storage::{ByteStream, StorageError};
use service::{drive_files as file_service, drive_folders as folder_service};

pub(crate) async fn load_tenant_file(
    state: &AppState,
    tenant_id: Uuid,
    file_id: Uuid,
) -> Result<drive_files::Model, AppError> {
    file_service::find_in_tenant(&state.db, tenant_id, file_id).await
}

/// 認証済みの要求に本体を読ませてよいか。公開添付として通したときは `true`（応答を残させない）
async fn authorize_authenticated_file_content(
    state: &AppState,
    file: &drive_files::Model,
    auth_user: &AuthUser,
) -> Result<bool, AppError> {
    auth_user.require_scope(Scope::ReadDrive)?;

    // この経路は URL に tenant_id を含まず、ファイル ID だけで引く。テナントレベルファイル
    // （project_id が NULL）を無条件に許可すると、ID を知る第三者に内容が渡るため、
    // ファイル自身の tenant_id に対してテナント境界を確認する（2FA は所属の後で見る）。
    let Some(project_id) = file.project_id else {
        return auth_user
            .ensure_tenant_access(state, file.tenant_id, None)
            .await
            .map(|()| false);
    };

    // PAT の束縛だけをファイル自身の tenant_id / project_id で突き合わせる。所属判定まで
    // 足すと、テナント外の受信者にも効くユーザー指定共有の経路が塞がる。
    auth_user.ensure_token_binding(file.tenant_id, Some(project_id))?;

    // 2FA は所属の後で見る。プロジェクトだけのゲストも所属者として扱い、所属者の 2FA の拒否は
    // 公開で覆さない（authorize_project_read と同じ）
    let member = service::access::can_enter_project(
        &state.db,
        file.tenant_id,
        project_id,
        auth_user.user_id,
    )
    .await?;
    if member {
        auth_user.ensure_tenant_2fa(state, file.tenant_id).await?;
    }

    // オーナー・プロジェクトに入れる人・フォルダ共有の受信者の順に見る。
    // 権限が無くても、公開添付として読めるなら許可する（元の 403 は保ったまま追加判定）
    match file_service::authorize_read(&state.db, file, auth_user.user_id).await {
        Ok(()) if member => Ok(false),
        Ok(()) => {
            // プロジェクトファイルの枝は所属判定（ensure_tenant_access）を通らずに通すので、2FA 強制をここで見る。
            // 所属が無く共有だけで通った人には、公開添付なら 2FA 未設定でも読めるようにする（匿名と同じ範囲）
            match auth_user.ensure_tenant_2fa(state, file.tenant_id).await {
                Ok(()) => Ok(false),
                Err(AppError::ForbiddenDetail(detail)) if detail == "2fa-setup-required" => {
                    if service::task_attachments::is_public_attachment(&state.db, file).await? {
                        Ok(true)
                    } else {
                        Err(AppError::ForbiddenDetail(detail))
                    }
                }
                Err(err) => Err(err),
            }
        }
        Err(AppError::Forbidden) => {
            if service::task_attachments::is_public_attachment(&state.db, file).await? {
                Ok(true)
            } else {
                Err(AppError::Forbidden)
            }
        }
        Err(err) => Err(err),
    }
}

/// プロジェクトファイルのメタデータ読み取り権限を確認する（drive_revisions.rs が使う）。
pub(crate) async fn authorize_file_access(
    state: &AppState,
    file: &drive_files::Model,
    user: &AuthUser,
) -> Result<(), AppError> {
    file_service::authorize_read(&state.db, file, user.user_id).await
}

/// プロジェクトファイルの書き込み権限を確認する（共有受信者は読み取り専用のため除外）。
///
/// 移動を伴う経路は、service の中でロックを取り、読み直したファイルを
/// `service::drive_files::authorize_write` へ渡すこと（外で認可すると、ロック待ちのあいだの
/// 移動を見落とす）。
pub(crate) async fn authorize_file_write(
    db: &service::DbHandle,
    file: &drive_files::Model,
    user: &AuthUser,
) -> Result<(), AppError> {
    file_service::authorize_write(db, file, user.user_id).await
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
        InvalidInputError,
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

    let (files, total) = file_service::list(&state.db, tenant_id, auth.user_id, &query).await?;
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

    let tenant = file_service::find_tenant(&state.db, tenant_id).await?;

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
                    // 元のファイル名も、保存する名前と同じ規則で検める（本文を流す前に落とす）
                    if let Some(original) = &original_filename {
                        validate_entry_name(original)?;
                    }
                    let content_type = field.content_type().map(str::to_string);

                    // ファイル名が無ければ、ここまでに届いた 'name' で推定する
                    // （確定は全フィールドを読んだ後。後ろの 'name' で変わりうる）
                    let mime_source = original_filename
                        .clone()
                        .or_else(|| display_name.clone())
                        .unwrap_or_default();
                    let mime_type = resolve_upload_mime(&mime_source, content_type.clone());

                    // クォータ事前チェック（既に上限に達していれば即拒否）
                    file_service::ensure_quota_not_reached(&state.db, &tenant, &state.drive_config)
                        .await?;

                    // 本文を流す前に落とすための先読み（'folder_id' が先に届いたときだけ）。
                    // 確定値は下の txn 内で取り直す
                    // （アップロード中にフォルダが移動すると、ここで読んだ project_id は古い）
                    if let Some(fid) = folder_id {
                        let folder =
                            folder_service::find_in_tenant(&state.db, tenant_id, fid).await?;
                        // プロジェクトフォルダへの書き込みはオーナーかメンバーのみ
                        // （共有受信者は読み取り専用。authorize_file_write と同方針）。
                        folder_service::require_project_write(
                            &state.db,
                            tenant_id,
                            folder.project_id,
                            auth.user_id,
                        )
                        .await?;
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

        // クォータの確定と行の挿入は service が 1 つの txn で行う。ストレージのキーは
        // ここ（下の Err 枝）が持ち主のまま
        file_service::create_uploaded(
            &state.db,
            &state.drive_config,
            UploadedFile {
                file_id,
                tenant_id,
                user_id: auth.user_id,
                folder_id,
                name,
                mime_type,
                size: actual_size,
                content_hash,
                body,
                sync_task_links: auth.require_scope(Scope::WriteTask).is_ok(),
            },
        )
        .await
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
    let file = file_service::get(&state.db, tenant_id, id, auth.user_id).await?;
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
    let tasks = file_service::linked_tasks(&state.db, tenant_id, id, auth.user_id).await?;
    Ok(Json(DriveFileTasksResponse { tasks }))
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
        InvalidInputError,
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

    let updated = file_service::update(&state.db, tenant_id, id, auth.user_id, payload).await?;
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
        ContentGuard::IfMatch(if_match_values(&headers)),
    )
    .await?
    // If-Match の書き込みは追い越されない（None は flush だけが返す）
    .ok_or_else(|| AppError::Internal(anyhow::anyhow!("content write was skipped")))?;
    Ok(Json(saved.into()))
}

/// `If-Match` の値。ヘッダーが無ければ `None`、あれば UTF-8 として読めた値の列
/// （読めない値は入れないので、一致しない扱いになる）
fn if_match_values(headers: &HeaderMap) -> Option<Vec<String>> {
    let mut values = headers.get_all(header::IF_MATCH).iter().peekable();
    values.peek()?;
    Some(
        values
            .filter_map(|v| v.to_str().ok().map(str::to_string))
            .collect(),
    )
}

/// 本文を差し替え、版を残す。`None` は「flush が追い越されたので書かなかった」。
/// 呼び出し側は認可と MIME の検査を済ませておく（認可はロックの内側でやり直す）
pub(crate) async fn replace_file_content(
    state: &AppState,
    auth: &AuthUser,
    tenant_id: Uuid,
    id: Uuid,
    content: String,
    guard: ContentGuard,
) -> Result<Option<drive_files::Model>, AppError> {
    file_service::replace_content(
        &state.db,
        state.storage.as_ref(),
        &state.redis_client,
        &state.drive_config,
        ContentWriter {
            user_id: auth.user_id,
            sync_task_links: auth.require_scope(Scope::WriteTask).is_ok(),
        },
        tenant_id,
        id,
        content,
        guard,
    )
    .await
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

    file_service::delete(
        &state.db,
        state.storage.as_ref(),
        tenant_id,
        id,
        auth.user_id,
    )
    .await?;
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
    credentials: ReadCredentials,
    Path(id): Path<Uuid>,
    Query(query): Query<ContentQuery>,
    headers: HeaderMap,
    client_ip: ClientIp,
) -> Result<Response, AppError> {
    // 公開添付として読ませたか（匿名・非所属者）。読ませた本体はどこにも残させない
    let mut public_read = false;
    let file = if let Some(token) = query.token.as_deref().filter(|t| !t.is_empty()) {
        // 共有トークンの枝は既存の共有専用の枠だけを数える
        try_acquire_public_share_request(&state.redis_client, &client_ip.rate_limit_key(), token)
            .await?;
        let file = file_service::find(&state.db, id).await?;
        let allowed = match file.folder_id {
            Some(folder_id) => {
                folder_service::has_token_share(&state.db, folder_id, token, file.project_id)
                    .await?
            }
            None => false,
        };
        if !allowed {
            return Err(AppError::Forbidden);
        }
        file
    } else {
        match &credentials {
            ReadCredentials::Failed(_) => return Err(AppError::Unauthorized),
            ReadCredentials::Anonymous { client_key } => {
                service::public_access::try_acquire_public_read(&state.redis_client, client_key)
                    .await?;
                let file = file_service::find(&state.db, id).await?;
                if service::task_attachments::is_public_attachment(&state.db, &file).await? {
                    public_read = true;
                    file
                } else {
                    return Err(AppError::NotFound);
                }
            }
            ReadCredentials::Authenticated(auth) => {
                let file = file_service::find(&state.db, id).await?;
                public_read = authorize_authenticated_file_content(&state, &file, auth).await?;
                file
            }
        }
    };

    let etag = file_etag(&file);
    let last_modified = file
        .updated_at
        .with_timezone(&Utc)
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string();
    // 共有トークン（公開リンク）で取った本体は、どこにも残させない。トークンは URL に載るので、
    // 取り消した後に中継やブラウザのキャッシュから読めてはならない。
    // 権限で取った本体は、ブラウザにだけ保存させ（private）、使う前に必ず再検証させる（no-cache）。
    // 認可は ETag の判定より先に通るので、権限を外された後の再検証は 403 で止まる。
    // 公開添付として読ませた本体（匿名・認証済みの非所属者）は、公開を解除した後に写しで復元させない
    // （no_store_public_reads と同じ）
    let cache_control = if query.token.as_deref().is_some_and(|t| !t.is_empty()) {
        CACHE_CONTROL_SHARE_TOKEN
    } else if public_read {
        CACHE_CONTROL_PUBLIC_READ
    } else {
        CACHE_CONTROL_AUTHORIZED
    };
    let response = Response::builder()
        .header(header::ETAG, etag.as_str())
        .header(header::LAST_MODIFIED, last_modified)
        .header(header::CACHE_CONTROL, cache_control);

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
    let disposition = content_disposition(&file.name);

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

    Ok(Json(
        file_service::usage(&state.db, tenant_id, &state.drive_config).await?,
    ))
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
    headers: HeaderMap,
    client_ip: ClientIp,
    Path(tenant_id): Path<Uuid>,
    Json(payload): Json<UpdateQuotaRequest>,
) -> Result<Json<DriveUsageResponse>, AppError> {
    auth.require_scope(Scope::WriteTenant)?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;
    require_tenant_admin(&state.db, tenant_id, auth.user_id).await?;

    Ok(Json(
        file_service::set_quota(
            &state.db,
            tenant_id,
            auth.user_id,
            payload.quota_bytes,
            &state.drive_config,
            audit_origin(&headers, &client_ip),
        )
        .await?,
    ))
}

/// 権限（セッション・PAT）で取った本体の `Cache-Control`。
const CACHE_CONTROL_AUTHORIZED: &str = "private, no-cache";
/// 共有トークン（公開リンク）で取った本体の `Cache-Control`。
const CACHE_CONTROL_SHARE_TOKEN: &str = "private, no-store";
/// 匿名の公開読み取りで取った本体の `Cache-Control`。
const CACHE_CONTROL_PUBLIC_READ: &str = "no-store";

/// 本体の配信の `Content-Disposition`。
///
/// RFC 6266 §4.1 の形で、`filename` と `filename*` の両方を付ける。§4.3 のとおり、
/// `filename*` を解する受け手はそちらを使い、解さない受け手は `filename` を使う。
///
/// - `filename`: ASCII に落とした名前の quoted-string。非 ASCII は `_`。`\` と `"` は
///   quoted-pair（RFC 9110 §5.6.4）で前に `\` を付ける
/// - `filename*`: RFC 8187 §3.2（RFC 5987 §3.2 を置き換えた物）の ext-value。
///   `UTF-8''` に続け、attr-char 以外の byte を `%XX` にする
///
/// どちらも、制御の字は `_` に置き換える。名前の検めの前に保存された行に制御の字が
/// あっても、ヘッダーの値として正しく出せる（値はいつも ASCII の可視の字と空白だけになる）。
fn content_disposition(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| if c.is_control() { '_' } else { c })
        .collect();
    let mut fallback = String::with_capacity(name.len());
    for c in name.chars() {
        match c {
            '\\' | '"' => {
                fallback.push('\\');
                fallback.push(c);
            }
            ' '..='~' => fallback.push(c),
            _ => fallback.push('_'),
        }
    }
    let mut encoded = String::with_capacity(name.len() * 3);
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn content_disposition_carries_an_ascii_fallback_and_a_utf8_name() {
        assert_eq!(
            content_disposition("仕様.md"),
            "attachment; filename=\"__.md\"; filename*=UTF-8''%E4%BB%95%E6%A7%98.md"
        );
        assert_eq!(
            content_disposition("report 2026.pdf"),
            "attachment; filename=\"report 2026.pdf\"; filename*=UTF-8''report%202026.pdf"
        );
    }

    #[test]
    fn content_disposition_escapes_backslash_and_quote() {
        // `\` で終わる名前でも、閉じの `"` が escape されたように読まれない
        assert_eq!(
            content_disposition("foo\\"),
            "attachment; filename=\"foo\\\\\"; filename*=UTF-8''foo%5C"
        );
        assert_eq!(
            content_disposition("a\"b.txt"),
            "attachment; filename=\"a\\\"b.txt\"; filename*=UTF-8''a%22b.txt"
        );
    }

    #[test]
    fn content_disposition_replaces_control_characters_and_is_a_valid_header() {
        let value = content_disposition("a\u{1}b\tc\r\nd\u{7F}.txt");
        assert_eq!(
            value,
            "attachment; filename=\"a_b_c__d_.txt\"; filename*=UTF-8''a_b_c__d_.txt"
        );
        assert!(HeaderValue::from_str(&value).is_ok());
        for name in ["仕様.md", "foo\\", "a\"b", "\u{0}\u{1F}\u{85}"] {
            assert!(
                HeaderValue::from_str(&content_disposition(name)).is_ok(),
                "{name:?}"
            );
        }
    }

    #[test]
    fn if_match_values_is_none_without_header() {
        assert_eq!(if_match_values(&HeaderMap::new()), None);
    }

    #[test]
    fn if_match_values_collects_every_line() {
        let mut headers = HeaderMap::new();
        headers.append(header::IF_MATCH, HeaderValue::from_static("\"a\""));
        assert_eq!(if_match_values(&headers), Some(vec!["\"a\"".to_string()]));
        headers.append(header::IF_MATCH, HeaderValue::from_static("\"b\", \"c\""));
        assert_eq!(
            if_match_values(&headers),
            Some(vec!["\"a\"".to_string(), "\"b\", \"c\"".to_string()])
        );
    }

    #[test]
    fn if_match_values_drops_non_utf8_but_keeps_header_present() {
        let mut headers = HeaderMap::new();
        headers.append(header::IF_MATCH, HeaderValue::from_bytes(b"\xff").unwrap());
        // 空の列は「ヘッダーはあるがどれも一致しない」＝ 412 になる
        assert_eq!(if_match_values(&headers), Some(vec![]));
    }
}
