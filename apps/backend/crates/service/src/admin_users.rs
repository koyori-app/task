//! 管理者によるユーザー管理（`/v1/admin/users`）のユースケース。

use crate::db_handle::DbConn;
use chrono::Utc;
use sea_orm::prelude::Uuid;
use sea_orm::sea_query::{Expr, LockType};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection,
    EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, TransactionTrait,
};

use crate::auth::{AuthError, create_password_hash_async};
use crate::email::normalize_email;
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

/// 最後の1人の管理者を削除/降格できないようにするガード。
pub async fn ensure_not_last_admin<C: ConnectionTrait>(
    db: &C,
    target_id: Uuid,
) -> Result<(), AppError> {
    let target = users::Entity::find_by_id(target_id)
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    if !target.is_admin {
        return Ok(());
    }
    let admin_count = users::Entity::find()
        .filter(users::Column::IsAdmin.eq(true))
        .count(db)
        .await?;
    if admin_count <= 1 {
        return Err(AppError::Forbidden);
    }
    Ok(())
}

async fn delete_user_cascade(db: &DatabaseConnection, user_id: Uuid) -> Result<(), AppError> {
    if table_exists(db, "tasks").await? && column_exists(db, "tasks", "deleted_at").await? {
        let owned = tasks::Entity::find()
            .filter(tasks::Column::CreatedBy.eq(user_id))
            .filter(tasks::Column::DeletedAt.is_null())
            .all(db)
            .await?;
        let now = Utc::now();
        for task in owned {
            let mut active: tasks::ActiveModel = task.into();
            active.deleted_at = Set(Some(now.into()));
            active.updated_at = Set(now.into());
            active.update(db).await?;
        }
    }

    if table_exists(db, "task_assignees").await? {
        execute_bound(
            db,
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
    if table_exists(db, "tenant_members").await? {
        tenant_members::Entity::delete_many()
            .filter(tenant_members::Column::UserId.eq(user_id))
            .filter(tenant_members::Column::Role.ne(TenantRole::Owner))
            .exec(db)
            .await?;
    }

    if table_exists(db, "personal_tokens").await?
        && column_exists(db, "personal_tokens", "revoked").await?
    {
        crate::auth::revoke_user_personal_tokens(db, user_id).await?;
    }

    if column_exists(db, "users", "sessions_revoked_at").await? {
        revoke_user_sessions(db, user_id).await?;
    }

    if table_exists(db, "totp_credentials").await? || table_exists(db, "recovery_codes").await? {
        reset_2fa_for_user(db, user_id).await?;
    }

    if table_exists(db, "passkeys").await? {
        execute_bound(
            db,
            "DELETE FROM passkeys WHERE user_id = ?",
            vec![user_id.into()],
        )
        .await?;
    }
    if table_exists(db, "oauth_connections").await? {
        execute_bound(
            db,
            "DELETE FROM oauth_connections WHERE user_id = ?",
            vec![user_id.into()],
        )
        .await?;
    }

    let txn = db.begin().await?;

    let tombstone_email = format!("deleted+{user_id}@invalid.local");
    let tombstone_username = format!("deleted-{user_id}");
    let user = users::Entity::find_by_id(user_id)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    let mut active: users::ActiveModel = user.into();
    active.email = Set(tombstone_email);
    active.username = Set(tombstone_username);
    active.password_hash = Set(None);
    active.is_suspended = Set(true);
    active.is_admin = Set(false);
    active.email_verified = Set(false);
    active.update(&txn).await?;
    txn.commit().await?;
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
pub async fn update_user<C: DbConn>(
    db: &C,
    actor_id: Uuid,
    id: Uuid,
    is_admin: Option<bool>,
    is_suspended: Option<bool>,
) -> Result<UpdatedUser, AppError> {
    let db = db.conn();
    if is_admin == Some(false) && actor_id == id {
        return Err(AppError::Forbidden);
    }

    let user = find_human_user(db, id).await?;

    if is_admin == Some(false) && user.is_admin {
        ensure_not_last_admin(db, id).await?;
    }

    if is_suspended == Some(true) && user.is_admin {
        ensure_not_last_admin(db, id).await?;
    }

    let before_admin = user.is_admin;
    let before_suspended = user.is_suspended;

    if !before_suspended && is_suspended == Some(true) {
        revoke_user_sessions(db, id).await?;
        crate::auth::revoke_user_personal_tokens(db, id).await?;
    }

    let mut active: users::ActiveModel = user.into();
    if let Some(v) = is_admin {
        active.is_admin = Set(v);
    }
    if let Some(v) = is_suspended {
        active.is_suspended = Set(v);
    }
    let model = active.update(db).await?;
    Ok(UpdatedUser {
        model,
        before_admin,
        before_suspended,
    })
}

/// 利用者を強制削除（墓標化）する。返すのは削除前の行。
pub async fn delete_user(
    db: &impl DbConn<Conn = DatabaseConnection>,
    actor_id: Uuid,
    id: Uuid,
) -> Result<users::Model, AppError> {
    let db = db.conn();
    if actor_id == id {
        return Err(AppError::Forbidden);
    }

    let user = find_human_user(db, id).await?;

    if user.is_admin {
        ensure_not_last_admin(db, id).await?;
    }

    delete_user_cascade(db, id).await?;
    Ok(user)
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
    let user = users::Entity::find_by_id(id)
        // FOR UPDATE にしない。recovery_codes の INSERT の外部キーの検査（FOR KEY SHARE）を待たせると、リカバリーコードの再生成と待ち合う
        .lock(LockType::NoKeyUpdate)
        .one(&txn)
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
