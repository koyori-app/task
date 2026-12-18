//! GitLab の連携フロー用の Redis の値（認可の state と、リポジトリの選択トークンと、
//! 解除のときに消せなかった Webhook の控え）。
//!
//! 選択トークンは利用者の OAuth2 のアクセストークンを暗号化して持つ。Redis の外
//! （URL のクエリ・ログ・API の応答・`apalis.jobs`）へは出さない。Webhook の控えと
//! 認可の state は利用者のトークンを持たない。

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
const LEFT_HOOK_PREFIX: &str = "gitlab_left_hook:";
pub const TTL_SECS: u64 = 600;
/// 解除のときに消せなかった Webhook を覚えておく秒数（7 日）。過ぎたら画面からは消せない
/// （GitLab の設定から手で消す）。
pub const LEFT_HOOK_TTL_SECS: u64 = 7 * 86_400;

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
    /// 解除のときに消せなかった Webhook を利用者のトークンで消すための認可なら、その控え
    /// （認可を始めるときに backend の控えから写す。画面からは受けない）。`None` は連携の認可
    #[serde(default)]
    pub remove_hook: Option<LeftHook>,
}

/// 解除のときに bot で消せなかった Webhook。どこの何を消すかは連携の行から写し、
/// 画面からは受けない（任意の hook を消させない）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftHook {
    /// 正規化した許可の一覧の URL
    pub instance_url: String,
    /// GitLab のプロジェクトの数値 ID
    pub repo_id: i64,
    pub webhook_id: i64,
    /// 画面に出す、解除したときのプロジェクトの表記（`group/sub/app`）
    pub repo_path: String,
    /// 画面に出す、Webhook の宛先
    pub webhook_url: String,
}

// PKCE の検証子（`code_verifier`）は認可の秘密なので Debug に出さない
impl std::fmt::Debug for GitlabOAuthState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitlabOAuthState")
            .field("tenant_id", &self.tenant_id)
            .field("project_id", &self.project_id)
            .field("user_id", &self.user_id)
            .field("instance_url", &self.instance_url)
            .field("remove_hook", &self.remove_hook)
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

fn left_hook_key(project_id: Uuid) -> String {
    format!("{LEFT_HOOK_PREFIX}{project_id}")
}

/// 解除のときに消せなかった Webhook を、task のプロジェクトごとに 1 つ覚える（あれば上書きする）。
pub async fn store_left_hook(
    redis: &RedisConnection,
    project_id: Uuid,
    hook: &LeftHook,
) -> Result<(), anyhow::Error> {
    let value = serde_json::to_string(hook).context("serialize gitlab left hook")?;
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire: {e}"))?;
    let _: () = redis::cmd("SET")
        .arg(left_hook_key(project_id))
        .arg(value)
        .arg("EX")
        .arg(LEFT_HOOK_TTL_SECS)
        .query_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis SET gitlab left hook: {e}"))?;
    Ok(())
}

pub async fn load_left_hook(
    redis: &RedisConnection,
    project_id: Uuid,
) -> Result<Option<LeftHook>, anyhow::Error> {
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire: {e}"))?;
    let raw: Option<String> = redis::cmd("GET")
        .arg(left_hook_key(project_id))
        .query_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis GET gitlab left hook: {e}"))?;
    raw.as_deref()
        .map(|raw| serde_json::from_str(raw).context("deserialize gitlab left hook"))
        .transpose()
}

/// 消した Webhook の控えを外す。今の控えが `hook` と同じときだけ外す（その間に別の解除で
/// 覚えた新しい控えを消さない）。
pub async fn clear_left_hook(
    redis: &RedisConnection,
    project_id: Uuid,
    hook: &LeftHook,
) -> Result<(), anyhow::Error> {
    let value = serde_json::to_string(hook).context("serialize gitlab left hook")?;
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire: {e}"))?;
    let _: i64 = CLEAR_IF_SAME_SCRIPT
        .key(left_hook_key(project_id))
        .arg(value)
        .invoke_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis clear gitlab left hook: {e}"))?;
    Ok(())
}

/// 値が同じときだけ消す。
static CLEAR_IF_SAME_SCRIPT: LazyLock<redis::Script> = LazyLock::new(|| {
    redis::Script::new(
        r#"
        if redis.call('GET', KEYS[1]) == ARGV[1] then
            return redis.call('DEL', KEYS[1])
        end
        return 0
        "#,
    )
});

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
            remove_hook: None,
        };
        let text = format!("{state:?}");
        assert!(!text.contains("VERIFIER-SECRET"), "{text}");
        assert!(text.contains("gitlab.example.com"), "{text}");
    }

    /// 前の版が Redis に置いた state（`remove_hook` の無い形）も読める
    #[test]
    fn oauth_state_without_remove_hook_reads_as_connect() {
        let raw = r#"{"tenant_id":"00000000-0000-0000-0000-000000000001","project_id":"00000000-0000-0000-0000-000000000002","user_id":"00000000-0000-0000-0000-000000000003","instance_url":"https://gitlab.example.com","code_verifier":"v"}"#;
        let state: GitlabOAuthState = serde_json::from_str(raw).unwrap();
        assert_eq!(state.remove_hook, None);
    }
}
