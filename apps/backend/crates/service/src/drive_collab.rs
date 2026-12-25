//! ドキュメントの共同編集の状態（Yjs）と、その中継（Redis pub/sub）。
//! 規則は docs/dev/design/document-collab.md。
//!
//! サーバーは Yjs の中身を読まない。届いた更新を番号（seq）を振って預かり、畳み、中継するだけ。
//! ファイル本文（Markdown）への書き出しはクライアントが flush で送る。

use crate::db_handle::DbConn;
use std::future::ready;

use chrono::Utc;
use common::cache::redis::RedisConnection;
use futures::{Stream, StreamExt};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection,
    EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, TransactionTrait,
    prelude::Uuid,
};
use serde::{Deserialize, Serialize};
use yrs::updates::decoder::Decode;
use yrs::{Doc, ReadTxn, StateVector, Transact, Update};

use crate::error::AppError;
use entity::{
    drive_file_collab, drive_file_collab_requests, drive_file_collab_updates, drive_files, tenants,
};
use payload::drive_files::file_etag;

/// 共同編集できる本文と、flush の Markdown の上限
pub const MAX_DOC_BYTES: usize = 1 << 20;
/// 1 回の更新の上限
pub const MAX_UPDATE_BYTES: usize = 512 << 10;
/// 状態と、まだ畳んでいない更新の合計の上限
pub const MAX_STATE_BYTES: usize = 8 << 20;
/// awareness 1 回の上限
pub const MAX_AWARENESS_BYTES: usize = 16 << 10;
/// 畳まずに預かる更新の件数の上限。届きそうなら、新しい更新を預かる前に畳む。
/// 状態の取得が読む更新の行も、この数までになる
pub const MAX_PENDING_UPDATES: u64 = 256;
/// 畳まずに預かる更新の大きさの上限（バイト）。超えそうなら、新しい更新を預かる前に畳む
pub const MAX_PENDING_BYTES: i64 = 1 << 20;
/// クライアント（`client_id`）ごとに残す、受理した要求の記録の数。クライアントが応答を待つ要求は
/// 8 個までで、`leave()` が並べて送ると受理の順（seq）が送信待ちの順と入れ替わる。待っている 1 つより
/// 新しい seq の記録は、先に並ぶ 7 個と後に並ぶ 7 個の 14 個までなので、16 個残せば消えない
pub const MAX_CLIENT_REQUESTS: u64 = 16;
// shortcut: 7 日より長く応答を待ったタブの再送は冪等にならない。必要になれば閉じたセッションを別の手段で見分ける
const REQUEST_TTL_DAYS: i64 = 7;

/// 更新の要求の識別。同じ `request_id` の再送は、同じファイル・epoch の中で 1 回だけ預かる
#[derive(Debug, Clone, Copy)]
pub struct UpdateRequest {
    pub request_id: Uuid,
    pub client_id: Uuid,
}

/// 「状態 + まだ畳んでいない更新」を 1 つに合わせたもの
#[derive(Debug, Clone)]
pub struct CollabState {
    pub epoch: Uuid,
    pub schema: i32,
    pub state: Vec<u8>,
    pub seq: i64,
    pub flushed_seq: i64,
}

/// flush でファイルへ書くと決まったときに、版へ移すもの
#[derive(Debug, Clone)]
pub struct FlushMark {
    /// flush の seq までの更新を送った人
    pub editor_ids: Vec<Uuid>,
    pub revision_id: Option<Uuid>,
    /// 版を作った後に行へ残す、seq より先の送り手（`editor_ids` の JSON）
    pub rest: serde_json::Value,
}

/// SSE で流すイベント。`kind` がイベント名になる
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CollabEvent {
    /// 受け付けた更新（`data` は base64）。受け手は `epoch` が手元と違えば当てない
    Update { epoch: Uuid, seq: i64, data: String },
    /// awareness の更新（`data` は base64）。保存しない
    Awareness { data: String },
    /// 状態が消えた（外部の本文更新）。受け手は状態を取り直す
    Reset,
}

impl CollabEvent {
    pub fn name(&self) -> &'static str {
        match self {
            CollabEvent::Update { .. } => "update",
            CollabEvent::Awareness { .. } => "awareness",
            CollabEvent::Reset => "reset",
        }
    }
}

