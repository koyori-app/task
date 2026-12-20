//! Koyori Desktop の認証（Authorization Code + PKCE、loopback）。
//! 規則は docs/dev/design/personal-access-tokens-authz.md の「Desktop 認証」。

use crate::db_handle::DbConn;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{Duration, Utc};
use common::cache::redis::RedisConnection;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::auth::AuthError;
use common::error::AppError;
use entity::{device_tokens, users};

/// 認可コードの寿命。
pub const CODE_TTL_SECS: u64 = 300;
/// Device Token の寿命。期限切れは 401 で、Desktop はブラウザ承認をやり直す。
pub const DEVICE_TOKEN_TTL_DAYS: i64 = 90;
/// `last_used_at` を書き直す間隔。Desktop は 30 秒ごとにポーリングするので、毎回は書かない。
const LAST_USED_WRITE_INTERVAL_SECS: i64 = 300;

const KEY_CODE: &str = "desktop_auth:code:";
const KEY_TOKEN_RL: &str = "desktop_auth:token_rl:";
/// 交換エンドポイントの試行上限（接続元ごと・窓ごと）。
pub const TOKEN_RATE_LIMIT: i64 = 10;
const TOKEN_RATE_WINDOW_SECS: u64 = 60;

/// 認可コードに紐づけて Redis に置く値。
#[derive(Debug, Serialize, Deserialize)]
pub struct PendingCode {
    pub user_id: Uuid,
    pub code_challenge: String,
    pub name: String,
    /// 古い形式の未交換コードは 0 として扱い、交換時に拒否する。
    #[serde(default)]
    pub issued_at_ms: i64,
}

/// 認可コードの Redis キー。
pub fn code_key(code: &str) -> String {
    format!("{KEY_CODE}{code}")
}

/// S256 の code_challenge（`BASE64URL(SHA256(code_verifier))`）。
pub fn s256_challenge(code_verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(code_verifier.as_bytes()))
}

/// 32 バイト乱数の認可コードを発行し、TTL 付きで保存する。
pub async fn issue_code(
    redis: &RedisConnection,
    pending: &PendingCode,
) -> Result<String, anyhow::Error> {
    let mut buf = [0u8; 32];
    crate::random::fill(&mut buf);
    let code = URL_SAFE_NO_PAD.encode(buf);

    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire: {e}"))?;
    let _: () = redis::cmd("SET")
        .arg(code_key(&code))
        .arg(serde_json::to_string(pending)?)
        .arg("EX")
        .arg(CODE_TTL_SECS)
        .query_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis SET desktop code: {e}"))?;
    Ok(code)
}

/// 認可コードを GETDEL で一度きり取り出す。無効・期限切れ・再利用は `None`。
pub async fn take_code(
    redis: &RedisConnection,
    code: &str,
) -> Result<Option<PendingCode>, anyhow::Error> {
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire: {e}"))?;
    let payload: Option<String> = redis::cmd("GETDEL")
        .arg(code_key(code))
        .query_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis GETDEL desktop code: {e}"))?;
    payload
        .map(|s| serde_json::from_str(&s).map_err(|e| anyhow::anyhow!("desktop code decode: {e}")))
        .transpose()
}

/// 交換エンドポイントの試行を 1 回数え、窓内の上限以内なら true。
///
/// `client_key` は `TRUSTED_PROXY_HOPS` で決まる接続元の IP（`handler::client_ip`）。
/// code は 256 bit で総当たりは成立せず、これは多重の守りの 1 枚。
pub async fn try_acquire_token_attempt(
    redis: &RedisConnection,
    client_key: &str,
) -> Result<bool, anyhow::Error> {
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire: {e}"))?;
    let key = format!("{KEY_TOKEN_RL}{client_key}");
    let (count, _): (i64, i64) = redis::pipe()
        .atomic()
        .cmd("INCR")
        .arg(&key)
        .cmd("EXPIRE")
        .arg(&key)
        .arg(TOKEN_RATE_WINDOW_SECS)
        .arg("NX")
        .query_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis desktop token rate limit: {e}"))?;
    Ok(count <= TOKEN_RATE_LIMIT)
}

