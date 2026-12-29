//! パスワードリセットトークンを Redis に保持する（メール認証と同様の双方向マッピング）。
//! リセットとパスワード変更の DB の更新もここに置く。

use crate::db_handle::DbConn;
use std::sync::LazyLock;

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, Condition, DatabaseConnection, EntityTrait,
    QueryFilter, TransactionTrait,
};
use uuid::Uuid;

use super::email::normalize_email;
use super::email_verification::STORE_TOKEN_SCRIPT;
use crate::auth::AuthError;
use crate::oauth::settings::OAuthSettings;
use crate::user_guard::lock_user;
use common::cache::redis::RedisConnection;
use entity::{oauth_connections, users};

static CONSUME_TOKEN_SCRIPT: LazyLock<redis::Script> = LazyLock::new(|| {
    redis::Script::new(
        r#"
        local user_id = redis.call('GET', KEYS[1])
        if not user_id then
            return nil
        end
        redis.call('DEL', KEYS[1])
        local user_key = ARGV[1] .. user_id
        if redis.call('GET', user_key) == ARGV[2] then
            redis.call('DEL', user_key)
        end
        return user_id
        "#,
    )
});

/// トークン有効期限（秒）。30 分。
pub const TOKEN_TTL_SECS: u64 = 30 * 60;
/// リセットメール送信のレートリミット（秒）。
pub const RATE_LIMIT_SECS: u64 = 60;

const KEY_TOKEN: &str = "pw_reset:t:";
const KEY_USER: &str = "pw_reset:u:";
const KEY_GEN: &str = "pw_reset:gen:";
const KEY_RL: &str = "pw_reset:rl:";

/// 管理者の発行のトークンを保存する。前のトークンと世代に関わらず置き換え、これより前に積まれた
/// ジョブの試行には置き換えさせない。
pub async fn store_token(
    redis: &RedisConnection,
    user_id: Uuid,
    token: &str,
) -> Result<(), anyhow::Error> {
    let now = Utc::now().timestamp_millis() as u64;
    store(redis, user_id, token, now, "").await?;
    Ok(())
}

/// リセットメールのジョブのトークンを保存する。`issued_at` はジョブを積んだ時刻（Unix ミリ秒）、
/// `task_id` はタスク ID（空にしない）。より新しい発行か、同時刻の別のジョブのトークンがあれば、
/// 何も書かずに `false` を返す。
pub async fn store_token_at(
    redis: &RedisConnection,
    user_id: Uuid,
    token: &str,
    issued_at: u64,
    task_id: &str,
) -> Result<bool, anyhow::Error> {
    store(redis, user_id, token, issued_at, task_id).await
}

async fn store(
    redis: &RedisConnection,
    user_id: Uuid,
    token: &str,
    issued_at: u64,
    task_id: &str,
) -> Result<bool, anyhow::Error> {
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire failed: {e}"))?;

    let applied: i32 = STORE_TOKEN_SCRIPT
        .key(format!("{KEY_USER}{user_id}"))
        .key(format!("{KEY_GEN}{user_id}"))
        .key(format!("{KEY_TOKEN}{token}"))
        .arg(KEY_TOKEN)
        .arg(user_id.to_string())
        .arg(token)
        .arg(TOKEN_TTL_SECS.to_string())
        .arg(issued_at.to_string())
        .arg(task_id)
        .invoke_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis store_token script: {e}"))?;

    Ok(applied == 1)
}

/// Returns the user id bound to a reset token without consuming it.
pub async fn lookup_token_user_id(
    redis: &RedisConnection,
    token: &str,
) -> Result<Option<Uuid>, anyhow::Error> {
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire: {e}"))?;
    let token_key = format!("{KEY_TOKEN}{token}");
    let raw: Option<String> = redis::cmd("GET")
        .arg(&token_key)
        .query_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis GET token: {e}"))?;
    let Some(s) = raw else {
        return Ok(None);
    };
    Ok(Some(
        Uuid::parse_str(s.trim()).map_err(|e| anyhow::anyhow!("invalid user id: {e}"))?,
    ))
}

pub async fn consume_token(
    redis: &RedisConnection,
    token: &str,
) -> Result<Option<Uuid>, anyhow::Error> {
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire failed: {e}"))?;

    let token_key = format!("{KEY_TOKEN}{token}");
    let raw: Option<String> = CONSUME_TOKEN_SCRIPT
        .key(&token_key)
        .arg(KEY_USER)
        .arg(token)
        .invoke_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis consume_token script: {e}"))?;

    let Some(s) = raw else {
        return Ok(None);
    };

    let uid =
        Uuid::parse_str(s.trim()).map_err(|e| anyhow::anyhow!("invalid user id in redis: {e}"))?;

    Ok(Some(uid))
}

pub async fn token_exists(redis: &RedisConnection, token: &str) -> Result<bool, anyhow::Error> {
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire failed: {e}"))?;

    let token_key = format!("{KEY_TOKEN}{token}");
    let exists: bool = redis::cmd("EXISTS")
        .arg(&token_key)
        .query_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis EXISTS: {e}"))?;

    Ok(exists)
}

