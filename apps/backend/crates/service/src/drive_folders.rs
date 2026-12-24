//! Drive のフォルダと共有のユースケース（作成・更新・削除・共有・公開リンク）。

use crate::db_handle::DbConn;
use chrono::Utc;
use entity::{
    drive_files, drive_folder_shares,
    drive_folder_shares::{SharePermission, validate_share_target_xor},
    drive_folders, users,
};
use payload::drive_folders::{
    CreateFolderRequest, CreateShareRequest, ListFoldersQuery, PublicFolderResponse,
    UpdateFolderRequest,
};
use rand::RngExt;
use sea_orm::prelude::Uuid;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, PaginatorTrait,
    QueryFilter, TransactionSession, TransactionTrait,
};

use crate::drive::{
    ancestors_include, is_project_root_folder, lock_tenant_drive, sync_subtree_project_id,
};
use crate::error::AppError;

const SHARE_TOKEN_LEN: usize = 32;
const SHARE_TOKEN_CHARSET: &[u8] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

// --- Token generation ---

fn generate_share_token() -> String {
    let mut rng = rand::rng();
    (0..SHARE_TOKEN_LEN)
        .map(|_| {
            let idx = rng.random_range(0..SHARE_TOKEN_CHARSET.len());
            SHARE_TOKEN_CHARSET[idx] as char
        })
        .collect()
}

fn is_share_expired(expires_at: Option<&sea_orm::prelude::DateTimeWithTimeZone>) -> bool {
    expires_at
        .map(|t| t.with_timezone(&Utc) < Utc::now())
        .unwrap_or(false)
}

// --- DB helpers ---

pub async fn find_in_tenant<C: DbConn>(
    conn: &C,
    tenant_id: Uuid,
    folder_id: Uuid,
) -> Result<drive_folders::Model, AppError> {
    let conn = conn.conn();
    drive_folders::Entity::find_by_id(folder_id)
        .filter(drive_folders::Column::TenantId.eq(tenant_id))
        .one(conn)
        .await?
        .ok_or(AppError::NotFound)
}

pub async fn require_share_admin<C: ConnectionTrait>(
    conn: &C,
    folder: &drive_folders::Model,
    user_id: Uuid,
) -> Result<(), AppError> {
    if folder.created_by != user_id
        && !crate::access::is_tenant_admin(conn, folder.tenant_id, user_id).await?
    {
        return Err(AppError::Forbidden);
    }
    // 作成者も Admin も、入れないプロジェクトの閲覧を共有で得られないよう、今入れるかを見る
    require_project_write(conn, folder.tenant_id, folder.project_id, user_id).await
}

/// プロジェクトフォルダの書き込み（作成・移動・削除）を許すか。
///
/// 一般フォルダ（`project_id` なし）はテナント所属で足りる。プロジェクトフォルダは
/// そのプロジェクトに入れる人だけに許す（共有受信者は読み取り専用。
/// drive_files の upload / authorize_write と同方針）。
pub async fn require_project_write<C: DbConn>(
    conn: &C,
    tenant_id: Uuid,
    project_id: Option<Uuid>,
    user_id: Uuid,
) -> Result<(), AppError> {
    let conn = conn.conn();
    let Some(project_id) = project_id else {
        return Ok(());
    };
    if crate::access::can_access_project(conn, tenant_id, project_id, user_id).await? {
        return Ok(());
    }
    Err(AppError::Forbidden)
}

/// フォルダかその祖先に、利用者あての有効な共有があるか。
pub async fn has_user_share<C: ConnectionTrait>(
    conn: &C,
    folder_id: Uuid,
    user_id: Uuid,
) -> Result<bool, AppError> {
    let mut current = Some(folder_id);
    while let Some(fid) = current {
        let share = drive_folder_shares::Entity::find()
            .filter(drive_folder_shares::Column::FolderId.eq(fid))
            .filter(drive_folder_shares::Column::SharedWithUserId.eq(user_id))
            .one(conn)
            .await?;
        if let Some(share) = share
            && share.expires_at.map(|e| e > Utc::now()).unwrap_or(true)
        {
            return Ok(true);
        }
        let folder = drive_folders::Entity::find_by_id(fid).one(conn).await?;
        current = folder.and_then(|f| f.parent_id);
    }
    Ok(false)
}

