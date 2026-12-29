//! Drive のファイルのユースケース（一覧・アップロードの確定・更新・本文差し替え・削除・クォータ）。

use crate::db_handle::DbConn;
use std::collections::{HashMap, HashSet};

use bytes::Bytes;
use chrono::Utc;
use common::cache::redis::RedisConnection;
use entity::tenant_members::TenantRole;
use entity::{drive_files, project_statuses, projects, task_attachments, tasks, tenants};
use futures::StreamExt;
use payload::drive_files::{
    DriveFileSort, DriveFileTaskLink, DriveUsageResponse, ListFilesQuery, UpdateFileRequest,
    etag_matches, file_etag,
};
use payload::my_tasks::{MyTaskProjectInfo, MyTaskStatusInfo};
use sea_orm::prelude::Uuid;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection,
    EntityTrait, JoinType, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, QueryTrait,
    RelationTrait, TransactionSession, TransactionTrait,
};
use sha2::{Digest, Sha256};

use crate::access::{can_access_project, visible_among_projects};
use crate::audit::{self, AuditOrigin};
use crate::drive::{
    DriveConfig, current_storage_type, effective_quota, lock_tenant_drive, tenant_used_bytes,
};
use crate::drive_collab::{self, CollabEvent, MAX_DOC_BYTES};
use crate::drive_folders;
use crate::drive_revisions;
use crate::drive_task_links::{sync_body_links, unlink_body_outside_project};
use crate::error::AppError;
use crate::storage::{ByteStream, StorageBackend, StorageError};
use crate::tenant_icon::lock_tenant_as;

const MAX_LIST_LIMIT: u32 = 200;

fn list_limit(limit: u32) -> u32 {
    limit.clamp(1, MAX_LIST_LIMIT)
}

/// テナントの中のファイルを読む。ロックを取ったあとに読み直す経路では txn を渡す。
pub async fn find_in_tenant<C: DbConn>(
    conn: &C,
    tenant_id: Uuid,
    file_id: Uuid,
) -> Result<drive_files::Model, AppError> {
    let conn = conn.conn();
    drive_files::Entity::find_by_id(file_id)
        .filter(drive_files::Column::TenantId.eq(tenant_id))
        .one(conn)
        .await?
        .ok_or(AppError::NotFound)
}

/// テナントで絞らずにファイルを読む（URL に tenant_id を含まない配信の経路用）。
pub async fn find<C: DbConn>(conn: &C, file_id: Uuid) -> Result<drive_files::Model, AppError> {
    let conn = conn.conn();
    drive_files::Entity::find_by_id(file_id)
        .one(conn)
        .await?
        .ok_or(AppError::NotFound)
}