/// Yjs の更新として読めるかを確かめる。読めなければ 400
pub fn validate_update(bytes: &[u8]) -> Result<(), AppError> {
    Update::decode_v1(bytes)
        .map(|_| ())
        .map_err(|_| AppError::BadRequestDetail("Yjs の更新として読めません".to_string()))
}

/// 状態に更新を畳む。型を宣言しない `Doc` に当てて符号化し直すので、消した内容は GC で落ちる
/// （`merge_updates_v1` は GC をせず、編集の総量で状態が増え続ける）。依存の欠けた更新も残る
fn merge(state: &[u8], updates: &[Vec<u8>]) -> Result<Vec<u8>, AppError> {
    if updates.is_empty() {
        return Ok(state.to_vec());
    }
    let broken = |e: &dyn std::fmt::Display| AppError::Internal(anyhow::anyhow!("yrs merge: {e}"));
    let doc = Doc::new();
    let mut txn = doc.transact_mut();
    for part in std::iter::once(state).chain(updates.iter().map(Vec::as_slice)) {
        let update = Update::decode_v1(part).map_err(|e| broken(&e))?;
        txn.apply_update(update).map_err(|e| broken(&e))?;
    }
    txn.commit();
    Ok(txn.encode_state_as_update_v1(&StateVector::default()))
}

/// まだ版に移していない更新の送り手。`.1` から `.2` までの seq の更新が、すべて `.0` の人のもの
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct EditorRun(Uuid, i64, i64);

// shortcut: flush が通らない文書で 64 回を超えて交互に書くと、まとめた後の部分 flush が
// その人を実際より早い版にも載せる。厳密さが要るなら上限を上げる
const MAX_EDITOR_RUNS: usize = 64;

/// `editor_ids` の JSON を読む。古い形（UUID だけの配列）は、どの flush にも載る `(id, 0, 0)` にする
fn parse_runs(json: &serde_json::Value) -> Vec<EditorRun> {
    let Some(items) = json.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            serde_json::from_value::<EditorRun>(item.clone())
                .ok()
                .or_else(|| {
                    serde_json::from_value::<Uuid>(item.clone())
                        .ok()
                        .map(|id| EditorRun(id, 0, 0))
                })
        })
        .collect()
}

/// seq の更新の送り手を足す。同じ人の続きなら最後の run を伸ばす
fn push_run(runs: &mut Vec<EditorRun>, user_id: Uuid, seq: i64) {
    match runs.last_mut() {
        Some(last) if last.0 == user_id && last.2 == seq - 1 => last.2 = seq,
        _ => runs.push(EditorRun(user_id, seq, seq)),
    }
    if runs.len() > MAX_EDITOR_RUNS {
        let mut merged: Vec<EditorRun> = Vec::new();
        for run in runs.drain(..) {
            match merged.iter_mut().find(|m| m.0 == run.0) {
                Some(m) => {
                    m.1 = m.1.min(run.1);
                    m.2 = m.2.max(run.2);
                }
                None => merged.push(run),
            }
        }
        *runs = merged;
    }
}

/// seq までの本文に入っている送り手と、その先に残る run に分ける
fn split_runs(runs: Vec<EditorRun>, seq: i64) -> (Vec<Uuid>, Vec<EditorRun>) {
    let mut editors = Vec::new();
    let mut rest = Vec::new();
    for run in runs {
        if run.1 <= seq && !editors.contains(&run.0) {
            editors.push(run.0);
        }
        if run.2 > seq {
            rest.push(EditorRun(run.0, run.1.max(seq + 1), run.2));
        }
    }
    (editors, rest)
}

/// 版が低いクライアントは 409。高ければ行の版を上げる（返り値が真）
fn check_schema(row: &drive_file_collab::Model, schema: i32) -> Result<bool, AppError> {
    if schema < row.schema {
        return Err(AppError::ConflictDetail(
            "エディタの版が古いです".to_string(),
        ));
    }
    Ok(schema > row.schema)
}

async fn pending_updates<C: ConnectionTrait>(
    conn: &C,
    file_id: Uuid,
) -> Result<Vec<Vec<u8>>, AppError> {
    Ok(drive_file_collab_updates::Entity::find()
        .filter(drive_file_collab_updates::Column::FileId.eq(file_id))
        .order_by_asc(drive_file_collab_updates::Column::Seq)
        .all(conn)
        .await?
        .into_iter()
        .map(|u| u.update)
        .collect())
}

