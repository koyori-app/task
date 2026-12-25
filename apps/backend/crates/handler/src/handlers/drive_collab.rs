//! ドキュメントの共同編集（docs/dev/design/document-collab.md）。
//!
//! 入口はどれも本文の更新（`PUT .../content`）と同じ書き込みの認可を通す。読むだけの人は 403。

use std::{convert::Infallible, time::Duration};

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::sse::{Event, KeepAlive, Sse},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures::{Stream, StreamExt};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use uuid::Uuid;

use super::drive_files::{
    ContentGuard, authorize_file_write, load_tenant_file, replace_file_content,
};
use crate::{AppState, error::AppError, extractors::AuthUser, openapi::CrudErrors};
use entity::{drive_files, scopes::Scope};
use payload::drive_collab::*;
use payload::drive_files::DriveFileResponse;
use service::drive::is_editable_mime;
use service::drive_collab::{self, CollabEvent, CollabState, MAX_AWARENESS_BYTES, MAX_DOC_BYTES};

/// 本番の `/api` を中継する Bun は無通信 10 秒で接続を切るので、それより短くする。
const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(5);

/// 共同編集のセッションを作った利用者の ID。フロントエンドが全部の要求に付ける
const COLLAB_USER_HEADER: &str = "x-collab-user";

/// 403 の `message`。フロントエンドはこれで、権限の喪失と見分ける
const COLLAB_USER_MISMATCH: &str = "collab-user-mismatch";

/// 共同編集の入口の共通の認可（本文の更新と同じ検査）
///
/// `X-Collab-User` があれば、認可より先に認証した利用者と比べる。サインインし直して利用者が
/// 替わった後に、前の利用者のセッションの送信待ちが別人の編集として入らないようにする。
/// 書けない・見えない文書でも同じ応答にするので、先に比べる。ヘッダーの無い要求
/// （トークン・Bot・古いフロントエンド）は比べない
async fn authorize(
    state: &AppState,
    auth: &AuthUser,
    headers: &HeaderMap,
    tenant_id: Uuid,
    id: Uuid,
) -> Result<drive_files::Model, AppError> {
    if let Some(value) = headers.get(COLLAB_USER_HEADER) {
        let user = value.to_str().ok().and_then(|v| v.parse::<Uuid>().ok());
        if user != Some(auth.user_id) {
            return Err(AppError::ForbiddenDetail(COLLAB_USER_MISMATCH.to_string()));
        }
    }
    auth.require_scope(Scope::WriteDrive)?;
    auth.ensure_tenant_access(state, tenant_id, None).await?;
    let file = load_tenant_file(state, tenant_id, id).await?;
    authorize_file_write(&state.db, &file, auth).await?;
    if !is_editable_mime(&file.mime_type) {
        return Err(AppError::BadRequestDetail(format!(
            "テキストとして編集できない MIME タイプです: {}",
            file.mime_type
        )));
    }
    Ok(file)
}

fn decode(value: &str) -> Result<Vec<u8>, AppError> {
    STANDARD
        .decode(value)
        .map_err(|_| AppError::BadRequestDetail("base64 として読めません".to_string()))
}

fn state_response(state: CollabState) -> CollabStateResponse {
    CollabStateResponse {
        epoch: state.epoch,
        schema: state.schema,
        state: STANDARD.encode(&state.state),
        seq: state.seq,
        flushed_seq: state.flushed_seq,
    }
}