/// フォルダかその祖先に、このトークンの有効な公開リンクがあるか。
pub async fn has_token_share<C: DbConn>(
    conn: &C,
    folder_id: Uuid,
    token: &str,
) -> Result<bool, AppError> {
    let conn = conn.conn();
    let mut current = Some(folder_id);
    while let Some(fid) = current {
        let share = drive_folder_shares::Entity::find()
            .filter(drive_folder_shares::Column::FolderId.eq(fid))
            .filter(drive_folder_shares::Column::ShareToken.eq(token))
            .one(conn)
            .await?;
        if let Some(share) = share {
            if share.expires_at.map(|e| e > Utc::now()).unwrap_or(true) {
                return Ok(true);
            }
            return Ok(false);
        }
        let folder = drive_folders::Entity::find_by_id(fid).one(conn).await?;
        current = folder.and_then(|f| f.parent_id);
    }
    Ok(false)
}

async fn validate_parent<C: ConnectionTrait>(
    conn: &C,
    tenant_id: Uuid,
    parent_id: Uuid,
    exclude_folder_id: Option<Uuid>,
) -> Result<(), AppError> {
    find_in_tenant(conn, tenant_id, parent_id).await?;
    if let Some(folder_id) = exclude_folder_id {
        // 移動先が自身か子孫なら断る（移動先の祖先の列に自身が居る）
        if parent_id == folder_id || ancestors_include(conn, parent_id, folder_id).await? {
            return Err(AppError::BadRequest);
        }
    }
    Ok(())
}

async fn has_children<C: ConnectionTrait>(conn: &C, folder_id: Uuid) -> Result<bool, AppError> {
    let subfolder_count = drive_folders::Entity::find()
        .filter(drive_folders::Column::ParentId.eq(folder_id))
        .count(conn)
        .await?;
    if subfolder_count > 0 {
        return Ok(true);
    }
    let file_count = drive_files::Entity::find()
        .filter(drive_files::Column::FolderId.eq(folder_id))
        .count(conn)
        .await?;
    Ok(file_count > 0)
}

async fn share_in_folder<C: ConnectionTrait>(
    conn: &C,
    folder_id: Uuid,
    share_id: Uuid,
) -> Result<drive_folder_shares::Model, AppError> {
    drive_folder_shares::Entity::find_by_id(share_id)
        .filter(drive_folder_shares::Column::FolderId.eq(folder_id))
        .one(conn)
        .await?
        .ok_or(AppError::NotFound)
}

async fn active_share_by_token<C: ConnectionTrait>(
    conn: &C,
    token: &str,
) -> Result<drive_folder_shares::Model, AppError> {
    let share = drive_folder_shares::Entity::find()
        .filter(drive_folder_shares::Column::ShareToken.eq(token))
        .one(conn)
        .await?
        .ok_or(AppError::NotFound)?;
    if is_share_expired(share.expires_at.as_ref()) {
        return Err(AppError::Gone);
    }
    Ok(share)
}

fn parse_share_permission(permission: &str) -> Result<SharePermission, AppError> {
    match permission {
        "viewer" => Ok(SharePermission::Viewer),
        "editor" => Err(AppError::UnprocessableEntity),
        _ => Err(AppError::BadRequest),
    }
}

// --- Folder CRUD ---

pub async fn list<C: DbConn>(
    conn: &C,
    tenant_id: Uuid,
    query: &ListFoldersQuery,
) -> Result<Vec<drive_folders::Model>, AppError> {
    let conn = conn.conn();
    let mut selector =
        drive_folders::Entity::find().filter(drive_folders::Column::TenantId.eq(tenant_id));
    if let Some(project_id) = query.project_id {
        selector = selector.filter(drive_folders::Column::ProjectId.eq(project_id));
    }
    if let Some(parent_id) = query.parent_id {
        selector = selector.filter(drive_folders::Column::ParentId.eq(parent_id));
    }
    if query.root_only {
        selector = selector.filter(drive_folders::Column::ParentId.is_null());
    }
    Ok(selector.all(conn).await?)
}

pub async fn create<C: DbConn<Conn: TransactionTrait>>(
    db: &C,
    tenant_id: Uuid,
    user_id: Uuid,
    payload: CreateFolderRequest,
) -> Result<drive_folders::Model, AppError> {
    crate::drive::validate_entry_name(&payload.name)?;
    let db = db.conn();
    // 親の project_id を継承する。継承しないと、プロジェクトフォルダの下に作った
    // フォルダとその中のファイルがテナント一般ファイル扱いになり、プロジェクトの
    // 非メンバーから見えてしまう（配信の認可は project_id で判定するため）。
    //
    // 親の読みと挿入は同一トランザクション、かつテナントの Drive をロックしてから行う。
    // 親が別プロジェクトへ移動している最中に読むと、移動前の project_id を継承した
    // 行が同期の後から挿入され、直したはずの漏れが再発する。
    let txn = db.begin().await?;
    lock_tenant_drive(&txn, tenant_id).await?;
    let parent_project_id = if let Some(parent_id) = payload.parent_id {
        validate_parent(&txn, tenant_id, parent_id, None).await?;
        let parent = find_in_tenant(&txn, tenant_id, parent_id).await?;
        require_project_write(&txn, tenant_id, parent.project_id, user_id).await?;
        parent.project_id
    } else {
        None
    };
    let folder = drive_folders::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set(payload.name),
        parent_id: Set(payload.parent_id),
        tenant_id: Set(tenant_id),
        project_id: Set(parent_project_id),
        created_by: Set(user_id),
        created_at: Set(Default::default()),
    };
    let model = folder.insert(&txn).await?;
    txn.commit().await?;
    Ok(model)
}

