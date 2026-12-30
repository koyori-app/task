//! 2FA（TOTP・リカバリーコード）のユースケース。
//!
//! 暗号・試行回数などの部品は [`crate::totp`] にある。セッションの操作は handler が持つ。

use crate::db_handle::DbConn;
use chrono::Utc;
use sea_orm::prelude::Uuid;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection,
    EntityTrait, QueryFilter, TransactionTrait,
};

use common::cache::redis::RedisConnection;
use common::error::AppError;
use common::settings::Settings;
use entity::tenant_members::TenantRole;
use entity::{recovery_codes, tenants, totp_credentials, users};
use payload::auth_2fa::TotpSetupResponse;

use crate::audit::{self, AuditOrigin};
use crate::auth::AuthError;
use crate::login_session::{user_in_require_2fa_tenant, user_satisfies_2fa};
use crate::tenant_icon::lock_tenant_as;
use crate::totp::{
    self, clear_2fa_attempts, consume_totp_step, decrypt_totp_secret, encrypt_totp_secret,
    generate_recovery_codes, generate_totp_secret_base32, hash_recovery_code, mark_totp_verified,
    matched_totp_step, normalize_recovery_code, otpauth_uri, qr_code_png_data_uri,
    recovery_code_matches, replace_unverified_totp_secret,
};
use crate::user_guard::{lock_user_2fa, lock_user_ref};

async fn load_user<C: ConnectionTrait>(db: &C, user_id: Uuid) -> Result<users::Model, AuthError> {
    users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(AuthError::Unauthorized)
}

async fn insert_recovery_code_hashes(
    txn: &sea_orm::DatabaseTransaction,
    user_id: Uuid,
    codes: &[String],
    recovery_secret: &str,
) -> Result<(), AuthError> {
    let created_at = Utc::now().into();
    let models: Result<Vec<recovery_codes::ActiveModel>, AuthError> = codes
        .iter()
        .map(|code| {
            let normalized = normalize_recovery_code(code);
            let hash = hash_recovery_code(&normalized, recovery_secret)?;
            Ok(recovery_codes::ActiveModel {
                id: Set(Uuid::new_v4()),
                user_id: Set(user_id),
                code_hash: Set(hash),
                used_at: Set(None),
                created_at: Set(created_at),
            })
        })
        .collect();
    recovery_codes::Entity::insert_many(models?)
        .exec(txn)
        .await?;
    Ok(())
}

/// TOTP かリカバリーコードで本人を確かめる。試行の予約を最初に行う。
pub async fn verify_totp_or_recovery(
    db: &impl DbConn<Conn = DatabaseConnection>,
    redis: &RedisConnection,
    settings: &Settings,
    user_id: Uuid,
    code: Option<&str>,
    recovery_code: Option<&str>,
) -> Result<(), AuthError> {
    let db = db.conn();
    let attempt = totp::reserve_2fa_attempt(redis, user_id).await?;

    if let Some(recovery) = recovery_code {
        let normalized = normalize_recovery_code(recovery);
        let candidate_hash = hash_recovery_code(&normalized, &settings.recovery_code_secret)?;

        let txn = db.begin().await?;
        let codes = recovery_codes::Entity::find()
            .filter(recovery_codes::Column::UserId.eq(user_id))
            .filter(recovery_codes::Column::UsedAt.is_null())
            .all(&txn)
            .await?;

        let mut matched_id: Option<Uuid> = None;
        for stored in codes {
            if recovery_code_matches(&stored.code_hash, &candidate_hash) {
                matched_id = Some(stored.id);
                break;
            }
        }

        if let Some(id) = matched_id {
            let result = recovery_codes::Entity::update_many()
                .col_expr(
                    recovery_codes::Column::UsedAt,
                    Expr::value(Some(Utc::now())),
                )
                .filter(recovery_codes::Column::Id.eq(id))
                .filter(recovery_codes::Column::UsedAt.is_null())
                .exec(&txn)
                .await?;

            if result.rows_affected == 1 {
                txn.commit().await?;
                clear_2fa_attempts(redis, user_id).await?;
                return Ok(());
            }
            txn.rollback().await?;
            return Err(AuthError::InvalidTwoFactorCode);
        }

        txn.rollback().await?;
        return Err(attempt.failure());
    }

    let code = code.ok_or(AuthError::InvalidTwoFactorCode)?;
    let cred = totp_credentials::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(AuthError::TwoFactorNotEnabled)?;
    if !cred.is_verified {
        return Err(AuthError::TwoFactorNotEnabled);
    }
    let secret = decrypt_totp_secret(&cred.secret_enc, &settings.totp_encryption_key)?;
    let user = users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(AuthError::Unauthorized)?;
    if let Some(step) = matched_totp_step(&secret, &settings.totp_issuer, &user.email, code.trim())?
        && consume_totp_step(db, user_id, &cred.secret_enc, step).await?
    {
        clear_2fa_attempts(redis, user_id).await?;
        Ok(())
    } else {
        Err(attempt.failure())
    }
}