#[utoipa::path(
    get,
    path = "/files/{id}/collab",
    tag = "Drive Files",
    summary = "ドキュメントの共同編集の状態を取得",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("id" = Uuid, Path, description = "ファイルID"),
        ("X-Collab-User" = Option<Uuid>, Header, description = "この要求を出した共同編集のセッションの利用者。認証した利用者と違えば 403"),
    ),
    responses(
        (status = 200, description = "共同編集の状態（無ければ `collab: null`）とファイルのメタデータ", body = CollabOpenResponse),
        (status = 400, description = "テキストとして編集できない MIME タイプです", body = crate::error::ServerError),
        CrudErrors,
        (status = 403, description = "この操作は許可されていません。`X-Collab-User` が認証した利用者と違う（`collab-user-mismatch`）", body = crate::error::ServerError),
    )
)]
pub async fn get_collab_state(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Result<Json<CollabOpenResponse>, AppError> {
    let file = authorize(&state, &auth, &headers, tenant_id, id).await?;
    let collab = drive_collab::load(&state.db, id).await?;
    Ok(Json(CollabOpenResponse {
        collab: collab.map(state_response),
        file: file.into(),
    }))
}

#[utoipa::path(
    post,
    path = "/files/{id}/collab",
    tag = "Drive Files",
    summary = "ドキュメントの共同編集の最初の状態を出す",
    description = "状態が既にあれば、出されたものを捨てて既存を返す。",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("id" = Uuid, Path, description = "ファイルID"),
        ("X-Collab-User" = Option<Uuid>, Header, description = "この要求を出した共同編集のセッションの利用者。認証した利用者と違えば 403"),
    ),
    request_body = CollabInitRequest,
    responses(
        (status = 200, description = "共同編集の状態", body = CollabStateResponse),
        (status = 400, description = "Yjs の更新として読めません", body = crate::error::ServerError),
        (status = 409, description = "本文の ETag が変わっている、またはエディタの版が古い", body = crate::error::ServerError),
        (status = 413, description = "本文か状態が大きすぎます", body = crate::error::ServerError),
        CrudErrors,
        (status = 403, description = "この操作は許可されていません。`X-Collab-User` が認証した利用者と違う（`collab-user-mismatch`）", body = crate::error::ServerError),
    )
)]
pub async fn init_collab(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(payload): Json<CollabInitRequest>,
) -> Result<Json<CollabStateResponse>, AppError> {
    authorize(&state, &auth, &headers, tenant_id, id).await?;
    let initial = decode(&payload.state)?;
    let collab = drive_collab::init_locked(
        &state.db,
        tenant_id,
        id,
        auth.user_id,
        initial,
        payload.schema,
        &payload.etag,
    )
    .await?;
    Ok(Json(state_response(collab)))
}

#[utoipa::path(
    post,
    path = "/files/{id}/collab/updates",
    tag = "Drive Files",
    summary = "ドキュメントの共同編集の更新を送る",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("id" = Uuid, Path, description = "ファイルID"),
        ("X-Collab-User" = Option<Uuid>, Header, description = "この要求を出した共同編集のセッションの利用者。認証した利用者と違えば 403"),
    ),
    request_body = CollabUpdateRequest,
    responses(
        (status = 200, description = "振った番号（同じ `request_id` の再送には、最初に振った番号）", body = CollabUpdateResponse),
        (status = 400, description = "Yjs の更新として読めません", body = crate::error::ServerError),
        (status = 409, description = "状態が無い・作り直された、またはエディタの版が古い", body = crate::error::ServerError),
        (status = 413, description = "更新か状態が大きすぎます", body = crate::error::ServerError),
        CrudErrors,
        (status = 403, description = "この操作は許可されていません。`X-Collab-User` が認証した利用者と違う（`collab-user-mismatch`）", body = crate::error::ServerError),
    )
)]
pub async fn post_collab_update(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(payload): Json<CollabUpdateRequest>,
) -> Result<Json<CollabUpdateResponse>, AppError> {
    authorize(&state, &auth, &headers, tenant_id, id).await?;
    let update = decode(&payload.update)?;
    let request = payload
        .request_id
        .zip(payload.client_id)
        .map(|(request_id, client_id)| drive_collab::UpdateRequest {
            request_id,
            client_id,
        });
    let (seq, appended) = drive_collab::append_update_locked(
        &state.db,
        tenant_id,
        id,
        auth.user_id,
        payload.epoch,
        payload.schema,
        update,
        request,
    )
    .await?;
    if !appended {
        // 最初の受理が中継済み。中継に失敗していても、受け手は欠番で取り直す
        return Ok(Json(CollabUpdateResponse { seq }));
    }
    let event = CollabEvent::Update {
        epoch: payload.epoch,
        seq,
        data: payload.update,
    };
    if let Err(e) = drive_collab::publish(&state.redis_client, id, &event).await {
        // 受け手は seq の欠番で状態を取り直す
        tracing::warn!(file_id = %id, error = %e, "drive collab update publish failed");
    }
    Ok(Json(CollabUpdateResponse { seq }))
}

