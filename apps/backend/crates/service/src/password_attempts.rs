//! パスワードを検める入口（ログイン・再認証・パスワードの変更）の試行回数の制限。
//! 規則は docs/dev/features/auth/password-reset.md の「パスワードの試行回数の制限」。
//!
//! 検める前に `INCR` で予約し、窓は最初の試行から固定（`EXPIRE ... NX`）。上限を超えた試行は
//! 検めずに 429 を返す。同時に来た要求もそれぞれ別の番号を得るので、上限を超えて検められない。

use std::sync::LazyLock;

use common::cache::redis::RedisConnection;
use redis::Script;
use uuid::Uuid;

use crate::auth::AuthError;

/// 窓（秒）。最初の試行から固定で、後の試行で伸びない。
pub const WINDOW_SECS: u64 = 900;
/// ログインのメールごとの上限。
pub const LOGIN_EMAIL_MAX: i64 = 10;
/// ログインの接続元ごとの上限。成功は 1 戻すので、残るのは失敗だけ。
pub const LOGIN_CLIENT_MAX: i64 = 50;
/// 再認証とパスワードの変更で共有する、利用者ごとの上限。
pub const USER_MAX: i64 = 5;

const KEY_PREFIX: &str = "pw_attempts:";

/// KEYS[i] の数が ARGV[i] の上限に 1 つでも達していれば、どれも増やさず 0 を返す。
/// 全部が上限未満のときだけ全部を 1 増やして 1 を返す。拒否した試行で、もう一方の鍵の残りを減らさない。
/// 最後の ARGV は窓（秒）。
static RESERVE_SCRIPT: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r#"
        local window = ARGV[#KEYS + 1]
        for i, key in ipairs(KEYS) do
            if tonumber(redis.call('GET', key) or '0') >= tonumber(ARGV[i]) then
                return 0
            end
        end
        for _, key in ipairs(KEYS) do
            redis.call('INCR', key)
            redis.call('EXPIRE', key, window, 'NX')
        end
        return 1
        "#,
    )
});

/// 数が正のときだけ 1 戻す。鍵が無い・0 以下のときに `DECR` すると負の数が残る
/// （窓が切り替わった後の払い戻しで起きる）。
static REFUND_SCRIPT: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r#"
        if tonumber(redis.call('GET', KEYS[1]) or '0') > 0 then
            redis.call('DECR', KEYS[1])
        end
        return 0
        "#,
    )
});

pub fn login_email_key(email: &str) -> String {
    format!("{KEY_PREFIX}login:email:{email}")
}

pub fn login_client_key(client: &str) -> String {
    format!("{KEY_PREFIX}login:client:{client}")
}

pub fn user_key(user_id: Uuid) -> String {
    format!("{KEY_PREFIX}user:{user_id}")
}

fn redis_err(what: &str, e: impl std::fmt::Display) -> AuthError {
    AuthError::Internal(anyhow::anyhow!("redis {what}: {e}"))
}

/// ログインの試行を、メールと接続元の両方に 1 回分予約する。どちらかが上限に達していたら、
/// どちらも数えずに 429。
/// 利用者の検索より前に呼ぶので、429 はメールの登録の有無で変わらない。
pub async fn reserve_login_attempt(
    redis: &RedisConnection,
    email: &str,
    client: &str,
) -> Result<(), AuthError> {
    let email_key = login_email_key(email);
    let client_key = login_client_key(client);
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| redis_err("acquire", e))?;
    let reserved: i64 = RESERVE_SCRIPT
        .key(&email_key)
        .key(&client_key)
        .arg(LOGIN_EMAIL_MAX)
        .arg(LOGIN_CLIENT_MAX)
        .arg(WINDOW_SECS)
        .invoke_async(&mut conn)
        .await
        .map_err(|e| redis_err("login attempt reserve", e))?;
    if reserved == 0 {
        return Err(AuthError::TooManyRequests);
    }
    Ok(())
}

/// パスワードが正しかったログインの後に呼ぶ。メールの数は消し、接続元はこの要求の 1 回分だけ戻す
/// （自分の account でのログインで接続元の数を 0 に戻せないように）。
pub async fn clear_login_attempts(
    redis: &RedisConnection,
    email: &str,
    client: &str,
) -> Result<(), AuthError> {
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| redis_err("acquire", e))?;
    let _: () = redis::cmd("DEL")
        .arg(login_email_key(email))
        .query_async(&mut conn)
        .await
        .map_err(|e| redis_err("login attempt del", e))?;
    let _: i64 = REFUND_SCRIPT
        .key(login_client_key(client))
        .invoke_async(&mut conn)
        .await
        .map_err(|e| redis_err("login attempt refund", e))?;
    Ok(())
}

/// 再認証・パスワードの変更で、現在のパスワードを検める前に 1 回分予約する。上限を超えたら 429。
pub async fn reserve_password_check(
    redis: &RedisConnection,
    user_id: Uuid,
) -> Result<(), AuthError> {
    let key = user_key(user_id);
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| redis_err("acquire", e))?;
    let reserved: i64 = RESERVE_SCRIPT
        .key(&key)
        .arg(USER_MAX)
        .arg(WINDOW_SECS)
        .invoke_async(&mut conn)
        .await
        .map_err(|e| redis_err("password check reserve", e))?;
    if reserved == 0 {
        return Err(AuthError::TooManyRequests);
    }
    Ok(())
}

/// 現在のパスワードが正しかったときに呼び、利用者の数を消す。
pub async fn clear_password_checks(
    redis: &RedisConnection,
    user_id: Uuid,
) -> Result<(), AuthError> {
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| redis_err("acquire", e))?;
    let _: () = redis::cmd("DEL")
        .arg(user_key(user_id))
        .query_async(&mut conn)
        .await
        .map_err(|e| redis_err("password check del", e))?;
    Ok(())
}