pub async fn update<C: DbConn<Conn: TransactionTrait>>(
    db: &C,
    tenant_id: Uuid,
    folder_id: Uuid,
    user_id: Uuid,
    payload: UpdateFolderRequest,
) -> Result<drive_folders::Model, AppError> {
    let db = db.conn();
    if payload.name.is_none() && payload.parent_id.is_none() {
        // 変更が無いなら読むだけ。ロックを取る必要も無い
        return find_in_tenant(db, tenant_id, folder_id).await;
    }
    if let Some(name) = &payload.name {
        crate::drive::validate_entry_name(name)?;
    }

    // 読みも ACL 検査も書き込みと同じトランザクションに入れ、テナントの Drive を
    // ロックしてから始める。ロックの外で読むと、移動元・移動先の project_id が
    // 読んだ後に変わったり、配下の同期を集めた後に子が挿入されたりして、
    // 直したはずの ACL 漏れが再発する
    let txn = db.begin().await?;
    lock_tenant_drive(&txn, tenant_id).await?;

    let folder = find_in_tenant(&txn, tenant_id, folder_id).await?;

    // 移動元の ACL。プロジェクトフォルダを動かせるのはそのプロジェクトに入れる人だけ
    require_project_write(&txn, tenant_id, folder.project_id, user_id).await?;

    let is_move = payload
        .parent_id
        .is_some_and(|parent_id| parent_id != folder.parent_id);

    // 自動生成のプロジェクトルートフォルダは動かさない。動かすとプロジェクトと
    // ドライブの 1 対 1 が壊れ、配下の project_id を戻す手立ても無くなる
    if is_move && is_project_root_folder(&folder) {
        return Err(AppError::Conflict);
    }

    // 移動先の ACL と、移動によって配下が属することになる project_id
    let destination_project_id = if let Some(Some(pid)) = payload.parent_id {
        validate_parent(&txn, tenant_id, pid, Some(folder_id)).await?;
        let parent = find_in_tenant(&txn, tenant_id, pid).await?;
        require_project_write(&txn, tenant_id, parent.project_id, user_id).await?;
        parent.project_id
    } else {
        None
    };

    let previous_project_id = folder.project_id;
    let mut active: drive_folders::ActiveModel = folder.into();
    if let Some(name) = payload.name {
        active.name = Set(name);
    }
    if let Some(parent_id) = payload.parent_id {
        active.parent_id = Set(parent_id);
    }

    if !is_move {
        let model = active.update(&txn).await?;
        txn.commit().await?;
        return Ok(model);
    }

    // 移動と配下の project_id 同期は同一トランザクションで行う。片方だけ通ると
    // 「プロジェクトファイルなのに別プロジェクトの配下」という状態が残る
    active.project_id = Set(destination_project_id);
    let model = active.update(&txn).await?;
    if destination_project_id != previous_project_id {
        sync_subtree_project_id(&txn, model.id, destination_project_id).await?;
    }
    // 同期後の値で返す（sync_subtree_project_id は update_many なので model に載らない）
    let refreshed = find_in_tenant(&txn, tenant_id, model.id).await?;
    txn.commit().await?;
    Ok(refreshed)
}

