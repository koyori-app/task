//! 管理者によるユーザー管理（`/v1/admin/users`）のユースケース。

use crate::db_handle::DbConn;
use chrono::Utc;
use sea_orm::prelude::Uuid;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ActiveValue::NotSet, ActiveValue::Set, ColumnTrait, ConnectionTrait,
    DatabaseBackend, DatabaseConnection, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder,
    Statement, TransactionTrait,
};

use crate::auth::{AuthError, create_password_hash_async};
use crate::email::normalize_email;
use crate::storage::{StorageBackend, StorageError};
use common::db::{column_exists, execute_bound, is_postgres_unique_violation, table_exists};
use common::error::AppError;
use entity::tenant_members::TenantRole;
use entity::{oauth_connections, passkeys, tasks, tenant_members, users};
use payload::admin_users::AdminCreateUserRequest;

fn auth_error_to_app(e: AuthError) -> AppError {
    match e {
        AuthError::Internal(err) => AppError::Internal(err),
        _ => AppError::Internal(anyhow::anyhow!("{e}")),
    }
}

async fn revoke_user_sessions<C: ConnectionTrait>(db: &C, user_id: Uuid) -> Result<(), AppError> {
    users::Entity::update_many()
        .col_expr(
            users::Column::SessionsRevokedAt,
            Expr::value(Some(Utc::now())),
        )
        .filter(users::Column::Id.eq(user_id))
        .exec(db)
        .await?;
    Ok(())
}

async fn reset_2fa_for_user<C: ConnectionTrait>(db: &C, user_id: Uuid) -> Result<(), AppError> {
    if table_exists(db, "totp_credentials").await? {
        execute_bound(
            db,
            "DELETE FROM totp_credentials WHERE user_id = ?",
            vec![user_id.into()],
        )
        .await?;
    }
    if table_exists(db, "recovery_codes").await? {
        execute_bound(
            db,
            "DELETE FROM recovery_codes WHERE user_id = ?",
            vec![user_id.into()],
        )
        .await?;
    }
    if column_exists(db, "users", "totp_enabled").await? {
        execute_bound(
            db,
            "UPDATE users SET totp_enabled = false WHERE id = ?",
            vec![user_id.into()],
        )
        .await?;
    }
    revoke_user_sessions(db, user_id).await?;
    Ok(())
}

/// システム管理者を減らす操作を直列にする advisory lock のクラス番号。
const SYSTEM_ADMIN_LOCK_CLASS: i32 = 835;

/// 管理者の降格・停止・削除を直列にし、判定から確定までに他の操作で管理者が減らないようにする。
/// トランザクションの**最初の文**として呼び、利用者の行はこの後にロックする。
async fn lock_system_admins(txn: &DatabaseTransaction) -> Result<(), AppError> {
    execute_bound(
        txn,
        "SELECT pg_advisory_xact_lock(?, 0)",
        vec![SYSTEM_ADMIN_LOCK_CLASS.into()],
    )
    .await?;
    Ok(())
}

/// ロックを待つ間に停止・降格された操作者を拒否する。[`lock_system_admins`] の後に呼ぶ。
async fn ensure_active_admin(txn: &DatabaseTransaction, actor_id: Uuid) -> Result<(), AppError> {
    let actor = users::Entity::find_by_id(actor_id)
        .one(txn)
        .await?
        .ok_or(AppError::Forbidden)?;
    if !actor.is_admin || actor.is_suspended {
        return Err(AppError::Forbidden);
    }
    Ok(())
}

/// [`find_human_user`] と同じ規則で、利用者の行を `FOR UPDATE` で読む。
async fn lock_human_user(txn: &DatabaseTransaction, id: Uuid) -> Result<users::Model, AppError> {
    let user = crate::user_guard::lock_user(txn, id)
        .await?
        .ok_or(AppError::NotFound)?;
    if user.is_bot() {
        return Err(AppError::Forbidden);
    }
    Ok(user)
}

/// 使える管理者（停止中でない管理者）が、対象を除いて 1 人以上残ることを確かめるガード。
/// 強制削除した行はログインできないので、停止を解かれていても数えない。
pub async fn ensure_not_last_admin<C: ConnectionTrait>(
    db: &C,
    target_id: Uuid,
) -> Result<(), AppError> {
    let target = users::Entity::find_by_id(target_id)
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    if !target.is_admin || target.is_suspended {
        return Ok(());
    }
    let others = users::Entity::find()
        .filter(users::Column::IsAdmin.eq(true))
        .filter(users::Column::IsSuspended.eq(false))
        .filter(users::Column::Id.ne(target_id))
        .all(db)
        .await?;
    if others.iter().all(users::Model::is_tombstone) {
        return Err(AppError::Forbidden);
    }
    Ok(())
}

