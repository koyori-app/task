//! Forgejo の連携フロー用の Redis の値（認可の state と、リポジトリの選択トークン）。
//!
//! 選択トークンは利用者の OAuth2 のアクセストークンを暗号化して持つ。Redis の外
//! （URL のクエリ・ログ・API の応答・`apalis.jobs`）へは出さない。

use anyhow::Context;
use auth_core::state::StateStore;
use common::cache::redis::RedisConnection;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::forge::select_token;
use crate::oauth::state::RedisStateStore;

const STATE_PREFIX: &str = "forgejo_oauth_state:";
const SELECT_PREFIX: &str = "forgejo_select:";
pub const TTL_SECS: u64 = 600;

pub use crate::github::install_state::new_state_token;

/// 認可の開始から callback までの間に持つ値。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForgejoOAuthState {
    pub tenant_id: Uuid,
    pub project_id: Uuid,
    pub user_id: Uuid,
    /// 正規化した許可の一覧の URL
    pub instance_url: String,
    pub code_verifier: String,
}

/// callback からリポジトリの確定までの間に持つ値。
#[derive(Clone, Serialize, Deserialize)]
pub struct ForgejoSelectPayload {
    pub tenant_id: Uuid,
    pub project_id: Uuid,
    pub user_id: Uuid,
    pub instance_url: String,
    /// 利用者の OAuth2 のアクセストークン（AES-256-GCM）
    pub user_access_token_enc: String,
}

// トークンを出さない
impl std::fmt::Debug for ForgejoSelectPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForgejoSelectPayload")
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
    payload: &ForgejoOAuthState,
) -> Result<(), anyhow::Error> {
    let value = serde_json::to_string(payload).context("serialize forgejo oauth state")?;
    RedisStateStore::new(redis)
        .store(&format!("{STATE_PREFIX}{state}"), &value, TTL_SECS)
        .await
}

/// 取得と削除を原子的に行う（再利用防止）。
pub async fn consume_state(
    redis: &RedisConnection,
    state: &str,
) -> Result<Option<ForgejoOAuthState>, anyhow::Error> {
    let Some(raw) = RedisStateStore::new(redis)
        .consume(&format!("{STATE_PREFIX}{state}"))
        .await?
    else {
        return Ok(None);
    };
    Ok(Some(
        serde_json::from_str(&raw).context("deserialize forgejo oauth state")?,
    ))
}

pub async fn store_select_token(
    redis: &RedisConnection,
    token: &str,
    payload: &ForgejoSelectPayload,
) -> Result<(), anyhow::Error> {
    select_token::store(redis, SELECT_PREFIX, token, payload, TTL_SECS).await
}

/// 一覧の取得用。消さずに読む（確定するまで何度でも開ける）。
pub async fn peek_select_token(
    redis: &RedisConnection,
    token: &str,
) -> Result<Option<ForgejoSelectPayload>, anyhow::Error> {
    select_token::peek(redis, SELECT_PREFIX, token).await
}

/// 連携を確定させる 1 リクエストだけを通す。戻り値は payload と失効時刻（Unix ミリ秒）。
pub async fn take_select_token(
    redis: &RedisConnection,
    token: &str,
) -> Result<Option<(ForgejoSelectPayload, i64)>, anyhow::Error> {
    select_token::take(redis, SELECT_PREFIX, token).await
}

/// 取り上げたトークンを、元の失効時刻のまま戻す（有効期限は延ばさない）。
pub async fn restore_select_token(
    redis: &RedisConnection,
    token: &str,
    payload: &ForgejoSelectPayload,
    expires_at_millis: i64,
) -> Result<(), anyhow::Error> {
    select_token::restore(redis, SELECT_PREFIX, token, payload, expires_at_millis).await
}
