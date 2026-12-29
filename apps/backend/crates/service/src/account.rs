//! 自分のアカウント（ログイン・登録・メール確認・プロフィール）の DB アクセス。

use crate::db_handle::DbConn;
use std::collections::HashMap;

use sea_orm::{
    ActiveModelTrait, ActiveValue::NotSet, ActiveValue::Set, ColumnTrait, DatabaseConnection,
    DbErr, EntityTrait, QueryFilter, TransactionTrait,
};
use uuid::Uuid;

use crate::audit::AuditOrigin;
use crate::auth::AuthError;
use crate::avatar::delete_avatar_object;
use crate::storage::StorageBackend;
use crate::user_guard::lock_user;
use common::db::{is_postgres_unique_violation, with_transaction};
use common::error::AppError;
use entity::{system_settings, users};
use payload::users::UserSummary;

/// `PATCH /v1/auth/me` で送られた項目。
pub struct ProfileChanges {
    pub username: Option<String>,
    pub bio: Option<String>,
    pub avatar_url: Option<String>,
    pub clear_avatar_url: bool,
    pub developer_mode: Option<bool>,
    pub review_auto_approve: Option<bool>,
    pub review_auto_request_changes: Option<bool>,
}

pub async fn find_user_by_email<C: DbConn>(
    db: &C,
    email: &str,
) -> Result<Option<users::Model>, DbErr> {
    let db = db.conn();
    users::Entity::find()
        .filter(users::Column::Email.eq(email))
        .one(db)
        .await
}

pub async fn find_user<C: DbConn>(db: &C, id: Uuid) -> Result<Option<users::Model>, DbErr> {
    let db = db.conn();
    users::Entity::find_by_id(id).one(db).await
}

/// 新規登録を受け付けているかを確かめる。止めていれば `Forbidden`。
pub async fn ensure_registration_open(
    db: &impl DbConn<Conn = DatabaseConnection>,
) -> Result<(), AuthError> {
    let db = db.conn();
    common::system_settings::ensure_system_settings_row(db).await?;

    let settings = system_settings::Entity::find()
        .filter(system_settings::Column::Singleton.eq(true))
        .one(db)
        .await?
        .ok_or(AuthError::Internal(anyhow::anyhow!(
            "system_settings singleton row missing after ensure"
        )))?;

    if !settings.user_registration_enabled {
        return Err(AuthError::Forbidden);
    }
    Ok(())
}

/// 未確認の利用者を 1 人足す。メールが登録済みなら `DuplicateEmail`。
pub async fn insert_user(
    db: &impl DbConn<Conn = DatabaseConnection>,
    username: String,
    email: String,
    password_hash: String,
) -> Result<Uuid, AuthError> {
    let db = db.conn();
    let user = users::ActiveModel {
        account_kind: Set(entity::users::AccountKind::Human),
        bot_tenant_id: Set(None),
        id: Set(Uuid::new_v4()),
        username: Set(username),
        bio: Set(Some(String::new())),
        avatar_url: Set(None),
        avatar_storage_key: Set(None),
        email: Set(email),
        email_verified: Set(false),
        password_hash: Set(Some(password_hash)),
        is_admin: Set(false),
        is_suspended: Set(false),
        sessions_revoked_at: Set(None),
        totp_enabled: Set(false),
        developer_mode: Set(false),
        review_auto_approve: NotSet,
        review_auto_request_changes: NotSet,
    };

    with_transaction::<Uuid, AuthError, _>(db, |txn| {
        Box::pin(async move {
            let res = users::Entity::insert(user.clone())
                .exec(txn)
                .await
                .map_err(|e| {
                    if is_postgres_unique_violation(&e) {
                        AuthError::DuplicateEmail
                    } else {
                        AuthError::Internal(anyhow::anyhow!("insert user: {e}"))
                    }
                })?;

            Ok(res.last_insert_id)
        })
    })
    .await
}

/// メールを確認済みにする。今回確認したら `true`、既に確認済みなら `false`。
pub async fn mark_email_verified(
    db: &impl DbConn<Conn = DatabaseConnection>,
    user_id: Uuid,
) -> Result<bool, AuthError> {
    let db = db.conn();
    let txn = db.begin().await?;
    let user = lock_user(&txn, user_id).await?.ok_or_else(|| {
        AuthError::Internal(anyhow::anyhow!(
            "email verification token referenced missing user"
        ))
    })?;

    if user.is_bot() || user.is_tombstone() {
        return Err(AuthError::Forbidden);
    }
    if user.email_verified {
        return Ok(false);
    }

    let mut active: users::ActiveModel = user.into();
    active.email_verified = Set(true);
    active.update(&txn).await?;
    txn.commit().await?;

    Ok(true)
}