/// TOTP の秘密を作って保存し、登録用の URI と QR コードを返す。
pub async fn start_totp_setup(
    db: &impl DbConn<Conn = DatabaseConnection>,
    settings: &Settings,
    user_id: Uuid,
) -> Result<TotpSetupResponse, AuthError> {
    let db = db.conn();
    let txn = db.begin().await?;
    // 認証の後に停止・強制削除された利用者に、認証情報を足さない
    let user_model = lock_user_ref(&txn, user_id)
        .await?
        .ok_or(AuthError::Unauthorized)?;
    if user_model.is_suspended {
        return Err(AuthError::Suspended);
    }
    if user_model.totp_enabled {
        return Err(AuthError::TwoFactorAlreadyEnabled);
    }

    let secret_plain = generate_totp_secret_base32()?;
    let secret_enc = encrypt_totp_secret(&secret_plain, &settings.totp_encryption_key)?;

    // 先の確認の後に verify-setup が検証済みにしていれば、その行を消さずに断る
    if !replace_unverified_totp_secret(&txn, user_id, &secret_enc).await? {
        return Err(AuthError::TwoFactorAlreadyEnabled);
    }
    txn.commit().await?;

    let uri = otpauth_uri(&secret_plain, &settings.totp_issuer, &user_model.email)?;
    let qr = qr_code_png_data_uri(&uri)?;

    Ok(TotpSetupResponse {
        otpauth_uri: uri,
        qr_code_png: qr,
    })
}

/// 初回のコードを検証して 2FA を有効にし、リカバリーコードを返す。
pub async fn complete_totp_setup(
    db: &impl DbConn<Conn = DatabaseConnection>,
    redis: &RedisConnection,
    settings: &Settings,
    user_id: Uuid,
    code: &str,
) -> Result<Vec<String>, AuthError> {
    let db = db.conn();
    let user_model = load_user(db, user_id).await?;
    if user_model.totp_enabled {
        return Err(AuthError::TwoFactorAlreadyEnabled);
    }

    let cred = totp_credentials::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(AuthError::TwoFactorNotEnabled)?;
    if cred.is_verified {
        return Err(AuthError::TwoFactorAlreadyEnabled);
    }

    let attempt = totp::reserve_2fa_attempt(redis, user_id).await?;

    let secret = decrypt_totp_secret(&cred.secret_enc, &settings.totp_encryption_key)?;
    let Some(step) = matched_totp_step(
        &secret,
        &settings.totp_issuer,
        &user_model.email,
        code.trim(),
    )?
    else {
        return Err(attempt.failure());
    };

    let codes = generate_recovery_codes();
    let txn = db.begin().await?;
    // 2FA の状態を書く経路と管理者の強制リセットを users の行で直列にし、停止中なら有効にしない
    let user = lock_user_2fa(&txn, user_id)
        .await?
        .ok_or(AuthError::Unauthorized)?;
    if user.is_suspended {
        return Err(AuthError::Suspended);
    }

    // 検証の間に setup が秘密を入れ替えたか、同時の verify-setup が先に通っていれば有効にしない
    if !mark_totp_verified(&txn, user_id, &cred.secret_enc, step).await? {
        txn.rollback().await?;
        return Err(attempt.failure());
    }

    recovery_codes::Entity::delete_many()
        .filter(recovery_codes::Column::UserId.eq(user_id))
        .exec(&txn)
        .await?;

    insert_recovery_code_hashes(&txn, user_id, &codes, &settings.recovery_code_secret).await?;

    let mut user_active: users::ActiveModel = user.into();
    user_active.totp_enabled = Set(true);
    user_active.update(&txn).await?;

    txn.commit().await?;

    clear_2fa_attempts(redis, user_id).await?;
    Ok(codes)
}