/// 強制削除の全部の段。呼び出し側は、`user` の行をロックしたトランザクションで呼ぶ。
async fn delete_user_cascade(
    txn: &DatabaseTransaction,
    user: users::Model,
) -> Result<(), AppError> {
    let user_id = user.id;
    if table_exists(txn, "tasks").await? && column_exists(txn, "tasks", "deleted_at").await? {
        let now = Utc::now();
        tasks::Entity::update_many()
            .col_expr(tasks::Column::DeletedAt, Expr::value(Some(now)))
            .col_expr(tasks::Column::UpdatedAt, Expr::value(now))
            .filter(tasks::Column::CreatedBy.eq(user_id))
            .filter(tasks::Column::DeletedAt.is_null())
            .exec(txn)
            .await?;
    }

    if table_exists(txn, "task_assignees").await? {
        execute_bound(
            txn,
            "DELETE FROM task_assignees WHERE user_id = ?",
            vec![user_id.into()],
        )
        .await?;
    }

    // テナントから外す（`tenant_members::remove_member`）のと同じ形にする。
    // `project_members` の行は消さない。消すと、その人しか指定されていなかったプロジェクトが
    // メンバー 0 件になり、テナント全体に開放されてしまう（#568）。
    // 残った行は project-only の客分の名指しに当たるが、この削除は PAT を revoke し
    // users の行を墓標化するため、削除済み利用者がそこから入ることはない
    // （客分の定めは docs/dev/design/tenant-project-authz.md の「継承と明示」）。
    // users の行は墓標として残す方式なので、FK の ON DELETE CASCADE は発火しない。
    // オーナーの行は残す（テナントの持ち主を失わせない）
    if table_exists(txn, "tenant_members").await? {
        tenant_members::Entity::delete_many()
            .filter(tenant_members::Column::UserId.eq(user_id))
            .filter(tenant_members::Column::Role.ne(TenantRole::Owner))
            .exec(txn)
            .await?;
    }

    if table_exists(txn, "personal_tokens").await?
        && column_exists(txn, "personal_tokens", "revoked").await?
    {
        crate::auth::revoke_user_personal_tokens(txn, user_id).await?;
    }

    if column_exists(txn, "users", "sessions_revoked_at").await? {
        revoke_user_sessions(txn, user_id).await?;
    }

    if table_exists(txn, "totp_credentials").await? || table_exists(txn, "recovery_codes").await? {
        reset_2fa_for_user(txn, user_id).await?;
    }

    if table_exists(txn, "passkeys").await? {
        execute_bound(
            txn,
            "DELETE FROM passkeys WHERE user_id = ?",
            vec![user_id.into()],
        )
        .await?;
    }
    if table_exists(txn, "oauth_connections").await? {
        execute_bound(
            txn,
            "DELETE FROM oauth_connections WHERE user_id = ?",
            vec![user_id.into()],
        )
        .await?;
    }

    // 画像の実体は COMMIT の後に消す。消せるまでキーを削除待ちの表に残す（[`purge_deleted_avatars`]）
    if let Some(key) = &user.avatar_storage_key {
        execute_bound(
            txn,
            "INSERT INTO retired_storage_keys (table_name, row_id, storage_key, url) \
             VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING",
            vec![
                DELETED_USER_STORAGE_TABLE.into(),
                user_id.into(),
                key.clone().into(),
                user.avatar_url.clone().into(),
            ],
        )
        .await?;
    }

    let tombstone_username = format!("deleted-{user_id}");
    let mut active: users::ActiveModel = user.into();
    active.email = Set(users::tombstone_email(user_id));
    active.username = Set(tombstone_username);
    active.password_hash = Set(None);
    active.is_suspended = Set(true);
    active.is_admin = Set(false);
    active.email_verified = Set(false);
    active.avatar_url = Set(None);
    active.avatar_storage_key = Set(None);
    active.update(txn).await?;
    Ok(())
}

pub async fn list_users<C: DbConn>(db: &C) -> Result<Vec<users::Model>, AppError> {
    let db = db.conn();
    Ok(users::Entity::find().all(db).await?)
}