/// プロフィールを更新する。戻り値の 2 つ目は、commit の後に呼び出し側が消す古い画像のキー。
pub async fn update_profile(
    db: &impl DbConn<Conn = DatabaseConnection>,
    user_id: Uuid,
    changes: ProfileChanges,
    origin: AuditOrigin,
) -> Result<(users::Model, Option<String>), AuthError> {
    let db = db.conn();
    let ProfileChanges {
        username,
        bio,
        avatar_url,
        clear_avatar_url,
        developer_mode,
        review_auto_approve,
        review_auto_request_changes,
    } = changes;

    // 更新と監査ログを同一トランザクションに載せ、片方だけ残る状態を作らない。
    with_transaction::<_, AuthError, _>(db, move |txn| {
        Box::pin(async move {
            // 同時のアップロードの確定を待ってから読み、その結果との差を書く
            let current = lock_user(txn, user_id)
                .await?
                .ok_or(AuthError::UserNotFound)?;
            // 認証の後に停止・強制削除された利用者の行を書き換えない
            if current.is_suspended {
                return Err(AuthError::Suspended);
            }
            let before_username = current.username.clone();
            let mut active: users::ActiveModel = current.clone().into();
            let mut changed_fields = Vec::new();

            if let Some(username) = username
                && username != current.username
            {
                active.username = Set(username);
                changed_fields.push("username");
            }
            if let Some(bio) = bio
                && current.bio.as_deref() != Some(bio.as_str())
            {
                active.bio = Set(Some(bio));
                changed_fields.push("bio");
            }
            if clear_avatar_url && current.avatar_url.is_some() {
                active.avatar_url = Set(None);
                changed_fields.push("avatar_url");
            } else if let Some(avatar_url) = avatar_url
                && current.avatar_url.as_deref() != Some(avatar_url.as_str())
            {
                active.avatar_url = Set(Some(avatar_url));
                changed_fields.push("avatar_url");
            }
            if let Some(value) = developer_mode
                && value != current.developer_mode
            {
                active.developer_mode = Set(value);
                changed_fields.push("developer_mode");
            }
            if let Some(value) = review_auto_approve
                && value != current.review_auto_approve
            {
                active.review_auto_approve = Set(value);
                changed_fields.push("review_auto_approve");
            }
            if let Some(value) = review_auto_request_changes
                && value != current.review_auto_request_changes
            {
                active.review_auto_request_changes = Set(value);
                changed_fields.push("review_auto_request_changes");
            }

            // 指定の有無ではなく現在値との差を見て、同じ値の UPDATE と空の監査ログを残さない。
            if changed_fields.is_empty() {
                return Ok((current, None));
            }

            // 消去・外部 URL への置き換えで使われなくなるアップロード済み画像。コミット後に消す
            let orphaned_key = if changed_fields.contains(&"avatar_url") {
                current.avatar_storage_key.clone()
            } else {
                None
            };
            if orphaned_key.is_some() {
                active.avatar_storage_key = Set(None);
            }

            let updated = active.update(txn).await?;
            crate::audit::record(
                txn,
                user_id,
                "user.profile.update",
                "user",
                &user_id.to_string(),
                None,
                Some(serde_json::json!({
                    "changed_fields": changed_fields,
                    "username": {
                        "before": before_username,
                        "after": updated.username.clone(),
                    },
                })),
                origin,
            )
            .await?;
            Ok((updated, orphaned_key))
        })
    })
    .await
}

/// アップロード済みの画像をアバターにし、使われなくなった画像を消す。
pub async fn set_avatar(
    db: &impl DbConn<Conn = DatabaseConnection>,
    storage: &dyn StorageBackend,
    user_id: Uuid,
    new_url: String,
    new_key: String,
    origin: AuditOrigin,
) -> Result<users::Model, AppError> {
    let db = db.conn();
    let staged = async {
        let txn = db.begin().await?;
        // 同時の書き込みの確定を待ってから読み、その時点のキーを古いキーとして消す
        let current = lock_user(&txn, user_id).await?.ok_or(AppError::NotFound)?;
        // 認証の後に停止・強制削除された利用者の行に、画像を付け直さない
        if current.is_suspended {
            return Err(AppError::Forbidden);
        }
        let old_key = current.avatar_storage_key.clone();
        let mut active: users::ActiveModel = current.into();
        active.avatar_url = Set(Some(new_url));
        active.avatar_storage_key = Set(Some(new_key.clone()));
        let updated = active.update(&txn).await?;
        // update_me と同じ形にして、監査ログの読み手が経路で分岐しなくて済むようにする
        crate::audit::record(
            &txn,
            user_id,
            "user.profile.update",
            "user",
            &user_id.to_string(),
            None,
            Some(serde_json::json!({
                "changed_fields": ["avatar_url"],
                "username": {
                    "before": updated.username.clone(),
                    "after": updated.username.clone(),
                },
            })),
            origin,
        )
        .await?;
        Ok::<_, AppError>((txn, updated, old_key))
    }
    .await;
    let (txn, updated, old_key) = match staged {
        Ok(staged) => staged,
        Err(error) => {
            delete_avatar_object(storage, &new_key).await;
            return Err(error);
        }
    };
    // COMMIT の結果が不明な場合、新旧どちらの画像が現用か判定できない。
    txn.commit().await?;
    if let Some(key) = old_key {
        delete_avatar_object(storage, &key).await;
    }
    Ok(updated)
}

/// 編集者の ID を利用者の概要にする。消えた利用者は落とす
pub async fn user_summaries<C: DbConn>(
    db: &C,
    ids: impl IntoIterator<Item = Uuid>,
) -> Result<HashMap<Uuid, UserSummary>, AppError> {
    let db = db.conn();
    let ids: Vec<Uuid> = ids.into_iter().collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(users::Entity::find()
        .filter(users::Column::Id.is_in(ids))
        .all(db)
        .await?
        .into_iter()
        .map(|user| (user.id, UserSummary::from(user)))
        .collect())
}