/// Device Token を発行して保存し、(平文, 行) を返す。平文はこの呼び出し元が 1 度だけ返す。
pub async fn create_device_token(
    db: &impl DbConn<Conn = DatabaseConnection>,
    secret: &str,
    user_id: Uuid,
    name: String,
    authorized_at: chrono::DateTime<Utc>,
) -> Result<(String, device_tokens::Model), anyhow::Error> {
    let db = db.conn();
    let (token, token_hash) = crate::auth::generate_device_token(secret)
        .map_err(|e| anyhow::anyhow!("generate device token: {e}"))?;
    let now = Utc::now();
    let model = device_tokens::ActiveModel {
        id: Set(Uuid::new_v4()),
        user_id: Set(user_id),
        name: Set(name),
        token_last_four: Set(token[token.len().saturating_sub(4)..].to_string()),
        token_hash: Set(token_hash),
        expires_at: Set((now + Duration::days(DEVICE_TOKEN_TTL_DAYS)).into()),
        last_used_at: Set(None),
        revoked_at: Set(None),
        // 交換中に全失効が走っても、承認時刻より後の失効をすり抜けない。
        created_at: Set(authorized_at.into()),
    }
    .insert(db)
    .await?;
    Ok((token, model))
}

/// 認証に使われた Device Token の `last_used_at` を、間隔を空けて更新する。
pub async fn record_device_token_use(
    db: &impl DbConn<Conn = DatabaseConnection>,
    token: &device_tokens::Model,
) -> Result<(), sea_orm::DbErr> {
    let db = db.conn();
    let now = Utc::now();
    let stale = token.last_used_at.is_none_or(|t| {
        now.signed_duration_since(t).num_seconds() >= LAST_USED_WRITE_INTERVAL_SECS
    });
    if stale {
        let mut active: device_tokens::ActiveModel = token.clone().into();
        active.last_used_at = Set(Some(now.into()));
        active.update(db).await?;
    }
    Ok(())
}

/// code を承認した利用者が、今も Device Token を受け取れるかを確かめる。
/// 不在・bot・停止・承認より後の全失効は `Unauthorized`。
pub async fn ensure_code_user<C: DbConn>(
    db: &C,
    user_id: Uuid,
    issued_at_ms: i64,
) -> Result<(), AuthError> {
    let db = db.conn();
    let user = users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(AuthError::Unauthorized)?;
    if user.is_bot()
        || user.is_suspended
        || user
            .sessions_revoked_at
            .is_some_and(|revoked_at| revoked_at.timestamp_millis() >= issued_at_ms)
    {
        return Err(AuthError::Unauthorized);
    }
    Ok(())
}

/// 利用者の有効な端末（失効済み・期限切れ・全失効より前のものを除く）を新しい順に返す。
pub async fn list_devices<C: DbConn>(
    db: &C,
    user_id: Uuid,
) -> Result<Vec<device_tokens::Model>, AppError> {
    let db = db.conn();
    let user = users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    let mut query = device_tokens::Entity::find()
        .filter(device_tokens::Column::UserId.eq(user_id))
        .filter(device_tokens::Column::RevokedAt.is_null())
        .filter(device_tokens::Column::ExpiresAt.gt(Utc::now()));
    if let Some(revoked_at) = user.sessions_revoked_at {
        query = query.filter(device_tokens::Column::CreatedAt.gt(revoked_at));
    }
    let rows = query
        .order_by_desc(device_tokens::Column::CreatedAt)
        .order_by_desc(device_tokens::Column::Id)
        .all(db)
        .await?;
    Ok(rows)
}

/// 端末を失効させる。`calling_device` は Device Token で呼ばれたときのその端末で、自身以外は `Forbidden`。
pub async fn revoke_device<C: DbConn>(
    db: &C,
    user_id: Uuid,
    id: Uuid,
    calling_device: Option<Uuid>,
) -> Result<(), AppError> {
    let db = db.conn();
    let row = device_tokens::Entity::find_by_id(id)
        .filter(device_tokens::Column::UserId.eq(user_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    if let Some(token_id) = calling_device
        && token_id != id
    {
        return Err(AppError::Forbidden);
    }
    if row.revoked_at.is_none() {
        let mut active: device_tokens::ActiveModel = row.into();
        active.revoked_at = Set(Some(Utc::now().into()));
        active.update(db).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s256_matches_rfc7636_appendix_b() {
        assert_eq!(
            s256_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }
}