/// 人間の利用者を作る。メールアドレスが重なれば `Conflict`。
pub async fn create_user<C: DbConn>(
    db: &C,
    payload: AdminCreateUserRequest,
) -> Result<users::Model, AppError> {
    let db = db.conn();
    let email = normalize_email(&payload.email);
    if users::is_bot_email(&email) {
        return Err(AppError::BadRequest);
    }
    let password_hash = create_password_hash_async(payload.password.clone())
        .await
        .map_err(auth_error_to_app)?;
    let user_id = Uuid::new_v4();

    let user = users::ActiveModel {
        account_kind: Set(entity::users::AccountKind::Human),
        bot_tenant_id: Set(None),
        id: Set(user_id),
        username: Set(payload.username),
        bio: Set(Some(String::new())),
        avatar_url: Set(None),
        avatar_storage_key: Set(None),
        email: Set(email),
        email_verified: Set(payload.email_verified),
        password_hash: Set(Some(password_hash)),
        is_admin: Set(payload.is_admin),
        is_suspended: Set(false),
        sessions_revoked_at: Set(None),
        totp_enabled: Set(false),
        developer_mode: Set(false),
        review_auto_approve: NotSet,
        review_auto_request_changes: NotSet,
    };

    user.insert(db).await.map_err(|e| {
        if is_postgres_unique_violation(&e) {
            AppError::Conflict
        } else {
            AppError::from(e)
        }
    })
}

/// [`update_user`] の結果。監査が使う変更前の値を添える。
pub struct UpdatedUser {
    pub model: users::Model,
    pub before_admin: bool,
    pub before_suspended: bool,
}

/// 管理者権限・停止を変える。停止にするときはセッションと PAT を失効させる。
pub async fn update_user(
    db: &impl DbConn<Conn = DatabaseConnection>,
    actor_id: Uuid,
    id: Uuid,
    is_admin: Option<bool>,
    is_suspended: Option<bool>,
) -> Result<UpdatedUser, AppError> {
    let db = db.conn();
    let removes_admin = is_admin == Some(false) || is_suspended == Some(true);
    if removes_admin && actor_id == id {
        return Err(AppError::Forbidden);
    }

    let txn = db.begin().await?;
    lock_system_admins(&txn).await?;
    ensure_active_admin(&txn, actor_id).await?;
    let user = lock_human_user(&txn, id).await?;

    // 強制削除した行は、停止を解いても昇格してもログインできない
    let revives = is_admin == Some(true) || is_suspended == Some(false);
    if revives && user.is_tombstone() {
        return Err(AppError::Forbidden);
    }

    if removes_admin {
        ensure_not_last_admin(&txn, id).await?;
    }

    let before_admin = user.is_admin;
    let before_suspended = user.is_suspended;

    if !before_suspended && is_suspended == Some(true) {
        revoke_user_sessions(&txn, id).await?;
        crate::auth::revoke_user_personal_tokens(&txn, id).await?;
    }

    let mut active: users::ActiveModel = user.into();
    if let Some(v) = is_admin {
        active.is_admin = Set(v);
    }
    if let Some(v) = is_suspended {
        active.is_suspended = Set(v);
    }
    let model = active.update(&txn).await?;
    txn.commit().await?;
    Ok(UpdatedUser {
        model,
        before_admin,
        before_suspended,
    })
}

/// 利用者を強制削除（墓標化）する。返すのは、ロックして読んだ削除前の行。
pub async fn delete_user(
    db: &impl DbConn<Conn = DatabaseConnection>,
    actor_id: Uuid,
    id: Uuid,
) -> Result<users::Model, AppError> {
    let db = db.conn();
    if actor_id == id {
        return Err(AppError::Forbidden);
    }

    let txn = db.begin().await?;
    lock_system_admins(&txn).await?;
    ensure_active_admin(&txn, actor_id).await?;
    let user = lock_human_user(&txn, id).await?;
    ensure_not_last_admin(&txn, id).await?;
    delete_user_cascade(&txn, user.clone()).await?;
    txn.commit().await?;
    Ok(user)
}

/// 強制削除が削除待ちの表（`retired_storage_keys`）に書く `table_name`。
/// 移行 `m20261210200000_icon_columns` が退避したキーは `table_name = 'users'` で入っており、
/// それらは URL の参照を確かめてから消す決まり（database-migrations.md）なので、ここでは消さない。
const DELETED_USER_STORAGE_TABLE: &str = "users_deleted";