async fn pending_count<C: ConnectionTrait>(conn: &C, file_id: Uuid) -> Result<u64, AppError> {
    Ok(drive_file_collab_updates::Entity::find()
        .filter(drive_file_collab_updates::Column::FileId.eq(file_id))
        .count(conn)
        .await?)
}

/// 畳んでいない更新を状態へ畳み、畳んだ行を返す。行の排他ロックの内側から呼ぶ。
/// Markdown への書き出しの成否とは関わらない（大きな文書でも畳む）
async fn compact_locked<C: ConnectionTrait>(
    txn: &C,
    row: drive_file_collab::Model,
) -> Result<drive_file_collab::Model, AppError> {
    let updates = pending_updates(txn, row.file_id).await?;
    if updates.is_empty() {
        return Ok(row);
    }
    let state = merge(&row.state, &updates)?;
    drive_file_collab_updates::Entity::delete_many()
        .filter(drive_file_collab_updates::Column::FileId.eq(row.file_id))
        .exec(txn)
        .await?;
    // 閉じたセッションの記録の掃除。畳む時だけ走らせる
    drive_file_collab_requests::Entity::delete_many()
        .filter(drive_file_collab_requests::Column::FileId.eq(row.file_id))
        .filter(
            drive_file_collab_requests::Column::CreatedAt
                .lt(Utc::now() - chrono::Duration::days(REQUEST_TTL_DAYS)),
        )
        .exec(txn)
        .await?;
    let mut active: drive_file_collab::ActiveModel = row.into();
    active.state = Set(state);
    active.pending_bytes = Set(0);
    active.updated_at = Set(Utc::now().into());
    Ok(active.update(txn).await?)
}

async fn compose<C: ConnectionTrait>(
    conn: &C,
    row: drive_file_collab::Model,
) -> Result<CollabState, AppError> {
    let updates = pending_updates(conn, row.file_id).await?;
    Ok(CollabState {
        state: merge(&row.state, &updates)?,
        epoch: row.epoch,
        schema: row.schema,
        seq: row.seq,
        flushed_seq: row.flushed_seq,
    })
}

/// 今の状態を返す。行は書き換えない
pub async fn load(
    db: &impl DbConn<Conn = DatabaseConnection>,
    file_id: Uuid,
) -> Result<Option<CollabState>, AppError> {
    let db = db.conn();
    // 件数の上限より前に溜まった更新（上限を設ける前の行）は、読む前に畳む。
    // 以後は預かる時に畳むので、取得が読む行は上限までになる
    if pending_count(db, file_id).await? > MAX_PENDING_UPDATES {
        let txn = db.begin().await?;
        if let Some(row) = drive_file_collab::Entity::find_by_id(file_id)
            .lock_exclusive()
            .one(&txn)
            .await?
        {
            compact_locked(&txn, row).await?;
        }
        txn.commit().await?;
    }
    let txn = db.begin().await?;
    // 畳む処理（行の排他ロック）と同時に読むと、古い状態と消えた後の更新を組み合わせてしまう
    let Some(row) = drive_file_collab::Entity::find_by_id(file_id)
        .lock_shared()
        .one(&txn)
        .await?
    else {
        return Ok(None);
    };
    let state = compose(&txn, row).await?;
    txn.commit().await?;
    Ok(Some(state))
}

/// 最初の状態を出す。ファイル行のロックの内側から呼ぶ。既にあれば出されたものを捨てて既存を返す
pub async fn init<C: ConnectionTrait>(
    txn: &C,
    file: &drive_files::Model,
    state: Vec<u8>,
    schema: i32,
    etag: &str,
) -> Result<CollabState, AppError> {
    validate_update(&state)?;
    if let Some(row) = drive_file_collab::Entity::find_by_id(file.id)
        .lock_exclusive()
        .one(txn)
        .await?
    {
        let row = if check_schema(&row, schema)? {
            let mut active: drive_file_collab::ActiveModel = row.into();
            active.schema = Set(schema);
            active.update(txn).await?
        } else {
            row
        };
        return compose(txn, row).await;
    }
    // 中継（Cloudflare）が弱めた `W/"..."` も同じ本文として扱う。本文の ETag は内容のハッシュなので弱い比較で足りる
    if etag.strip_prefix("W/").unwrap_or(etag) != file_etag(file) {
        return Err(AppError::ConflictDetail("本文が変わっています".to_string()));
    }
    if file.size as usize > MAX_DOC_BYTES || state.len() > MAX_STATE_BYTES {
        return Err(AppError::ContentTooLarge);
    }
    let now = Utc::now();
    let row = drive_file_collab::ActiveModel {
        file_id: Set(file.id),
        epoch: Set(Uuid::new_v4()),
        schema: Set(schema),
        state: Set(state),
        seq: Set(0),
        flushed_seq: Set(0),
        pending_bytes: Set(0),
        editor_ids: Set(serde_json::json!([])),
        revision_id: Set(None),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
    }
    .insert(txn)
    .await?;
    compose(txn, row).await
}

