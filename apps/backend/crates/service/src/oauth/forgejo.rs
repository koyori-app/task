//! Forgejo の利用者のトークン（PR を本人の名義で承認・変更要求する）。
//!
//! サインイン・新規登録・再認証・連携のどれでも `oauth_connections` に provider = `forgejo`、
//! `instance_url` = インスタンスの URL で保存される。リフレッシュトークンは更新のたびに
//! 回転するので、更新は行をロックして直列にする（[`super::github_app`] と同じ形）。

use auth_core::client::refresh_access_token;
use auth_core::crypto::{decrypt_token, encrypt_token};
use chrono::Utc;
use entity::oauth_connections;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QuerySelect, TransactionTrait,
};
use uuid::Uuid;

use super::registry::{get_credentials, resolve_provider};
use super::settings::{FORGEJO_PROVIDER, OAuthSettings};

/// 期限がこれより近ければ、使う前に更新する（API を 1 往復するあいだに切れない余裕）。
const REFRESH_MARGIN_SECS: i64 = 60;

/// 本人名義の Forgejo 操作に使うトークンと、その Forgejo アカウント。
pub struct ForgejoUserToken {
    pub access_token: String,
    /// Forgejo のユーザー ID。改名しても変わらないので、自分のレビューの判定に使う
    pub forgejo_user_id: i64,
    pub login: String,
}

/// `user_ids` のうち `host_url` の Forgejo と連携している人の Forgejo ユーザー ID。
/// トークンは使わない（誰がどのアカウントかを照らし合わせるだけ）。
pub async fn forgejo_user_ids(
    db: &DatabaseConnection,
    host_url: &str,
    user_ids: &[Uuid],
) -> Result<Vec<i64>, anyhow::Error> {
    let rows: Vec<String> = oauth_connections::Entity::find()
        .filter(oauth_connections::Column::UserId.is_in(user_ids.iter().copied()))
        .filter(oauth_connections::Column::Provider.eq(FORGEJO_PROVIDER))
        .filter(oauth_connections::Column::InstanceUrl.eq(host_url))
        .select_only()
        .column(oauth_connections::Column::ProviderUserId)
        .into_tuple()
        .all(db)
        .await?;
    rows.iter()
        .map(|id| id.parse().map_err(anyhow::Error::from))
        .collect()
}

/// 期限が [`REFRESH_MARGIN_SECS`] より近ければ更新して返す。余裕を変えるなら
/// [`forgejo_user_token_with_margin`]。
pub async fn forgejo_user_token(
    db: &DatabaseConnection,
    settings: &OAuthSettings,
    host_url: &str,
    user_id: Uuid,
) -> Result<Option<ForgejoUserToken>, anyhow::Error> {
    forgejo_user_token_with_margin(db, settings, host_url, user_id, REFRESH_MARGIN_SECS).await
}

/// `user_id` が `host_url` の Forgejo と連携して保存したトークン。連携が無い・トークンが
/// 無ければ `Ok(None)`。
///
/// 期限が `refresh_margin_secs` 秒より近ければリフレッシュトークンで更新し、回転した新しいトークンを保存し直す。
/// 更新は連携の行を `FOR UPDATE` でロックして直列にする（並んだ 2 本目は回転済みの
/// リフレッシュトークンで失敗する）。ロックを待った側は更新済みの期限を読むので更新し直さない。
pub async fn forgejo_user_token_with_margin(
    db: &DatabaseConnection,
    settings: &OAuthSettings,
    host_url: &str,
    user_id: Uuid,
    refresh_margin_secs: i64,
) -> Result<Option<ForgejoUserToken>, anyhow::Error> {
    let txn = db.begin().await?;
    let Some(connection) = oauth_connections::Entity::find()
        .filter(oauth_connections::Column::UserId.eq(user_id))
        .filter(oauth_connections::Column::Provider.eq(FORGEJO_PROVIDER))
        .filter(oauth_connections::Column::InstanceUrl.eq(host_url))
        .lock_exclusive()
        .one(&txn)
        .await?
    else {
        return Ok(None);
    };
    let Some(access_token_enc) = connection.access_token_enc.clone() else {
        return Ok(None);
    };

    let forgejo_user_id: i64 = connection.provider_user_id.parse()?;
    let login = connection.provider_login.clone().unwrap_or_default();
    let key = settings.encryption_key.as_str();
    let expiring = connection.token_expires_at.is_some_and(|at| {
        at.with_timezone(&Utc) - Utc::now() < chrono::Duration::seconds(refresh_margin_secs)
    });

    if !expiring {
        txn.commit().await?;
        return Ok(Some(ForgejoUserToken {
            access_token: decrypt_token(key, &access_token_enc)?,
            forgejo_user_id,
            login,
        }));
    }

    // shortcut: HTTP の往復のあいだ行ロックを持つ。更新は 1 時間に 1 回程度なので待ちは問題にならない
    let refresh_token = decrypt_token(
        key,
        connection
            .refresh_token_enc
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("forgejo token expired and has no refresh token"))?,
    )?;
    // リダイレクトの先は検証できないので、追わないクライアントで更新する
    let http = crate::forgejo::client::http();
    let endpoints = resolve_provider(FORGEJO_PROVIDER, settings, Some(host_url))?
        .endpoints(http)
        .await?;
    let credentials = get_credentials(FORGEJO_PROVIDER, settings, Some(host_url))?;
    let token = refresh_access_token(http, &endpoints, &credentials, &refresh_token).await?;

    let mut active: oauth_connections::ActiveModel = connection.into();
    active.access_token_enc = Set(Some(encrypt_token(key, &token.access_token)?));
    if let Some(rotated) = &token.refresh_token {
        active.refresh_token_enc = Set(Some(encrypt_token(key, rotated)?));
    }
    active.token_expires_at = Set(token.expires_at.map(Into::into));
    active.updated_at = Set(Utc::now().into());
    active.update(&txn).await?;
    txn.commit().await?;

    Ok(Some(ForgejoUserToken {
        access_token: token.access_token,
        forgejo_user_id,
        login,
    }))
}