#[utoipa::path(
    post,
    path = "/files/{id}/collab/awareness",
    tag = "Drive Files",
    summary = "ドキュメントの共同編集の awareness（カーソル等）を中継する",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("id" = Uuid, Path, description = "ファイルID"),
        ("X-Collab-User" = Option<Uuid>, Header, description = "この要求を出した共同編集のセッションの利用者。認証した利用者と違えば 403"),
    ),
    request_body = CollabAwarenessRequest,
    responses(
        (status = 204, description = "中継した"),
        (status = 400, description = "base64 として読めません", body = crate::error::ServerError),
        (status = 413, description = "awareness が大きすぎます", body = crate::error::ServerError),
        CrudErrors,
        (status = 403, description = "この操作は許可されていません。`X-Collab-User` が認証した利用者と違う（`collab-user-mismatch`）", body = crate::error::ServerError),
    )
)]
pub async fn post_collab_awareness(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(payload): Json<CollabAwarenessRequest>,
) -> Result<StatusCode, AppError> {
    authorize(&state, &auth, &headers, tenant_id, id).await?;
    if decode(&payload.update)?.len() > MAX_AWARENESS_BYTES {
        return Err(AppError::ContentTooLarge);
    }
    let event = CollabEvent::Awareness {
        data: payload.update,
    };
    if let Err(e) = drive_collab::publish(&state.redis_client, id, &event).await {
        tracing::warn!(file_id = %id, error = %e, "drive collab awareness publish failed");
    }
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/files/{id}/collab/flush",
    tag = "Drive Files",
    summary = "ドキュメントの共同編集の内容をファイル本文へ書く",
    description = "`seq` が書き済みの番号より新しいときだけ書く。本文が変わっていなければファイルも版も変えない。",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("id" = Uuid, Path, description = "ファイルID"),
        ("X-Collab-User" = Option<Uuid>, Header, description = "この要求を出した共同編集のセッションの利用者。認証した利用者と違えば 403"),
    ),
    request_body = CollabFlushRequest,
    responses(
        (status = 200, description = "今のファイルと書き済みの番号", body = CollabFlushResponse),
        (status = 400, description = "`seq` が受け付けた更新より先です", body = crate::error::ServerError),
        (status = 409, description = "状態が無い・作り直された、またはエディタの版が古い", body = crate::error::ServerError),
        (status = 413, description = "Markdown が 1 MiB を超える（`document-too-large`）、またはクォータか要求の大きさの上限を超えます（`content-too-large`）", body = crate::error::ServerError),
        CrudErrors,
        (status = 403, description = "この操作は許可されていません。`X-Collab-User` が認証した利用者と違う（`collab-user-mismatch`）", body = crate::error::ServerError),
    )
)]
pub async fn flush_collab(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(payload): Json<CollabFlushRequest>,
) -> Result<Json<CollabFlushResponse>, AppError> {
    authorize(&state, &auth, &headers, tenant_id, id).await?;
    // 状態は、本文へ書き出せるかに関わらず畳む。先に長さで断ると、1 MiB を超えた文書の
    // 更新が畳まれずに溜まり続ける
    drive_collab::compact(&state.db, id, payload.epoch).await?;
    if payload.markdown.len() > MAX_DOC_BYTES {
        return Err(AppError::ContentTooLargeDetail(
            DOCUMENT_TOO_LARGE.to_string(),
        ));
    }

    let hash = hex::encode(Sha256::digest(payload.markdown.as_bytes()));
    // 本文が同じなら番号だけ進める（ファイルも版も変えない）
    if let Some(locked) = drive_collab::mark_flushed_if_unchanged(
        &state.db,
        tenant_id,
        id,
        auth.user_id,
        &hash,
        payload.epoch,
        payload.schema,
        payload.seq,
    )
    .await?
    {
        return Ok(Json(CollabFlushResponse {
            file: locked.into(),
            flushed_seq: drive_collab::flushed_seq(&state.db, id).await?,
        }));
    }

    let file = match replace_file_content(
        &state,
        &auth,
        tenant_id,
        id,
        payload.markdown,
        ContentGuard::CollabFlush {
            epoch: payload.epoch,
            schema: payload.schema,
            seq: payload.seq,
        },
    )
    .await?
    {
        Some(file) => file,
        // 新しい番号の flush が先に書いている
        None => load_tenant_file(&state, tenant_id, id).await?,
    };
    Ok(Json(CollabFlushResponse {
        file: DriveFileResponse::from(file),
        flushed_seq: drive_collab::flushed_seq(&state.db, id).await?,
    }))
}