async fn lock_row<C: ConnectionTrait>(
    txn: &C,
    file_id: Uuid,
    epoch: Uuid,
) -> Result<drive_file_collab::Model, AppError> {
    let row = drive_file_collab::Entity::find_by_id(file_id)
        .lock_exclusive()
        .one(txn)
        .await?
        .ok_or_else(|| AppError::ConflictDetail("共同編集の状態がありません".to_string()))?;
    if row.epoch != epoch {
        return Err(AppError::ConflictDetail(
            "共同編集の状態が作り直されています".to_string(),
        ));
    }
    Ok(row)
}

/// 更新を預かり、振った番号と、新しく預かったか（真）を返す。`request` と同じ `request_id` を
/// 受理済みなら、預からずに最初に振った番号と偽を返す。ファイル行のロックと認可のやり直しの後に、
/// 同じトランザクションで呼ぶ。コミットと発行は呼び出し側が行う
pub async fn append_update<C: ConnectionTrait>(
    txn: &C,
    file_id: Uuid,
    epoch: Uuid,
    schema: i32,
    user_id: Uuid,
    update: Vec<u8>,
    request: Option<UpdateRequest>,
) -> Result<(i64, bool), AppError> {
    if update.len() > MAX_UPDATE_BYTES {
        return Err(AppError::ContentTooLarge);
    }
    validate_update(&update)?;
    let row = lock_row(txn, file_id, epoch).await?;
    // 行のロックの内側で見るので、同じ要求が同時に届いても後の方は先のコミットを待つ。
    // 受理済みの更新なので、スキーマと上限は見直さない
    if let Some(request) = request
        && let Some(done) =
            drive_file_collab_requests::Entity::find_by_id((file_id, request.request_id))
                .one(txn)
                .await?
    {
        return Ok((done.seq, false));
    }
    let raise = check_schema(&row, schema)?;
    // 畳まずに預かる件数か大きさが上限に届く、または合計の上限に届くなら、預かる前に畳む。
    // flush（Markdown への書き出し）が通らない大きな文書や、flush しない口からの更新でも溜まらない
    let incoming = update.len() as i64;
    let row = if row.pending_bytes > 0
        && (pending_count(txn, file_id).await? >= MAX_PENDING_UPDATES
            || row.pending_bytes + incoming > MAX_PENDING_BYTES
            || row.state.len() as i64 + row.pending_bytes + incoming > MAX_STATE_BYTES as i64)
    {
        compact_locked(txn, row).await?
    } else {
        row
    };
    let total = row.state.len() as i64 + row.pending_bytes + incoming;
    if total > MAX_STATE_BYTES as i64 {
        return Err(AppError::ContentTooLarge);
    }
    let seq = row.seq + 1;
    let mut editors = parse_runs(&row.editor_ids);
    push_run(&mut editors, user_id, seq);
    let pending = row.pending_bytes + update.len() as i64;
    drive_file_collab_updates::ActiveModel {
        file_id: Set(file_id),
        seq: Set(seq),
        update: Set(update),
    }
    .insert(txn)
    .await?;
    let mut active: drive_file_collab::ActiveModel = row.into();
    if raise {
        active.schema = Set(schema);
    }
    active.seq = Set(seq);
    active.pending_bytes = Set(pending);
    active.editor_ids = Set(serde_json::json!(editors));
    active.updated_at = Set(Utc::now().into());
    active.update(txn).await?;
    if let Some(request) = request {
        drive_file_collab_requests::ActiveModel {
            file_id: Set(file_id),
            request_id: Set(request.request_id),
            client_id: Set(request.client_id),
            seq: Set(seq),
            created_at: Set(Utc::now().into()),
        }
        .insert(txn)
        .await?;
        let of_client = || {
            drive_file_collab_requests::Entity::find()
                .filter(drive_file_collab_requests::Column::FileId.eq(file_id))
                .filter(drive_file_collab_requests::Column::ClientId.eq(request.client_id))
        };
        if let Some(oldest) = of_client()
            .order_by_desc(drive_file_collab_requests::Column::Seq)
            .offset(MAX_CLIENT_REQUESTS)
            .limit(1)
            .one(txn)
            .await?
        {
            drive_file_collab_requests::Entity::delete_many()
                .filter(drive_file_collab_requests::Column::FileId.eq(file_id))
                .filter(drive_file_collab_requests::Column::ClientId.eq(request.client_id))
                .filter(drive_file_collab_requests::Column::Seq.lte(oldest.seq))
                .exec(txn)
                .await?;
        }
    }
    Ok((seq, true))
}

