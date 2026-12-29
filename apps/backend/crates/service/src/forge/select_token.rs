//! リポジトリの選択トークン（Redis）の置き場。GitHub・GitLab・Forgejo で共通。
//!
//! キーの接頭辞と payload の型の組は、各 forge の `install_state` の中だけで決める。
//! payload は暗号化した利用者のトークンを含むことがあるので、エラーの文にもログにも出さない。

use std::sync::LazyLock;

use anyhow::Context;
use auth_core::state::StateStore;
use common::cache::redis::RedisConnection;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::oauth::state::RedisStateStore;

pub async fn store<T: Serialize>(
    redis: &RedisConnection,
    prefix: &str,
    token: &str,
    payload: &T,
    ttl_secs: u64,
) -> Result<(), anyhow::Error> {
    let value = serde_json::to_string(payload).with_context(|| format!("serialize {prefix}"))?;
    RedisStateStore::new(redis)
        .store(&format!("{prefix}{token}"), &value, ttl_secs)
        .await
}

/// 一覧の取得用。消さずに読む（確定するまで何度でも開ける）。
pub async fn peek<T: DeserializeOwned>(
    redis: &RedisConnection,
    prefix: &str,
    token: &str,
) -> Result<Option<T>, anyhow::Error> {
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire: {e}"))?;
    let raw: Option<String> = redis::cmd("GET")
        .arg(format!("{prefix}{token}"))
        .query_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis GET {prefix}: {e}"))?;
    raw.map(|raw| serde_json::from_str(&raw).with_context(|| format!("deserialize {prefix}")))
        .transpose()
}

/// GET + PEXPIRETIME + DEL を 1 回で行う。残り TTL ではなく失効時刻を取るのは、戻すまでに
/// かかった時間のぶん有効期限が延びるのを防ぐため。
static TAKE_SCRIPT: LazyLock<redis::Script> = LazyLock::new(|| {
    redis::Script::new(
        r#"
        local value = redis.call('GET', KEYS[1])
        if not value then
            return nil
        end
        local expires_at = redis.call('PEXPIRETIME', KEYS[1])
        redis.call('DEL', KEYS[1])
        return { value, tostring(expires_at) }
        "#,
    )
});

/// 連携を確定させる 1 リクエストだけを通す。戻り値は payload と失効時刻（Unix ミリ秒）。
///
/// [`peek`] は消さずに読むので、同じトークンでの POST が同時に走ると、どちらも検証を
/// 通り抜けて別々のリポジトリを書き込める。DB を触る直前にこれで権利を取り、取れなかった
/// 側は弾く。失効時刻は、後の処理が失敗したときに [`restore`] で戻すために返す。
pub async fn take<T: DeserializeOwned>(
    redis: &RedisConnection,
    prefix: &str,
    token: &str,
) -> Result<Option<(T, i64)>, anyhow::Error> {
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire: {e}"))?;
    let taken: Option<(String, String)> = TAKE_SCRIPT
        .key(format!("{prefix}{token}"))
        .invoke_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis take {prefix}: {e}"))?;
    let Some((raw, expires_at)) = taken else {
        return Ok(None);
    };
    Ok(Some((
        serde_json::from_str(&raw).with_context(|| format!("deserialize {prefix}"))?,
        expires_at
            .parse()
            .with_context(|| format!("parse expiry {prefix}"))?,
    )))
}

/// 取り上げたトークンを元の失効時刻のまま戻す。[`store`] を呼ぶと有効期限が延びてしまう。
/// 失効時刻を過ぎていれば、Redis がキーを残さない。
pub async fn restore<T: Serialize>(
    redis: &RedisConnection,
    prefix: &str,
    token: &str,
    payload: &T,
    expires_at_millis: i64,
) -> Result<(), anyhow::Error> {
    if expires_at_millis < 0 {
        // PEXPIRETIME が負を返すのは「キーはあるが期限が無い」ときで、この経路の書き方では
        // 起きない。起きたら戻せていないので痕跡を残す。
        tracing::warn!(prefix, "select token has no expiry; not restored");
        return Ok(());
    }
    let value = serde_json::to_string(payload).with_context(|| format!("serialize {prefix}"))?;
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire: {e}"))?;
    let _: () = redis::cmd("SET")
        .arg(format!("{prefix}{token}"))
        .arg(value)
        .arg("PXAT")
        .arg(expires_at_millis)
        .query_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis restore {prefix}: {e}"))?;
    Ok(())
}
