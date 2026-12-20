//! Forgejo の API クライアントを組み立てる唯一の場所。
//!
//! `forge_forgejo::ForgejoClient` は渡された URL を検証しないので、許可の一覧
//! （[`ForgejoSettings::instance`]）に在る instance の URL からだけ作る。資格情報の種別で
//! `Authorization` の方式が変わる（Bot のアクセストークンは `token`、利用者の OAuth2 の
//! トークンは `Bearer`）ので、種別ごとに構築関数を分け、ほかからは作らない。

use crate::db_handle::DbConn;
use std::sync::LazyLock;
use std::time::Duration;

use auth_core::crypto::decrypt_token;
use chrono::Utc;
use common::settings::ForgejoSettings;
use entity::oauth_connections;
use forge_core::Repository;
use forge_forgejo::ForgejoAuth;
pub use forge_forgejo::{ForgejoClient, ForgejoError, HookEvent, NewHook};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, prelude::Uuid};

use crate::oauth::{FORGEJO_PROVIDER, OAuthSettings};

const USER_AGENT: &str = "task-backend";

/// Forgejo へ送る要求の HTTP クライアント。リダイレクトの先は検証できないので追わない。
static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
        .expect("build forgejo http client")
});

/// Forgejo のトークン交換にも使う、リダイレクトを追わないクライアント。
pub fn http() -> &'static reqwest::Client {
    &HTTP
}

fn not_allowed(host_url: &str) -> anyhow::Error {
    anyhow::anyhow!("forgejo instance {host_url} is not in the allowlist")
}

/// インスタンスの Bot のトークン（`Authorization: token`）で作る。
pub fn bot_client(
    settings: &ForgejoSettings,
    host_url: &str,
) -> Result<ForgejoClient, anyhow::Error> {
    let instance = settings
        .instance(host_url)
        .ok_or_else(|| not_allowed(host_url))?;
    Ok(ForgejoClient::new(
        HTTP.clone(),
        instance.url.clone(),
        ForgejoAuth::AccessToken(instance.bot_token.clone()),
    )
    .with_user_agent(USER_AGENT))
}

/// 利用者の OAuth2 のアクセストークン（`Authorization: Bearer`）で作る。
pub fn user_client(
    settings: &ForgejoSettings,
    host_url: &str,
    token: &str,
) -> Result<ForgejoClient, anyhow::Error> {
    let instance = settings
        .instance(host_url)
        .ok_or_else(|| not_allowed(host_url))?;
    Ok(ForgejoClient::new(
        HTTP.clone(),
        instance.url.clone(),
        ForgejoAuth::OAuth(token.to_string()),
    )
    .with_user_agent(USER_AGENT))
}

/// 利用者が `oauth_connections` に保存した、期限内の Forgejo のアクセストークン。
///
/// 更新はしない（hook の削除のようなベストエフォートの操作で使う。切れていれば Bot に任せる）。
pub async fn saved_user_token(
    db: &impl DbConn<Conn = DatabaseConnection>,
    oauth: &OAuthSettings,
    host_url: &str,
    user_id: Uuid,
) -> Result<Option<String>, anyhow::Error> {
    let db = db.conn();
    let Some(row) = oauth_connections::Entity::find()
        .filter(oauth_connections::Column::UserId.eq(user_id))
        .filter(oauth_connections::Column::Provider.eq(FORGEJO_PROVIDER))
        .filter(oauth_connections::Column::InstanceUrl.eq(host_url))
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    let Some(enc) = row.access_token_enc else {
        return Ok(None);
    };
    if row.token_expires_at.is_some_and(|at| at <= Utc::now()) {
        return Ok(None);
    }
    Ok(Some(decrypt_token(&oauth.encryption_key, &enc)?))
}

/// 連携の解除・プロジェクトの削除の後に、Forgejo の hook を消してみる。
///
/// DB はもう確定しているので失敗は警告ログだけにする。残った hook は秘密鍵が無いので配信が
/// `403` になり、同じリポジトリへの次の接続で掃除される。解除した人の保存済みのトークン
/// （admin 権限を持つことが多い）→ Bot の順に試す。
pub async fn delete_webhook_best_effort(
    settings: &ForgejoSettings,
    user_token: Option<&str>,
    host_url: &str,
    repo: &Repository,
    webhook_id: i64,
) {
    let mut clients = Vec::new();
    if let Some(token) = user_token {
        clients.push(("user", user_client(settings, host_url, token)));
    }
    clients.push(("bot", bot_client(settings, host_url)));
    for (who, client) in clients {
        let result = match client {
            Ok(client) => client
                .delete_hook(repo, webhook_id)
                .await
                .map_err(anyhow::Error::from),
            Err(error) => Err(error),
        };
        match result {
            Ok(()) => return,
            Err(error) => tracing::warn!(
                error = %error,
                credential = who,
                host_url,
                owner = %repo.owner,
                name = %repo.name,
                webhook_id,
                "forgejo hook could not be deleted; it stays until the next connect sweeps it"
            ),
        }
    }
}
