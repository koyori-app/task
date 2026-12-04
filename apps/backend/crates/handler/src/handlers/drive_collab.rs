//! ドキュメントの共同編集（docs/dev/design/document-collab.md）。
//!
//! 入口はどれも本文の更新（`PUT .../content`）と同じ書き込みの認可を通す。読むだけの人は 403。

use std::{convert::Infallible, time::Duration};

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
    response::sse::{Event, KeepAlive, Sse},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures::{Stream, StreamExt};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect, TransactionTrait};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use uuid::Uuid;

use super::drive_files::{
    ContentGuard, authorize_file_write, load_tenant_file, replace_file_content,
};
use crate::{AppState, error::AppError, extractors::AuthUser, openapi::CrudErrors};
use entity::{drive_file_collab, drive_files, scopes::Scope, tenants};
use payload::drive_collab::*;
use payload::drive_files::DriveFileResponse;
use service::drive::is_editable_mime;
use service::drive_collab::{self, CollabEvent, CollabState, MAX_AWARENESS_BYTES, MAX_DOC_BYTES};

/// 本番の `/api` を中継する Bun は無通信 10 秒で接続を切るので、それより短くする。
const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(5);

/// 共同編集の入口の共通の認可（本文の更新と同じ検査）
async fn authorize(
    state: &AppState,
    auth: &AuthUser,
    tenant_id: Uuid,
    id: Uuid,
) -> Result<drive_files::Model, AppError> {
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
    ),
    responses(
        (status = 200, description = "共同編集の状態（無ければ `collab: null`）とファイルのメタデータ", body = CollabOpenResponse),
        (status = 400, description = "テキストとして編集できない MIME タイプです", body = crate::error::ServerError),
        CrudErrors,
    )
)]
pub async fn get_collab_state(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<CollabOpenResponse>, AppError> {
    let file = authorize(&state, &auth, tenant_id, id).await?;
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
    ),
    request_body = CollabInitRequest,
    responses(
        (status = 200, description = "共同編集の状態", body = CollabStateResponse),
        (status = 400, description = "Yjs の更新として読めません", body = crate::error::ServerError),
        (status = 409, description = "本文の ETag が変わっている、またはエディタの版が古い", body = crate::error::ServerError),
        (status = 413, description = "本文か状態が大きすぎます", body = crate::error::ServerError),
        CrudErrors,
    )
)]
pub async fn init_collab(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
    Json(payload): Json<CollabInitRequest>,
) -> Result<Json<CollabStateResponse>, AppError> {
    authorize(&state, &auth, tenant_id, id).await?;
    let initial = decode(&payload.state)?;
    // ロックの順は tenants → drive_files → drive_file_collab（本文の更新と同じ）
    let txn = state.db.begin().await?;
    tenants::Entity::find_by_id(tenant_id)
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
    authorize_file_write(&txn, &locked, &auth).await?;
    let collab = drive_collab::init(&txn, &locked, initial, payload.schema, &payload.etag).await?;
    txn.commit().await?;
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
    ),
    request_body = CollabUpdateRequest,
    responses(
        (status = 200, description = "振った番号", body = CollabUpdateResponse),
        (status = 400, description = "Yjs の更新として読めません", body = crate::error::ServerError),
        (status = 409, description = "状態が無い・作り直された、またはエディタの版が古い", body = crate::error::ServerError),
        (status = 413, description = "更新か状態が大きすぎます", body = crate::error::ServerError),
        CrudErrors,
    )
)]
pub async fn post_collab_update(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
    Json(payload): Json<CollabUpdateRequest>,
) -> Result<Json<CollabUpdateResponse>, AppError> {
    authorize(&state, &auth, tenant_id, id).await?;
    let update = decode(&payload.update)?;
    // 状態が本文の定義元なので、flush と同じくファイル行のロックの内側で認可をやり直す。
    // 共有ロックで、更新どうしは待たせずにファイルの移動とだけ順番をつける
    let txn = state.db.begin().await?;
    let locked = drive_files::Entity::find_by_id(id)
        .filter(drive_files::Column::TenantId.eq(tenant_id))
        .lock_shared()
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    authorize_file_write(&txn, &locked, &auth).await?;
    let seq = drive_collab::append_update(
        &txn,
        id,
        payload.epoch,
        payload.schema,
        auth.user_id,
        update,
    )
    .await?;
    txn.commit().await?;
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
    ),
    request_body = CollabAwarenessRequest,
    responses(
        (status = 204, description = "中継した"),
        (status = 400, description = "base64 として読めません", body = crate::error::ServerError),
        (status = 413, description = "awareness が大きすぎます", body = crate::error::ServerError),
        CrudErrors,
    )
)]
pub async fn post_collab_awareness(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
    Json(payload): Json<CollabAwarenessRequest>,
) -> Result<StatusCode, AppError> {
    authorize(&state, &auth, tenant_id, id).await?;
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

async fn flushed_seq(state: &AppState, id: Uuid) -> Result<i64, AppError> {
    Ok(drive_file_collab::Entity::find_by_id(id)
        .one(&state.db)
        .await?
        .map(|row| row.flushed_seq)
        .unwrap_or_default())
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
    ),
    request_body = CollabFlushRequest,
    responses(
        (status = 200, description = "今のファイルと書き済みの番号", body = CollabFlushResponse),
        (status = 400, description = "`seq` が受け付けた更新より先です", body = crate::error::ServerError),
        (status = 409, description = "状態が無い・作り直された、またはエディタの版が古い", body = crate::error::ServerError),
        (status = 413, description = "本文が大きすぎる、またはクォータを超えます", body = crate::error::ServerError),
        CrudErrors,
    )
)]
pub async fn flush_collab(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
    Json(payload): Json<CollabFlushRequest>,
) -> Result<Json<CollabFlushResponse>, AppError> {
    authorize(&state, &auth, tenant_id, id).await?;
    if payload.markdown.len() > MAX_DOC_BYTES {
        return Err(AppError::ContentTooLarge);
    }
    drive_collab::compact(&state.db, id, payload.epoch).await?;

    let hash = hex::encode(Sha256::digest(payload.markdown.as_bytes()));
    // 本文が同じなら番号だけ進める（ファイルも版も変えない）
    let txn = state.db.begin().await?;
    let locked = drive_files::Entity::find_by_id(id)
        .filter(drive_files::Column::TenantId.eq(tenant_id))
        .lock_exclusive()
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    if locked.content_hash.as_deref() == Some(hash.as_str()) {
        authorize_file_write(&txn, &locked, &auth).await?;
        drive_collab::mark_flushed(&txn, id, payload.epoch, payload.schema, payload.seq).await?;
        txn.commit().await?;
        return Ok(Json(CollabFlushResponse {
            file: locked.into(),
            flushed_seq: flushed_seq(&state, id).await?,
        }));
    }
    drop(txn);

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
        flushed_seq: flushed_seq(&state, id).await?,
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
        CrudErrors,
    )
)]
pub async fn stream_collab_events(
    State(state): State<AppState>,
    Extension(mut shutdown): Extension<watch::Receiver<bool>>,
    auth: AuthUser,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, AppError> {
    authorize(&state, &auth, tenant_id, id).await?;
    let messages = Box::pin(drive_collab::subscribe(&state.redis_client, id).await?);
    let period = state.drive_config.collab_reauth_interval;
    let interval = tokio::time::interval_at(tokio::time::Instant::now() + period, period);

    // 内容を流すので、接続中も認可をやり直す（メンバーから外された・ファイルが移された）
    let events = futures::stream::unfold(
        (messages, interval, state, auth),
        move |(mut messages, mut interval, state, auth)| async move {
            loop {
                tokio::select! {
                    message = messages.next() => {
                        let event = message?;
                        let data = serde_json::to_string(&event).ok()?;
                        let sse = Event::default().event(event.name()).data(data);
                        return Some((Ok(sse), (messages, interval, state, auth)));
                    }
                    _ = interval.tick() => {
                        if authorize(&state, &auth, tenant_id, id).await.is_err() {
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
        // 終わらない応答が残ると graceful shutdown が完了せず、ワーカーの停止まで進まない
        .take_until(async move {
            let _ = shutdown.wait_for(|stop| *stop).await;
        });

    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(KEEP_ALIVE_INTERVAL)))
}