/// まだ畳んでいない更新を状態へ畳む
pub async fn compact(
    db: &impl DbConn<Conn = DatabaseConnection>,
    file_id: Uuid,
    epoch: Uuid,
) -> Result<(), AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    let row = lock_row(&txn, file_id, epoch).await?;
    compact_locked(&txn, row).await?;
    txn.commit().await?;
    Ok(())
}

/// flush の番号を確かめて記録する。ファイル行のロックの内側から呼ぶ。
/// 既に同じか新しい番号が書かれていれば `None`（書かない）
pub async fn mark_flushed<C: ConnectionTrait>(
    txn: &C,
    file_id: Uuid,
    epoch: Uuid,
    schema: i32,
    seq: i64,
) -> Result<Option<FlushMark>, AppError> {
    let row = lock_row(txn, file_id, epoch).await?;
    let raise = check_schema(&row, schema)?;
    if seq > row.seq {
        return Err(AppError::BadRequestDetail(
            "seq が受け付けた更新より先です".to_string(),
        ));
    }
    if row.flushed_seq >= seq {
        return Ok(None);
    }
    // 行の `editor_ids` はここでは書かない。版を作らない flush では編集者を残す
    let (editor_ids, rest) = split_runs(parse_runs(&row.editor_ids), seq);
    let mark = FlushMark {
        editor_ids,
        revision_id: row.revision_id,
        rest: serde_json::json!(rest),
    };
    let mut active: drive_file_collab::ActiveModel = row.into();
    if raise {
        active.schema = Set(schema);
    }
    active.flushed_seq = Set(seq);
    active.update(txn).await?;
    Ok(Some(mark))
}

/// ファイル行をロックして書き込みの認可をやり直し、最初の状態を出す
pub async fn init_locked(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: Uuid,
    file_id: Uuid,
    user_id: Uuid,
    initial: Vec<u8>,
    schema: i32,
    etag: &str,
) -> Result<CollabState, AppError> {
    let db = db.conn();
    // ロックの順は tenants → drive_files → drive_file_collab（本文の更新と同じ）
    let txn = db.begin().await?;
    tenants::Entity::find_by_id(tenant_id)
        .lock_exclusive()
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    let locked = drive_files::Entity::find_by_id(file_id)
        .filter(drive_files::Column::TenantId.eq(tenant_id))
        .lock_exclusive()
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    crate::drive_files::authorize_write(&txn, &locked, user_id).await?;
    let collab = init(&txn, &locked, initial, schema, etag).await?;
    txn.commit().await?;
    Ok(collab)
}

/// ファイル行の共有ロックの内側で認可をやり直して更新を預かり、振った番号と、新しく預かったかを返す
#[allow(clippy::too_many_arguments)]
pub async fn append_update_locked(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: Uuid,
    file_id: Uuid,
    user_id: Uuid,
    epoch: Uuid,
    schema: i32,
    update: Vec<u8>,
    request: Option<UpdateRequest>,
) -> Result<(i64, bool), AppError> {
    let db = db.conn();
    // 状態が本文の定義元なので、flush と同じくファイル行のロックの内側で認可をやり直す。
    // 共有ロックで、更新どうしは待たせずにファイルの移動とだけ順番をつける
    let txn = db.begin().await?;
    let locked = drive_files::Entity::find_by_id(file_id)
        .filter(drive_files::Column::TenantId.eq(tenant_id))
        .lock_shared()
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    crate::drive_files::authorize_write(&txn, &locked, user_id).await?;
    let appended = append_update(&txn, file_id, epoch, schema, user_id, update, request).await?;
    txn.commit().await?;
    Ok(appended)
}

