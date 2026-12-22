//! ドキュメントの変更履歴（版）。ファイル本文を書くのと同じトランザクションで残す。
//! 規則は docs/dev/design/document-collab.md の「版」。

use crate::db_handle::DbConn;
use std::time::Duration;

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait,
    ActiveValue::Set,
    ColumnTrait, ConnectionTrait, EntityTrait, FromQueryResult, PaginatorTrait, QueryFilter,
    QueryOrder, QuerySelect,
    prelude::{DateTimeWithTimeZone, Expr, Uuid},
};

use crate::drive_collab::MAX_DOC_BYTES;
use crate::error::AppError;
use entity::drive_file_revisions;

/// 1 ファイルに残す版の上限。越えたら古い順に消す
pub const MAX_REVISIONS: u64 = 100;
/// 共同編集の flush が同じ版を上書きする窓の既定値
pub const ROLL_WINDOW: Duration = Duration::from_secs(10 * 60);

/// 版が 1 つも無いファイルへ初めて書くときの、書く前の本文
#[derive(Debug, Clone)]
pub struct Base {
    pub body: String,
    pub at: DateTimeWithTimeZone,
    pub editor: Uuid,
}

/// 一覧用（本文を読まない）
#[derive(Debug, Clone, FromQueryResult)]
pub struct RevisionMeta {
    pub id: Uuid,
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
    pub editor_ids: serde_json::Value,
    pub size: i64,
}

pub fn editor_ids(json: &serde_json::Value) -> Vec<Uuid> {
    serde_json::from_value(json.clone()).unwrap_or_default()
}

pub async fn has_any<C: ConnectionTrait>(conn: &C, file_id: Uuid) -> Result<bool, AppError> {
    Ok(drive_file_revisions::Entity::find()
        .filter(drive_file_revisions::Column::FileId.eq(file_id))
        .count(conn)
        .await?
        > 0)
}

/// 版に残せる本文か。NUL は TEXT に入らず、除くと戻したときに本文が変わるので版にしない
fn storable(body: &str) -> bool {
    body.len() <= MAX_DOC_BYTES && !body.contains('\0')
}

async fn insert<C: ConnectionTrait>(
    txn: &C,
    file_id: Uuid,
    body: String,
    editors: &[Uuid],
    at: DateTimeWithTimeZone,
) -> Result<Uuid, AppError> {
    let id = Uuid::new_v4();
    drive_file_revisions::ActiveModel {
        id: Set(id),
        file_id: Set(file_id),
        body: Set(body),
        editor_ids: Set(serde_json::json!(editors)),
        created_at: Set(at),
        updated_at: Set(at),
    }
    .insert(txn)
    .await?;
    Ok(id)
}

/// 書いた本文を版に残す。ファイル行のロックの内側から呼ぶ。
///
/// - `base`: 版が 1 つも無ければ、先に書く前の本文を版にする
/// - `roll`: 共同編集の flush が前回作った版。`window` 以内に作ったものなら上書きする
///
/// 本文が共同編集できる大きさ（1 MiB）を超えるか NUL を含むときは版にせず `None`。
pub async fn record<C: ConnectionTrait>(
    txn: &C,
    file_id: Uuid,
    body: &str,
    editors: &[Uuid],
    roll: Option<Uuid>,
    base: Option<Base>,
    window: Duration,
) -> Result<Option<Uuid>, AppError> {
    if !storable(body) {
        return Ok(None);
    }
    if let Some(base) = base
        && storable(&base.body)
        && !has_any(txn, file_id).await?
    {
        insert(txn, file_id, base.body, &[base.editor], base.at).await?;
    }
    let now: DateTimeWithTimeZone = Utc::now().into();
    let rolled = match roll {
        Some(id) => drive_file_revisions::Entity::find_by_id(id)
            .filter(drive_file_revisions::Column::FileId.eq(file_id))
            .one(txn)
            .await?
            .filter(|rev| {
                now.signed_duration_since(rev.created_at)
                    .to_std()
                    .is_ok_and(|age| age <= window)
            }),
        None => None,
    };
    let id = match rolled {
        Some(rev) => {
            let mut merged = editor_ids(&rev.editor_ids);
            for editor in editors {
                if !merged.contains(editor) {
                    merged.push(*editor);
                }
            }
            let id = rev.id;
            let mut active: drive_file_revisions::ActiveModel = rev.into();
            active.body = Set(body.to_string());
            active.editor_ids = Set(serde_json::json!(merged));
            active.updated_at = Set(now);
            active.update(txn).await?;
            id
        }
        None => insert(txn, file_id, body.to_string(), editors, now).await?,
    };
    prune(txn, file_id).await?;
    Ok(Some(id))
}

async fn prune<C: ConnectionTrait>(txn: &C, file_id: Uuid) -> Result<(), AppError> {
    let stale: Vec<Uuid> = drive_file_revisions::Entity::find()
        .select_only()
        .column(drive_file_revisions::Column::Id)
        .filter(drive_file_revisions::Column::FileId.eq(file_id))
        .order_by_desc(drive_file_revisions::Column::CreatedAt)
        .order_by_desc(drive_file_revisions::Column::Id)
        .offset(MAX_REVISIONS)
        .into_tuple()
        .all(txn)
        .await?;
    if !stale.is_empty() {
        drive_file_revisions::Entity::delete_many()
            .filter(drive_file_revisions::Column::Id.is_in(stale))
            .exec(txn)
            .await?;
    }
    Ok(())
}

/// 新しい順
pub async fn list<C: DbConn>(conn: &C, file_id: Uuid) -> Result<Vec<RevisionMeta>, AppError> {
    let conn = conn.conn();
    Ok(drive_file_revisions::Entity::find()
        .select_only()
        .column(drive_file_revisions::Column::Id)
        .column(drive_file_revisions::Column::CreatedAt)
        .column(drive_file_revisions::Column::UpdatedAt)
        .column(drive_file_revisions::Column::EditorIds)
        .column_as(Expr::cust("octet_length(body)::bigint"), "size")
        .filter(drive_file_revisions::Column::FileId.eq(file_id))
        .order_by_desc(drive_file_revisions::Column::CreatedAt)
        .order_by_desc(drive_file_revisions::Column::Id)
        .limit(MAX_REVISIONS)
        .into_model::<RevisionMeta>()
        .all(conn)
        .await?)
}

pub async fn get<C: DbConn>(
    conn: &C,
    file_id: Uuid,
    revision_id: Uuid,
) -> Result<Option<drive_file_revisions::Model>, AppError> {
    let conn = conn.conn();
    Ok(drive_file_revisions::Entity::find_by_id(revision_id)
        .filter(drive_file_revisions::Column::FileId.eq(file_id))
        .one(conn)
        .await?)
}