pub async fn delete<C: DbConn<Conn: TransactionTrait>>(
    db: &C,
    tenant_id: Uuid,
    folder_id: Uuid,
    user_id: Uuid,
) -> Result<(), AppError> {
    let db = db.conn();
    // 子の有無を読んでから消すまでの間に、その子として新しいフォルダを挿入されうる。
    // drive_folders.parent_id は ON DELETE SET NULL なので、割り込まれた子は
    // parent_id = NULL かつ project_id = Some のままドライブ直下へ出る。これは
    // 自動生成のプロジェクトルートと同じ形で、以後は更新も削除も 409 で拒まれ、
    // API から片付けられなくなる（drive_files と違い、この表には受け止める CHECK が無い）。
    // 作成・移動と同じテナントロックの下で、確認から削除までを一続きにする。
    let txn = db.begin().await?;
    lock_tenant_drive(&txn, tenant_id).await?;
    let folder = find_in_tenant(&txn, tenant_id, folder_id).await?;
    require_project_write(&txn, tenant_id, folder.project_id, user_id).await?;
    // プロジェクトルートフォルダは空でも消さない。破棄はプロジェクト削除の CASCADE に任せる
    if is_project_root_folder(&folder) {
        return Err(AppError::Conflict);
    }
    if has_children(&txn, folder_id).await? {
        return Err(AppError::Conflict);
    }
    drive_folders::Entity::delete_by_id(folder.id)
        .exec(&txn)
        .await?;
    txn.commit().await?;
    Ok(())
}

// --- Shares ---

pub async fn list_shares<C: DbConn>(
    conn: &C,
    tenant_id: Uuid,
    folder_id: Uuid,
    user_id: Uuid,
) -> Result<Vec<drive_folder_shares::Model>, AppError> {
    let conn = conn.conn();
    let folder = find_in_tenant(conn, tenant_id, folder_id).await?;
    require_share_admin(conn, &folder, user_id).await?;
    Ok(drive_folder_shares::Entity::find()
        .filter(drive_folder_shares::Column::FolderId.eq(folder_id))
        .all(conn)
        .await?)
}

pub async fn create_share<C: DbConn>(
    conn: &C,
    tenant_id: Uuid,
    folder_id: Uuid,
    user_id: Uuid,
    payload: CreateShareRequest,
) -> Result<drive_folder_shares::Model, AppError> {
    let conn = conn.conn();
    let folder = find_in_tenant(conn, tenant_id, folder_id).await?;
    require_share_admin(conn, &folder, user_id).await?;

    let permission = parse_share_permission(&payload.permission)?;

    let (shared_with_user_id, share_token) = match payload.share_type.as_str() {
        "user" => {
            let target = payload.user_id.ok_or(AppError::BadRequest)?;
            validate_share_target_xor(Some(target), None)?;
            (Some(target), None)
        }
        "public_link" => {
            let token = generate_share_token();
            validate_share_target_xor(None, Some(&token))?;
            (None, Some(token))
        }
        _ => return Err(AppError::BadRequest),
    };

    let share = drive_folder_shares::ActiveModel {
        id: Set(Uuid::new_v4()),
        folder_id: Set(folder_id),
        shared_with_user_id: Set(shared_with_user_id),
        share_token: Set(share_token),
        permission: Set(permission),
        created_by: Set(user_id),
        expires_at: Set(payload.expires_at),
        created_at: Set(Default::default()),
    };
    Ok(share.insert(conn).await?)
}

pub async fn delete_share<C: DbConn>(
    conn: &C,
    tenant_id: Uuid,
    folder_id: Uuid,
    share_id: Uuid,
    user_id: Uuid,
) -> Result<(), AppError> {
    let conn = conn.conn();
    let folder = find_in_tenant(conn, tenant_id, folder_id).await?;
    require_share_admin(conn, &folder, user_id).await?;
    let share = share_in_folder(conn, folder_id, share_id).await?;
    drive_folder_shares::Entity::delete_by_id(share.id)
        .exec(conn)
        .await?;
    Ok(())
}

// --- Public link ---

pub async fn public_folder<C: DbConn>(
    conn: &C,
    token: &str,
) -> Result<PublicFolderResponse, AppError> {
    let conn = conn.conn();
    let share = active_share_by_token(conn, token).await?;
    let folder = drive_folders::Entity::find_by_id(share.folder_id)
        .one(conn)
        .await?
        .ok_or(AppError::NotFound)?;
    let created_by_name = users::Entity::find_by_id(folder.created_by)
        .one(conn)
        .await?
        .ok_or(AppError::NotFound)?
        .username;
    let file_count = drive_files::Entity::find()
        .filter(drive_files::Column::FolderId.eq(folder.id))
        .count(conn)
        .await?;
    Ok(PublicFolderResponse {
        name: folder.name,
        created_by_name,
        file_count,
    })
}

pub async fn public_files<C: DbConn>(
    conn: &C,
    token: &str,
) -> Result<Vec<drive_files::Model>, AppError> {
    let conn = conn.conn();
    let share = active_share_by_token(conn, token).await?;
    Ok(drive_files::Entity::find()
        .filter(drive_files::Column::FolderId.eq(share.folder_id))
        .all(conn)
        .await?)
}