/// 本文が同じなら番号だけ進めて、ロックしたファイル行を返す（ファイルも版も変えない）。
/// 本文が違えば何も書かずに `None`
#[allow(clippy::too_many_arguments)]
pub async fn mark_flushed_if_unchanged(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: Uuid,
    file_id: Uuid,
    user_id: Uuid,
    content_hash: &str,
    epoch: Uuid,
    schema: i32,
    seq: i64,
) -> Result<Option<drive_files::Model>, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    let locked = drive_files::Entity::find_by_id(file_id)
        .filter(drive_files::Column::TenantId.eq(tenant_id))
        .lock_exclusive()
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    if locked.content_hash.as_deref() == Some(content_hash) {
        crate::drive_files::authorize_write(&txn, &locked, user_id).await?;
        mark_flushed(&txn, file_id, epoch, schema, seq).await?;
        txn.commit().await?;
        return Ok(Some(locked));
    }
    Ok(None)
}

/// 書き済みの番号。状態が無ければ 0
pub async fn flushed_seq(
    db: &impl DbConn<Conn = DatabaseConnection>,
    file_id: Uuid,
) -> Result<i64, AppError> {
    let db = db.conn();
    Ok(drive_file_collab::Entity::find_by_id(file_id)
        .one(db)
        .await?
        .map(|row| row.flushed_seq)
        .unwrap_or_default())
}

/// 版を作った・上書きした後に、版へ移した編集者を外し（`rest` だけを残し）て版を結ぶ
pub async fn after_revision<C: ConnectionTrait>(
    txn: &C,
    file_id: Uuid,
    revision_id: Uuid,
    rest: serde_json::Value,
) -> Result<(), AppError> {
    drive_file_collab::ActiveModel {
        file_id: Set(file_id),
        editor_ids: Set(rest),
        revision_id: Set(Some(revision_id)),
        ..Default::default()
    }
    .update(txn)
    .await?;
    Ok(())
}

/// 状態を消す。消した行があれば真
pub async fn discard<C: ConnectionTrait>(txn: &C, file_id: Uuid) -> Result<bool, AppError> {
    let res = drive_file_collab::Entity::delete_by_id(file_id)
        .exec(txn)
        .await?;
    Ok(res.rows_affected > 0)
}

fn channel(file_id: Uuid) -> String {
    format!("drive-collab:{file_id}")
}

pub async fn publish(
    redis: &RedisConnection,
    file_id: Uuid,
    event: &CollabEvent,
) -> anyhow::Result<()> {
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire: {e}"))?;
    let _: i64 = redis::cmd("PUBLISH")
        .arg(channel(file_id))
        .arg(serde_json::to_string(event)?)
        .query_async(&mut conn)
        .await?;
    Ok(())
}