pub async fn try_acquire_rate_limit(
    redis: &RedisConnection,
    email: &str,
) -> Result<bool, anyhow::Error> {
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire failed: {e}"))?;

    let key = format!("{KEY_RL}{}", normalize_email(email));

    let set_ok: Option<String> = redis::cmd("SET")
        .arg(&key)
        .arg("1")
        .arg("NX")
        .arg("EX")
        .arg(RATE_LIMIT_SECS)
        .query_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis SET NX rate limit: {e}"))?;

    Ok(set_ok.is_some())
}

/// リセットの対象の利用者が居ることを確かめる。不在・bot は `PasswordResetTokenNotFound`。
pub async fn ensure_reset_target<C: DbConn>(db: &C, user_id: Uuid) -> Result<(), AuthError> {
    let db = db.conn();
    let user = users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(AuthError::PasswordResetTokenNotFound)?;
    if user.is_bot() {
        return Err(AuthError::PasswordResetTokenNotFound);
    }
    Ok(())
}

/// パスワードを置き換え、PAT を失効させ、出所の確かでない OAuth の連携を外し、トークンを消費する。
/// 外した連携の件数を返す。
pub async fn complete_reset(
    db: &impl DbConn<Conn = DatabaseConnection>,
    redis: &RedisConnection,
    oauth_settings: &OAuthSettings,
    token: &str,
    user_id: Uuid,
    password_hash: String,
) -> Result<u64, AuthError> {
    let db = db.conn();
    let txn = db
        .begin()
        .await
        .map_err(|e| AuthError::Internal(e.into()))?;
    let user = lock_user(&txn, user_id)
        .await?
        .ok_or_else(|| AuthError::Internal(anyhow::anyhow!("user missing for token")))?;

    if user.is_bot() {
        return Err(AuthError::Forbidden);
    }
    // トークンの確認の後に強制削除された利用者に、パスワードを付け直さない
    if user.is_tombstone() {
        return Err(AuthError::InvalidPasswordResetToken);
    }
    let email_verified = user.email_verified;
    let mut active: users::ActiveModel = user.into();
    active.password_hash = Set(Some(password_hash));
    active.sessions_revoked_at = Set(Some(Utc::now().into()));
    active.update(&txn).await?;
    crate::auth::revoke_user_personal_tokens(&txn, user_id).await?;
    // reset の mail を受けた者が、この利用者の持ち主である。出所の確かでない OAuth の連携は外す:
    // email の確認がまだの利用者の連携は全て、確認済みの利用者でも許可の一覧に無い instance の
    // gitlab_selfhosted の連携。外した連携は、ログインした後に結び直せる
    let detached = oauth_connections::Entity::delete_many()
        .filter(oauth_connections::Column::UserId.eq(user_id))
        .filter(unconfirmed_connections(oauth_settings, email_verified))
        .exec(&txn)
        .await?
        .rows_affected;

    // 消費できなければ txn を drop してロールバックする。消費の後にコミットが失敗すると、
    // パスワードは変わらずトークンだけが失効する（利用者はリセットメールを取り直す）。
    let consumed_id = consume_token(redis, token)
        .await
        .map_err(AuthError::Internal)?
        .ok_or(AuthError::InvalidPasswordResetToken)?;
    if consumed_id != user_id {
        return Err(AuthError::Internal(anyhow::anyhow!(
            "token user_id mismatch"
        )));
    }
    txn.commit()
        .await
        .map_err(|e| AuthError::Internal(e.into()))?;
    Ok(detached)
}

/// password reset で外す OAuth の連携の条件。
fn unconfirmed_connections(settings: &OAuthSettings, email_verified: bool) -> Condition {
    if !email_verified {
        return Condition::all();
    }
    let outside = |provider: &str, allowed: Vec<String>| {
        Condition::all()
            .add(oauth_connections::Column::Provider.eq(provider))
            .add(
                Condition::any()
                    .add(oauth_connections::Column::InstanceUrl.is_null())
                    .add(oauth_connections::Column::InstanceUrl.is_not_in(allowed)),
            )
    };
    Condition::any()
        .add(outside(
            "gitlab_selfhosted",
            settings
                .gitlab_selfhosted_instances
                .iter()
                .map(|instance| instance.url.clone())
                .collect(),
        ))
        .add(outside(
            "forgejo",
            settings
                .forgejo_instances
                .iter()
                .map(|instance| instance.url.clone())
                .collect(),
        ))
}

/// ログイン中の利用者のパスワードを置き換え、PAT を失効させる。
pub async fn change_password(
    db: &impl DbConn<Conn = DatabaseConnection>,
    user: users::Model,
    password_hash: String,
) -> Result<(), AuthError> {
    let db = db.conn();
    let user_id = user.id;
    let txn = db
        .begin()
        .await
        .map_err(|e| AuthError::Internal(e.into()))?;
    let user = lock_user(&txn, user_id)
        .await?
        .ok_or(AuthError::Unauthorized)?;
    // 認証の後に停止・強制削除された利用者に、パスワードを付け直さない
    if user.is_suspended {
        return Err(AuthError::Suspended);
    }
    let mut active: users::ActiveModel = user.into();
    active.password_hash = Set(Some(password_hash));
    active.sessions_revoked_at = Set(Some(Utc::now().into()));
    active.update(&txn).await?;
    crate::auth::revoke_user_personal_tokens(&txn, user_id).await?;
    txn.commit()
        .await
        .map_err(|e| AuthError::Internal(e.into()))?;
    Ok(())
}
