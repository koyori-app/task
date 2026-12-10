//! GitLab の連携フロー用の Redis の値（認可の state と、リポジトリの選択トークン）。
//!
//! 選択トークンは利用者の OAuth2 のアクセストークンを暗号化して持つ。Redis の外
//! （URL のクエリ・ログ・API の応答・`apalis.jobs`）へは出さない。

use std::sync::LazyLock;

use anyhow::Context;
use auth_core::state::StateStore;
use common::cache::redis::RedisConnection;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::oauth::state::RedisStateStore;

const STATE_PREFIX: &str = "gitlab_oauth_state:";
const SELECT_PREFIX: &str = "gitlab_select:";
pub const TTL_SECS: u64 = 600;

pub use crate::github::install_state::new_state_token;

/// 認可の開始から callback までの間に持つ値。
#[derive(Clone, Serialize, Deserialize)]
pub struct GitlabOAuthState {
    pub tenant_id: Uuid,
    pub project_id: Uuid,
    pub user_id: Uuid,
    /// 正規化した許可の一覧の URL
    pub instance_url: String,
    pub code_verifier: String,
}

// PKCE の検証子（`code_verifier`）は認可の秘密なので Debug に出さない
impl std::fmt::Debug for GitlabOAuthState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitlabOAuthState")
            .field("tenant_id", &self.tenant_id)
            .field("project_id", &self.project_id)
            .field("user_id", &self.user_id)
            .field("instance_url", &self.instance_url)
            .finish_non_exhaustive()
    }
}

/// callback からリポジトリの確定までの間に持つ値。
#[derive(Clone, Serialize, Deserialize)]
pub struct GitlabSelectPayload {
    pub tenant_id: Uuid,
    pub project_id: Uuid,
    pub user_id: Uuid,
    pub instance_url: String,
    /// 利用者の OAuth2 のアクセストークン（AES-256-GCM）
    pub user_access_token_enc: String,
}

// トークンを出さない
impl std::fmt::Debug for GitlabSelectPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitlabSelectPayload")
            .field("tenant_id", &self.tenant_id)
            .field("project_id", &self.project_id)
            .field("user_id", &self.user_id)
            .field("instance_url", &self.instance_url)
            .finish_non_exhaustive()
    }
}

pub async fn store_state(
    redis: &RedisConnection,
    state: &str,
    payload: &GitlabOAuthState,
) -> Result<(), anyhow::Error> {
    let value = serde_json::to_string(payload).context("serialize gitlab oauth state")?;
    RedisStateStore::new(redis)
        .store(&format!("{STATE_PREFIX}{state}"), &value, TTL_SECS)
        .await
}

/// 取得と削除を原子的に行う（再利用防止）。
pub async fn consume_state(
    redis: &RedisConnection,
    state: &str,
) -> Result<Option<GitlabOAuthState>, anyhow::Error> {
    let Some(raw) = RedisStateStore::new(redis)
        .consume(&format!("{STATE_PREFIX}{state}"))
        .await?
    else {
        return Ok(None);
    };
    Ok(Some(
        serde_json::from_str(&raw).context("deserialize gitlab oauth state")?,
    ))
}

pub async fn store_select_token(
    redis: &RedisConnection,
    token: &str,
    payload: &GitlabSelectPayload,
) -> Result<(), anyhow::Error> {
    let value = serde_json::to_string(payload).context("serialize gitlab select payload")?;
    RedisStateStore::new(redis)
        .store(&format!("{SELECT_PREFIX}{token}"), &value, TTL_SECS)
        .await
}

fn decode<T: DeserializeOwned>(raw: &str) -> Result<T, anyhow::Error> {
    serde_json::from_str(raw).context("deserialize gitlab select payload")
}

/// 一覧の取得用。消さずに読む（確定するまで何度でも開ける）。
pub async fn peek_select_token(
    redis: &RedisConnection,
    token: &str,
) -> Result<Option<GitlabSelectPayload>, anyhow::Error> {
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire: {e}"))?;
    let raw: Option<String> = redis::cmd("GET")
        .arg(format!("{SELECT_PREFIX}{token}"))
        .query_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis GET gitlab select: {e}"))?;
    raw.as_deref().map(decode).transpose()
}

/// GET + PTTL + DEL を 1 回で行う。
static TAKE_SCRIPT: LazyLock<redis::Script> = LazyLock::new(|| {
    redis::Script::new(
        r#"
        local value = redis.call('GET', KEYS[1])
        if not value then
            return nil
        end
        local pttl = redis.call('PTTL', KEYS[1])
        redis.call('DEL', KEYS[1])
        return { value, tostring(pttl) }
        "#,
    )
});

/// 連携を確定させる 1 リクエストだけを通す。戻り値は payload と残り TTL（ミリ秒）。
pub async fn take_select_token(
    redis: &RedisConnection,
    token: &str,
) -> Result<Option<(GitlabSelectPayload, i64)>, anyhow::Error> {
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire: {e}"))?;
    let taken: Option<(String, String)> = TAKE_SCRIPT
        .key(format!("{SELECT_PREFIX}{token}"))
        .invoke_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis take gitlab select: {e}"))?;
    let Some((raw, pttl)) = taken else {
        return Ok(None);
    };
    Ok(Some((
        decode(&raw)?,
        pttl.parse().context("parse gitlab select pttl")?,
    )))
}

/// 取り上げたトークンを残り TTL のまま戻す（有効期限は延ばさない）。
pub async fn restore_select_token(
    redis: &RedisConnection,
    token: &str,
    payload: &GitlabSelectPayload,
    ttl_millis: i64,
) -> Result<(), anyhow::Error> {
    if ttl_millis <= 0 {
        return Ok(());
    }
    let value = serde_json::to_string(payload).context("serialize gitlab select payload")?;
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire: {e}"))?;
    let _: () = redis::cmd("SET")
        .arg(format!("{SELECT_PREFIX}{token}"))
        .arg(value)
        .arg("PX")
        .arg(ttl_millis)
        .query_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis restore gitlab select: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oauth_state_debug_hides_the_pkce_verifier() {
        let state = GitlabOAuthState {
            tenant_id: Uuid::new_v4(),
            project_id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            instance_url: "https://gitlab.example.com".into(),
            code_verifier: "VERIFIER-SECRET".into(),
        };
        let text = format!("{state:?}");
        assert!(!text.contains("VERIFIER-SECRET"), "{text}");
        assert!(text.contains("gitlab.example.com"), "{text}");
    }
}