/// コードを検証して 2FA を無効にする。
pub async fn disable_totp(
    db: &impl DbConn<Conn = DatabaseConnection>,
    redis: &RedisConnection,
    settings: &Settings,
    user_id: Uuid,
    code: Option<&str>,
    recovery_code: Option<&str>,
) -> Result<(), AuthError> {
    let db = db.conn();
    let user = load_user(db, user_id).await?;
    if !user.totp_enabled {
        return Err(AuthError::TwoFactorNotEnabled);
    }
    // テナントの 2FA 強制ポリシー（require_2fa=true）が有効なユーザーは
    // 自分で 2FA を無効化できない。コード検証を消費する前に弾く。
    if user_in_require_2fa_tenant(db, user_id).await? {
        return Err(AuthError::Forbidden);
    }
    verify_totp_or_recovery(db, redis, settings, user_id, code, recovery_code).await?;

    let txn = db.begin().await?;
    // 2FA の状態を書く他の経路（作り直し・管理者の強制リセット）と users の行で直列にする
    let user = lock_user_2fa(&txn, user_id)
        .await?
        .ok_or(AuthError::Unauthorized)?;
    let mut user_active: users::ActiveModel = user.into();
    user_active.totp_enabled = Set(false);
    user_active.update(&txn).await?;
    totp_credentials::Entity::delete_by_id(user_id)
        .exec(&txn)
        .await?;
    recovery_codes::Entity::delete_many()
        .filter(recovery_codes::Column::UserId.eq(user_id))
        .exec(&txn)
        .await?;
    txn.commit().await?;
    Ok(())
}

/// コードを検証してリカバリーコードを作り直す。
pub async fn regenerate_recovery_codes(
    db: &impl DbConn<Conn = DatabaseConnection>,
    redis: &RedisConnection,
    settings: &Settings,
    user_id: Uuid,
    code: &str,
) -> Result<Vec<String>, AuthError> {
    let db = db.conn();
    let user = load_user(db, user_id).await?;
    if !user.totp_enabled {
        return Err(AuthError::TwoFactorNotEnabled);
    }
    verify_totp_or_recovery(db, redis, settings, user_id, Some(code), None).await?;

    let codes = generate_recovery_codes();
    let txn = db.begin().await?;
    // lock_user_ref（FOR KEY SHARE）では管理者の強制リセットの後ろに並ばないので、lock_user_2fa で取る
    let user = lock_user_2fa(&txn, user_id)
        .await?
        .ok_or(AuthError::Unauthorized)?;
    if user.is_suspended {
        return Err(AuthError::Suspended);
    }
    // コードの検証の後に 2FA が外されていれば、外れた 2FA にコードを残さない
    if !user.totp_enabled {
        return Err(AuthError::TwoFactorNotEnabled);
    }
    recovery_codes::Entity::delete_many()
        .filter(recovery_codes::Column::UserId.eq(user_id))
        .exec(&txn)
        .await?;
    insert_recovery_code_hashes(&txn, user_id, &codes, &settings.recovery_code_secret).await?;
    txn.commit().await?;
    Ok(codes)
}

/// テナントの 2FA 強制ポリシーを変える。ロールはテナント行のロックの中でも確かめる。
pub async fn set_tenant_require_2fa(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: Uuid,
    user_id: Uuid,
    enabled: bool,
    origin: AuditOrigin,
) -> Result<tenants::Model, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    let tenant = lock_tenant_as(&txn, tenant_id, user_id, TenantRole::can_administer).await?;
    // 2FA を満たさない本人が有効にすると、自分もテナントの口から締め出される
    if enabled && !user_satisfies_2fa(&txn, user_id).await? {
        return Err(AppError::ForbiddenDetail("2fa-setup-required".into()));
    }

    let before = tenant.require_2fa;
    let mut active: tenants::ActiveModel = tenant.into();
    active.require_2fa = Set(enabled);
    let updated = active.update(&txn).await?;
    if before != enabled {
        audit::record(
            &txn,
            user_id,
            "tenant.require_2fa.update",
            "tenant",
            &tenant_id.to_string(),
            Some(tenant_id),
            Some(serde_json::json!({ "before": before, "after": enabled })),
            origin,
        )
        .await?;
    }
    txn.commit().await?;
    Ok(updated)
}