/// 強制削除した利用者の、削除待ちの表に残った画像をストレージから消し、消せた（元から無い）キーを表から外す。
/// 消せないキーは表に残してエラーを返す。配信は行を引かずにキーで返すので、残る間は画像が公開されたままになる。
/// 強制削除をやり直すと、残ったキーをもう一度消す。対象は強制削除が書いた行（[DELETED_USER_STORAGE_TABLE]）だけ。
pub async fn purge_deleted_avatars<C: DbConn>(
    db: &C,
    storage: &dyn StorageBackend,
    id: Uuid,
) -> Result<(), AppError> {
    let db = db.conn();
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT storage_key FROM retired_storage_keys WHERE table_name = $1 AND row_id = $2",
            [DELETED_USER_STORAGE_TABLE.into(), id.into()],
        ))
        .await?;
    let mut failed = Vec::new();
    for row in rows {
        let key: String = row.try_get("", "storage_key")?;
        match storage.delete(&key).await {
            Ok(()) | Err(StorageError::NotFound) => {
                execute_bound(
                    db,
                    "DELETE FROM retired_storage_keys \
                     WHERE table_name = ? AND row_id = ? AND storage_key = ?",
                    vec![DELETED_USER_STORAGE_TABLE.into(), id.into(), key.into()],
                )
                .await?;
            }
            Err(e) => failed.push(format!("{key}: {e}")),
        }
    }
    if !failed.is_empty() {
        return Err(AppError::Internal(anyhow::anyhow!(
            "failed to delete avatar objects of deleted user {id}: {}",
            failed.join(", ")
        )));
    }
    Ok(())
}

/// 利用者のパスキーと OAuth 連携（どちらも作成の古い順）。
pub async fn auth_methods<C: DbConn>(
    db: &C,
    id: Uuid,
) -> Result<(Vec<passkeys::Model>, Vec<oauth_connections::Model>), AppError> {
    let db = db.conn();
    if users::Entity::find_by_id(id).one(db).await?.is_none() {
        return Err(AppError::NotFound);
    }
    let passkeys = passkeys::Entity::find()
        .filter(passkeys::Column::UserId.eq(id))
        .order_by_asc(passkeys::Column::CreatedAt)
        .all(db)
        .await?;
    let oauth = oauth_connections::Entity::find()
        .filter(oauth_connections::Column::UserId.eq(id))
        .order_by_asc(oauth_connections::Column::CreatedAt)
        .all(db)
        .await?;
    Ok((passkeys, oauth))
}

/// 管理操作の対象にできる利用者。居なければ `NotFound`、ボットは `Forbidden`。
pub async fn find_human_user<C: DbConn>(db: &C, id: Uuid) -> Result<users::Model, AppError> {
    let db = db.conn();
    let user = users::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    if user.is_bot() {
        return Err(AppError::Forbidden);
    }
    Ok(user)
}

/// 2FA の状態とセッションの失効を 1 つのトランザクションで書く。途中で失敗すれば、どれも変わらない。
pub async fn reset_2fa(
    db: &impl DbConn<Conn = DatabaseConnection>,
    id: Uuid,
) -> Result<(), AppError> {
    let txn = db.conn().begin().await?;
    let user = crate::user_guard::lock_user_2fa(&txn, id)
        .await?
        .ok_or(AppError::NotFound)?;
    if user.is_bot() {
        return Err(AppError::Forbidden);
    }
    reset_2fa_for_user(&txn, id).await?;
    txn.commit().await?;
    Ok(())
}

pub async fn delete_passkey<C: DbConn>(db: &C, id: Uuid, passkey_id: Uuid) -> Result<(), AppError> {
    let db = db.conn();
    find_human_user(db, id).await?;

    if !table_exists(db, "passkeys").await? {
        return Err(AppError::NotFound);
    }

    let result = execute_bound(
        db,
        "DELETE FROM passkeys WHERE id = ? AND user_id = ?",
        vec![passkey_id.into(), id.into()],
    )
    .await?;

    if result.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    Ok(())
}

pub async fn delete_oauth<C: DbConn>(db: &C, id: Uuid, provider: &str) -> Result<(), AppError> {
    let db = db.conn();
    find_human_user(db, id).await?;

    if !table_exists(db, "oauth_connections").await? {
        return Err(AppError::NotFound);
    }

    let result = execute_bound(
        db,
        "DELETE FROM oauth_connections WHERE user_id = ? AND provider = ?",
        vec![id.into(), provider.into()],
    )
    .await?;

    if result.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    Ok(())
}