/// プロジェクトファイルのメタデータ読み取り権限を確認する。
/// project_id が NULL（テナントレベルファイル）は常に許可。
/// プロジェクトファイルは、そのプロジェクトに入れる人とフォルダ共有受信者のみ許可。
pub async fn authorize_read<C: DbConn>(
    conn: &C,
    file: &drive_files::Model,
    user_id: Uuid,
) -> Result<(), AppError> {
    let conn = conn.conn();
    let Some(project_id) = file.project_id else {
        return Ok(());
    };
    if can_access_project(conn, file.tenant_id, project_id, user_id).await? {
        return Ok(());
    }
    if let Some(folder_id) = file.folder_id
        && drive_folders::has_user_share(conn, folder_id, user_id, file.project_id).await?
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
pub async fn authorize_write<C: DbConn>(
    conn: &C,
    file: &drive_files::Model,
    user_id: Uuid,
) -> Result<(), AppError> {
    let conn = conn.conn();
    let Some(project_id) = file.project_id else {
        return Ok(());
    };
    if can_access_project(conn, file.tenant_id, project_id, user_id).await? {
        return Ok(());
    }
    Err(AppError::Forbidden)
}

/// ファイルの一覧と、絞り込み後の総数。
pub async fn list<C: DbConn>(
    conn: &C,
    tenant_id: Uuid,
    user_id: Uuid,
    query: &ListFilesQuery,
) -> Result<(Vec<drive_files::Model>, u64), AppError> {
    let conn = conn.conn();
    let limit = list_limit(query.limit);

    // フォルダ指定時: そのフォルダがプロジェクト配下なら ACL を確認する
    if let Some(folder_id) = query.folder_id {
        let folder = drive_folders::find_in_tenant(conn, tenant_id, folder_id).await?;
        if let Some(project_id) = folder.project_id
            && !can_access_project(conn, tenant_id, project_id, user_id).await?
            && !drive_folders::has_user_share(conn, folder_id, user_id, folder.project_id).await?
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

    let total = selector.clone().count(conn).await?;
    let files = selector
        .offset(query.offset as u64)
        .limit(limit as u64)
        .all(conn)
        .await?;
    Ok((files, total))
}

pub async fn get<C: DbConn>(
    conn: &C,
    tenant_id: Uuid,
    file_id: Uuid,
    user_id: Uuid,
) -> Result<drive_files::Model, AppError> {
    let conn = conn.conn();
    let file = find_in_tenant(conn, tenant_id, file_id).await?;
    authorize_read(conn, &file, user_id).await?;
    Ok(file)
}

/// ファイルに結び付いたタスク（手動の添付と本文から抽出した参照）。
/// 呼び出し側が入れないプロジェクトのタスクは含めない。
pub async fn linked_tasks<C: DbConn>(
    conn: &C,
    tenant_id: Uuid,
    file_id: Uuid,
    user_id: Uuid,
) -> Result<Vec<DriveFileTaskLink>, AppError> {
    let conn = conn.conn();
    let file = find_in_tenant(conn, tenant_id, file_id).await?;
    authorize_read(conn, &file, user_id).await?;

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
        .all(conn)
        .await?
        .into_iter()
        .map(|p| (p.id, p))
        .collect();
    let visible: HashSet<Uuid> = {
        let candidates: Vec<projects::Model> = projects.values().cloned().collect();
        visible_among_projects(conn, tenant_id, &candidates, user_id).await?
    };
    if visible.is_empty() {
        return Ok(Vec::new());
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
        .all(conn)
        .await?;

    Ok(rows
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
        .collect())
}

/// [`linked_tasks`] が読む一行（添付・タスク・状態の、表示に要る列だけ）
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

pub async fn find_tenant<C: DbConn>(conn: &C, tenant_id: Uuid) -> Result<tenants::Model, AppError> {
    let conn = conn.conn();
    tenants::Entity::find_by_id(tenant_id)
        .one(conn)
        .await?
        .ok_or(AppError::NotFound)
}

/// クォータ事前チェック（既に上限に達していれば即拒否）
pub async fn ensure_quota_not_reached<C: DbConn>(
    conn: &C,
    tenant: &tenants::Model,
    config: &DriveConfig,
) -> Result<(), AppError> {
    let conn = conn.conn();
    let used = tenant_used_bytes(conn, tenant.id).await?;
    if let Some(q) = effective_quota(tenant, config)
        && used >= q
    {
        return Err(AppError::ContentTooLarge);
    }
    Ok(())
}

/// ストレージへ流し終えたアップロード。行の確定に要る値だけを持つ
pub struct UploadedFile {
    pub file_id: Uuid,
    pub tenant_id: Uuid,
    pub user_id: Uuid,
    pub folder_id: Option<Uuid>,
    pub name: String,
    pub mime_type: String,
    pub size: u64,
    pub content_hash: String,
    pub body: Vec<u8>,
    /// 呼び出し側が write:task を持つか（本文からのタスク参照の結び付けに要る）
    pub sync_task_links: bool,
}

/// アップロードしたファイルの行を確定する。ストレージには触らない
/// （失敗時のキーの後始末は呼び出し側が持つ）。
pub async fn create_uploaded<C: DbConn<Conn: TransactionTrait>>(
    db: &C,
    config: &DriveConfig,
    uploaded: UploadedFile,
) -> Result<drive_files::Model, AppError> {
    let db = db.conn();
    let UploadedFile {
        file_id,
        tenant_id,
        user_id,
        folder_id,
        name,
        mime_type,
        size: actual_size,
        content_hash,
        body,
        sync_task_links,
    } = uploaded;

    // テナント行を FOR UPDATE でロックしてクォータ確定チェックと INSERT をアトミックに実行。
    // 並行アップロードが同時にクォータチェックを通過してしまう競合を防ぐ。
    let now = Utc::now();
    let txn = db.begin().await?;
    // 階層の読みと挿入を直列化する。ロックの外で読むと、アップロード中に
    // フォルダが別プロジェクトへ移動していても古い project_id で入り、
    // 配下の同期が終わった後の行として残ってしまう
    lock_tenant_drive(&txn, tenant_id).await?;
    let folder_project_id = if let Some(fid) = folder_id {
        let folder = drive_folders::find_in_tenant(&txn, tenant_id, fid).await?;
        drive_folders::require_project_write(&txn, tenant_id, folder.project_id, user_id).await?;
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
    if let Some(q) = effective_quota(&tenant_q, config)
        && used_now.saturating_add(actual_size as i64) > q
    {
        return Err(AppError::ContentTooLarge);
    }
    crate::drive::validate_entry_name(&name)?;
    let model = drive_files::ActiveModel {
        id: Set(file_id),
        name: Set(name),
        size: Set(actual_size as i64),
        mime_type: Set(mime_type),
        storage_type: Set(current_storage_type()),
        storage_key: Set(file_id.to_string()),
        tenant_id: Set(tenant_id),
        project_id: Set(folder_project_id),
        uploader_id: Set(user_id),
        folder_id: Set(folder_id),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        content_hash: Set(Some(content_hash)),
    };
    let saved = model.insert(&txn).await?;
    let text = String::from_utf8_lossy(&body);
    // 本文の索引は Drive の中の書き込みなので、write:task に依らず作る
    crate::drive_sections::reindex(&txn, &saved, &text).await?;
    // 結び付けは task_attachments への書き込み。手動添付と同じく write:task が無ければ触れない
    if sync_task_links {
        sync_body_links(&txn, &saved, user_id, &text).await?;
    }
    txn.commit().await?;
    Ok(saved)
}

/// 名前の変更とフォルダの移動。
pub async fn update<C: DbConn<Conn: TransactionTrait>>(
    db: &C,
    tenant_id: Uuid,
    file_id: Uuid,
    user_id: Uuid,
    payload: UpdateFileRequest,
) -> Result<drive_files::Model, AppError> {
    let db = db.conn();
    // 取得・認可・更新をすべて同じロックの内側で行う。ロックの外で読むと、そのフォルダが
    // 別プロジェクトへ移動している最中に古い project_id を書いてしまう。
    // **認可もロックの内側でやり直す。** 外で認可すると、ロックを待っているあいだに
    // 別のリクエストがそのファイルを自分の入れないプロジェクトへ移していても、
    // 古いモデルと古い認可結果のまま名前を変えたりルートへ持ち出したりできる
    let txn = db.begin().await?;
    lock_tenant_drive(&txn, tenant_id).await?;

    let file = find_in_tenant(&txn, tenant_id, file_id).await?;
    authorize_write(&txn, &file, user_id).await?;

    let mut active: drive_files::ActiveModel = file.into();

    if let Some(name) = payload.name {
        crate::drive::validate_entry_name(&name)?;
        active.name = Set(name);
    }

    if let Some(folder_id) = payload.folder_id {
        let project_id = if let Some(fid) = folder_id {
            let folder = drive_folders::find_in_tenant(&txn, tenant_id, fid).await?;
            // 移動先の ACL。authorize_write は移動「元」しか見ないので、
            // これが無いと自分が入れないプロジェクトのフォルダへ送り込める
            // （送り込んだ側は以後そのファイルを読めなくなるが、相手の
            // プロジェクトに他人のファイルを置ける）。upload と同方針
            drive_folders::require_project_write(&txn, tenant_id, folder.project_id, user_id)
                .await?;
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
    Ok(updated)
}

/// 本文の書き込みに掛ける条件。ファイル行のロックと認可のやり直しの直後に見る
pub enum ContentGuard {
    /// 外部の本文更新。`If-Match` の値（`None` はヘッダーなし、`Some` は UTF-8 として
    /// 読めた値の列）のどれも今の ETag と一致しなければ 412。書いたら共同編集の状態を消す
    IfMatch(Option<Vec<String>>),
    /// 共同編集の flush。`seq` が書き済みの番号より新しいときだけ書く
    CollabFlush { epoch: Uuid, schema: i32, seq: i64 },
}

/// 本文を書く利用者
pub struct ContentWriter {
    pub user_id: Uuid,
    /// 呼び出し側が write:task を持つか（本文からのタスク参照の結び付けに要る）
    pub sync_task_links: bool,
}

/// 版が 1 つも無いファイルの、書く前の本文。ストレージはロックの外で読む。
/// 返す `storage_key` と、ロックの内側で読み直したファイルのものが違えば使わない
async fn read_revision_base<C: ConnectionTrait>(
    db: &C,
    storage: &dyn StorageBackend,
    tenant_id: Uuid,
    id: Uuid,
    new_size: u64,
) -> Result<Option<(String, drive_revisions::Base)>, AppError> {
    if new_size as usize > MAX_DOC_BYTES {
        return Ok(None);
    }
    let file = find_in_tenant(db, tenant_id, id).await?;
    if file.size as usize > MAX_DOC_BYTES || drive_revisions::has_any(db, id).await? {
        return Ok(None);
    }
    let mut stream = match storage.get_stream(&file.storage_key).await {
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
#[allow(clippy::too_many_arguments)]
pub async fn replace_content<C: DbConn<Conn: TransactionTrait>>(
    db: &C,
    storage: &dyn StorageBackend,
    redis: &RedisConnection,
    config: &DriveConfig,
    writer: ContentWriter,
    tenant_id: Uuid,
    id: Uuid,
    content: String,
    guard: ContentGuard,
) -> Result<Option<drive_files::Model>, AppError> {
    let db = db.conn();
    let bytes = Bytes::from(content.into_bytes());
    // 参照の抽出用（Bytes の複製は参照カウントだけ）
    let body = bytes.clone();
    let new_size = bytes.len() as u64;
    let content_hash = hex::encode(Sha256::digest(&bytes));
    if new_size > config.upload_max_bytes {
        return Err(AppError::ContentTooLarge);
    }

    let file = find_in_tenant(db, tenant_id, id).await?;
    // mime_type はファイルの不変属性なのでロック外で読んだ値で構わない。
    let mime_type = file.mime_type.clone();
    let base = read_revision_base(db, storage, tenant_id, id, new_size).await?;

    // 既存キーを直接上書きすると、書き込み途中で失敗したときに元の内容が壊れる
    // （ローカルバックエンドの upload は File::create で切り詰めるため）。
    // 新しいキーへ書いてから DB を差し替え、コミット後に旧キーを削除する。
    let new_storage_key = Uuid::new_v4().to_string();
    let stream: ByteStream = Box::pin(futures::stream::once(async move {
        Ok::<Bytes, StorageError>(bytes)
    }));
    storage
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
        let txn = db.begin().await?;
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
        authorize_write(&txn, &locked, writer.user_id).await?;
        let (discarded, flush) = match guard {
            ContentGuard::IfMatch(values) => {
                // ロック後の値と比べる。ロック前に比べると、同じ ETag を持った並行更新が
                // 両方とも通って後勝ちになる
                let etag = file_etag(&locked);
                if values.map(|v| v.iter().any(|s| etag_matches(s, &etag))) == Some(false) {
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
        if let Some(quota) = effective_quota(&tenant, config)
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
        crate::drive_sections::reindex(&txn, &saved, &text).await?;
        // アップロードと同じく write:task が無ければ既存の行にも触れない
        if writer.sync_task_links {
            sync_body_links(&txn, &saved, writer.user_id, &text).await?;
        }
        // 版の編集者は、flush ならその間に更新を送った人（flush した人だけではない）
        let (editors, roll) = match &flush {
            Some(mark) if !mark.editor_ids.is_empty() => {
                (mark.editor_ids.clone(), mark.revision_id)
            }
            Some(mark) => (vec![writer.user_id], mark.revision_id),
            None => (vec![writer.user_id], None),
        };
        let revision = drive_revisions::record(
            &txn,
            id,
            &text,
            &editors,
            roll,
            base,
            config.revision_roll_window,
        )
        .await?;
        // flush の seq より先の更新を送った人は、次の flush の版に残す
        if let Some(mark) = &flush
            && let Some(revision) = revision
        {
            drive_collab::after_revision(&txn, id, revision, mark.rest.clone()).await?;
        }
        txn.commit().await?;
        Ok(Some((saved, old_storage_key, discarded)))
    }
    .await;

    match result {
        Ok(Some((saved, old_storage_key, discarded))) => {
            // DB は新キーを指しているので旧データは不要。削除に失敗しても更新自体は成立している。
            let _ = storage.delete(&old_storage_key).await;
            if discarded && let Err(e) = drive_collab::publish(redis, id, &CollabEvent::Reset).await
            {
                // 受け手は次の POST の 409 か再接続で気づく
                tracing::warn!(file_id = %id, error = %e, "drive collab reset publish failed");
            }
            Ok(Some(saved))
        }
        Ok(None) => {
            let _ = storage.delete(&new_storage_key).await;
            Ok(None)
        }
        Err(e) => {
            let _ = storage.delete(&new_storage_key).await;
            Err(e)
        }
    }
}

pub async fn delete<C: DbConn<Conn: TransactionTrait>>(
    db: &C,
    storage: &dyn StorageBackend,
    tenant_id: Uuid,
    file_id: Uuid,
    user_id: Uuid,
) -> Result<(), AppError> {
    let db = db.conn();
    // 取得・認可・削除を同じトランザクションの内側で行う。別々の接続で読んでから消すと、
    // その間に別のリクエストがこのファイルを呼び出し元の入れないプロジェクトへ移しても、
    // 古い認可結果のまま消せる（update と同じ筋）
    let txn = db.begin().await?;
    let locked = drive_files::Entity::find_by_id(file_id)
        .filter(drive_files::Column::TenantId.eq(tenant_id))
        .lock_exclusive()
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    authorize_write(&txn, &locked, user_id).await?;
    let storage_key = locked.storage_key.clone();
    drive_files::Entity::delete_by_id(file_id)
        .exec(&txn)
        .await?;
    txn.commit().await?;

    // 実体の削除はコミット後。失敗しても行はもう無いので、更新自体は成立させる
    let _ = storage.delete(&storage_key).await;
    Ok(())
}

pub async fn usage<C: DbConn>(
    conn: &C,
    tenant_id: Uuid,
    config: &DriveConfig,
) -> Result<DriveUsageResponse, AppError> {
    let conn = conn.conn();
    let tenant = find_tenant(conn, tenant_id).await?;
    let used_bytes = tenant_used_bytes(conn, tenant_id).await?;
    let quota = effective_quota(&tenant, config);

    Ok(DriveUsageResponse {
        used_bytes,
        quota_bytes: quota,
        system_max_bytes: config.system_max_bytes_opt(),
        unlimited: quota.is_none(),
    })
}

/// テナントのクォータを設定する。ロールはテナント行のロックの中でも確かめる。
pub async fn set_quota(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: Uuid,
    user_id: Uuid,
    quota_bytes: Option<i64>,
    config: &DriveConfig,
    origin: AuditOrigin,
) -> Result<DriveUsageResponse, AppError> {
    let db = db.conn();
    if let Some(quota_bytes) = quota_bytes {
        if quota_bytes < 0 {
            return Err(AppError::BadRequest);
        }
        if let Some(system_max) = config.system_max_bytes_opt()
            && quota_bytes > system_max
        {
            return Err(AppError::BadRequest);
        }
    }

    let txn = db.begin().await?;
    let tenant = lock_tenant_as(&txn, tenant_id, user_id, TenantRole::can_administer).await?;
    let before = tenant.drive_quota_bytes;
    let mut active: tenants::ActiveModel = tenant.into();
    active.drive_quota_bytes = Set(quota_bytes);
    let updated = active.update(&txn).await?;
    if before != quota_bytes {
        audit::record(
            &txn,
            user_id,
            "tenant.drive_quota.update",
            "tenant",
            &tenant_id.to_string(),
            Some(tenant_id),
            Some(serde_json::json!({ "before": before, "after": quota_bytes })),
            origin,
        )
        .await?;
    }
    txn.commit().await?;

    let used_bytes = tenant_used_bytes(db, tenant_id).await?;
    let quota = effective_quota(&updated, config);

    Ok(DriveUsageResponse {
        used_bytes,
        quota_bytes: quota,
        system_max_bytes: config.system_max_bytes_opt(),
        unlimited: quota.is_none(),
    })
}

pub fn storage_to_app_error(err: StorageError) -> AppError {
    match err {
        StorageError::InvalidKey => AppError::BadRequest,
        other => AppError::Internal(other.into()),
    }
}