/// 購読を済ませてから返す。返った後の発行は取りこぼさない。
/// Redis との接続が切れるとストリームは終わる（再購読はしない）。
pub async fn subscribe(
    redis: &RedisConnection,
    file_id: Uuid,
) -> anyhow::Result<impl Stream<Item = CollabEvent> + Send + use<>> {
    let mut pubsub = redis.conn.factory().get_async_pubsub().await?;
    pubsub.subscribe(channel(file_id)).await?;
    Ok(pubsub.into_on_message().filter_map(|msg| {
        ready(
            msg.get_payload::<String>()
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok()),
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collab_event_json_shape() {
        let epoch = Uuid::nil();
        let update = CollabEvent::Update {
            epoch,
            seq: 3,
            data: "AAE=".to_string(),
        };
        assert_eq!(
            serde_json::to_value(&update).unwrap(),
            serde_json::json!({"kind": "update", "epoch": epoch, "seq": 3, "data": "AAE="})
        );
        assert_eq!(update.name(), "update");
        assert_eq!(
            serde_json::to_value(CollabEvent::Awareness {
                data: "AQ==".to_string()
            })
            .unwrap(),
            serde_json::json!({"kind": "awareness", "data": "AQ=="})
        );
        assert_eq!(
            serde_json::to_value(CollabEvent::Reset).unwrap(),
            serde_json::json!({"kind": "reset"})
        );
        let back: CollabEvent = serde_json::from_str(r#"{"kind":"reset"}"#).unwrap();
        assert_eq!(back, CollabEvent::Reset);
    }

    #[test]
    fn parse_runs_reads_the_old_shape_as_due_at_any_flush() {
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let runs = parse_runs(&serde_json::json!([a, b, 7, [a, 3, 4]]));
        assert_eq!(
            runs,
            vec![EditorRun(a, 0, 0), EditorRun(b, 0, 0), EditorRun(a, 3, 4)]
        );
        for seq in [1, 100] {
            let (editors, rest) = split_runs(parse_runs(&serde_json::json!([a, b])), seq);
            assert_eq!(editors, vec![a, b]);
            assert!(rest.is_empty());
        }
        assert!(parse_runs(&serde_json::json!(null)).is_empty());
        // 書いた形をそのまま読み戻せる
        let json = serde_json::json!(vec![EditorRun(a, 3, 4)]);
        assert_eq!(json, serde_json::json!([[a, 3, 4]]));
        assert_eq!(parse_runs(&json), vec![EditorRun(a, 3, 4)]);
    }

    #[test]
    fn push_run_extends_the_same_sender_and_splits_on_another() {
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let mut runs = Vec::new();
        push_run(&mut runs, a, 1);
        push_run(&mut runs, a, 2);
        push_run(&mut runs, b, 3);
        push_run(&mut runs, a, 4);
        assert_eq!(
            runs,
            vec![EditorRun(a, 1, 2), EditorRun(b, 3, 3), EditorRun(a, 4, 4)]
        );
    }

    /// 上限ちょうどではまとめず、1 つ越えたときに人ごとの 1 つへまとめる
    #[test]
    fn push_run_merges_per_sender_past_the_limit() {
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let mut runs = Vec::new();
        for seq in 1..=MAX_EDITOR_RUNS as i64 {
            push_run(&mut runs, if seq % 2 == 1 { a } else { b }, seq);
        }
        assert_eq!(runs.len(), MAX_EDITOR_RUNS);
        push_run(&mut runs, a, 65);
        assert_eq!(runs, vec![EditorRun(a, 1, 65), EditorRun(b, 2, 64)]);
    }

    #[test]
    fn split_runs_boundaries() {
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let runs = vec![EditorRun(a, 3, 5), EditorRun(b, 6, 6)];
        let split = |seq| split_runs(runs.clone(), seq);
        assert_eq!(split(2), (vec![], runs.clone()));
        assert_eq!(
            split(3),
            (vec![a], vec![EditorRun(a, 4, 5), EditorRun(b, 6, 6)])
        );
        assert_eq!(split(5), (vec![a], vec![EditorRun(b, 6, 6)]));
        assert_eq!(split(6), (vec![a, b], vec![]));
        // 同じ人の run が 2 つ入っても 1 回だけ返す
        let twice = vec![EditorRun(a, 1, 1), EditorRun(b, 2, 2), EditorRun(a, 3, 3)];
        assert_eq!(split_runs(twice, 3), (vec![a, b], vec![]));
    }

    /// 入れて消した文字は畳んだ状態に残らない。残ると編集の総量で 8 MiB に届く
    #[test]
    fn merge_drops_deleted_content() {
        use yrs::{GetString, Text};
        let doc = Doc::new();
        let text = doc.get_or_insert_text("t");
        let empty = doc
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        let mut updates = Vec::new();
        // 入れる更新と、入れた分を 1 字だけ残して消す更新を別々に送る
        let mut send = |edit: &dyn Fn(&mut yrs::TransactionMut)| {
            let before = doc.transact().state_vector();
            edit(&mut doc.transact_mut());
            updates.push(doc.transact().encode_state_as_update_v1(&before));
        };
        for _ in 0..4 {
            send(&|txn| text.insert(txn, 0, &"x".repeat(64 * 1024)));
            send(&|txn| text.remove_range(txn, 0, 64 * 1024 - 1));
        }
        let merged = merge(&empty, &updates).unwrap();
        assert!(merged.len() < 1024, "畳んだ状態が {} バイト", merged.len());

        let back = Doc::new();
        let text = back.get_or_insert_text("t");
        back.transact_mut()
            .apply_update(Update::decode_v1(&merged).unwrap())
            .unwrap();
        assert_eq!(text.get_string(&back.transact()), "x".repeat(4));
    }

    #[test]
    fn broken_update_is_rejected() {
        assert!(validate_update(&[0xff, 0xff, 0xff]).is_err());
        // 空の更新（構造体 0・削除 0）は読める
        assert!(validate_update(&[0, 0]).is_ok());
    }
}