#[utoipa::path(
    get,
    path = "/files/{id}/collab/events",
    tag = "Drive Files",
    summary = "ドキュメントの共同編集を購読（SSE）",
    description = "`update`（data は `{\"kind\":\"update\",\"seq\":n,\"data\":\"<base64>\"}`）・`awareness`・`reset` を流す。接続中も一定の間隔で認可をやり直し、通らなければ切る。",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("id" = Uuid, Path, description = "ファイルID"),
    ),
    responses(
        (status = 200, description = "共同編集のイベント", content_type = "text/event-stream", body = String),
        (status = 429, description = "利用者の SSE の同時接続が上限（`SSE_MAX_CONNECTIONS_PER_USER`）に達している", body = crate::error::ServerError),
        CrudErrors,
    )
)]
pub async fn stream_collab_events(
    State(state): State<AppState>,
    Extension(mut shutdown): Extension<watch::Receiver<bool>>,
    auth: AuthUser,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, AppError> {
    authorize(&state, &auth, &headers, tenant_id, id).await?;
    // 枠は応答の stream に持たせる。切断・終了・停止で stream が落ちると数が戻る
    let permit = state
        .sse_limiter
        .try_acquire(auth.user_id)
        .ok_or(AppError::TooManyRequests)?;
    let messages = Box::pin(drive_collab::subscribe(&state.sse_hub, id).await?);
    let period = state.drive_config.collab_reauth_interval;
    let interval = tokio::time::interval_at(tokio::time::Instant::now() + period, period);

    // 内容を流すので、接続中も認可をやり直す（メンバーから外された・ファイルが移された）
    let events = futures::stream::unfold(
        (messages, interval, state, auth, headers),
        move |(mut messages, mut interval, state, auth, headers)| async move {
            loop {
                tokio::select! {
                    message = messages.next() => {
                        let event = message?;
                        let data = serde_json::to_string(&event).ok()?;
                        let sse = Event::default().event(event.name()).data(data);
                        return Some((Ok(sse), (messages, interval, state, auth, headers)));
                    }
                    _ = interval.tick() => {
                        if authorize(&state, &auth, &headers, tenant_id, id).await.is_err() {
                            return None;
                        }
                    }
                }
            }
        },
    );
    // 最初のバイトまで応答を溜める中継（frontend の /api など）があると、キープアライブまで
    // ブラウザの接続が開かず、編集を始められない。つないだらすぐにコメントを 1 つ流す
    let stream = futures::stream::once(async { Ok(Event::default().comment("connected")) })
        .chain(events)
        .map(move |event| {
            let _permit = &permit;
            event
        })
        // 終わらない応答が残ると graceful shutdown が完了せず、ワーカーの停止まで進まない
        .take_until(async move {
            let _ = shutdown.wait_for(|stop| *stop).await;
        });

    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(KEEP_ALIVE_INTERVAL)))
}
