//! OAuth 連携の保存と、コールバックで得た外部アカウントからの利用者の解決。
//!
//! セッションの操作・リダイレクト・確認メールの enqueue は handler が持つ。

use crate::db_handle::DbConn;
use auth_core::client::TokenResponse;
use auth_core::crypto::{decrypt_token, encrypt_token};
use auth_core::provider::ProviderUserInfo;
use auth_core::url_guard::normalize_instance_url;
use chrono::Utc;
use sea_orm::prelude::Uuid;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait,
    PaginatorTrait, QueryFilter, QuerySelect, TransactionTrait,
};
use tracing::warn;

use entity::{oauth_connections, system_settings, users};

use super::{FORGEJO_PROVIDER, LINK_ONLY_PROVIDERS, OAuthError, OAuthSettings, resolve_provider};
use crate::auth::create_password_hash_async;
use crate::db::{is_postgres_unique_violation, with_transaction};
use crate::email::normalize_email;
use crate::passkeys::count_user_passkeys;
use crate::user_guard::lock_user;

/// コールバックで決まった利用者。`verify_email_to` が `Some` なら、呼び出し側が確認メールを送る
/// （新しく作った利用者で、プロバイダーが email を確認済みと知らせなかった時だけ）。
pub struct ResolvedOAuthUser {
    pub user_id: Uuid,
    pub verify_email_to: Option<String>,
}

/// ログイン中の利用者が bot なら断る（bot は OAuth を始められない）。
pub async fn ensure_not_bot<C: DbConn>(db: &C, user_id: Uuid) -> Result<(), OAuthError> {
    let db = db.conn();
    let user = users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(OAuthError::Unauthorized)?;
    if user.is_bot() {
        return Err(OAuthError::Unauthorized);
    }
    Ok(())
}

/// セッションを確立する利用者を取る。
pub async fn load_login_user<C: DbConn>(db: &C, user_id: Uuid) -> Result<users::Model, OAuthError> {
    let db = db.conn();
    users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(OAuthError::Unauthorized)
}

/// 再認証の照合。結んである連携が本人の物と照合できたら、交換したトークンをその行へ保存する。
/// 照合が違えば行に触らず [`OAuthError::ReauthMismatch`] を返す。
pub async fn reauth_with_connection(
    db: &impl DbConn<Conn = DatabaseConnection>,
    settings: &OAuthSettings,
    user_id: Uuid,
    db_provider: &str,
    instance_url: Option<&str>,
    provider_info: &ProviderUserInfo,
    token: &TokenResponse,
) -> Result<(), OAuthError> {
    let db = db.conn();
    let normalized_instance = match instance_url {
        Some(url) => Some(normalize_instance_url(url).map_err(OAuthError::Internal)?),
        None => None,
    };
    let connection = find_connection(
        db,
        db_provider,
        &provider_info.provider_user_id,
        normalized_instance.as_deref(),
    )
    .await?;
    let Some(connection) = connection.filter(|c| c.user_id == user_id) else {
        return Err(OAuthError::ReauthMismatch);
    };
    let user = users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(OAuthError::Unauthorized)?;
    if !user.can_log_in() {
        return Err(OAuthError::AccountSuspended);
    }
    update_connection_tokens(db, settings, connection, provider_info, token).await
}

/// 利用者の連携の一覧。ログイン名の控えが無い行は、プロバイダーに問い合わせて補完する。
pub async fn list_connections(
    db: &impl DbConn<Conn = DatabaseConnection>,
    settings: &OAuthSettings,
    http: &reqwest::Client,
    user_id: Uuid,
) -> Result<Vec<oauth_connections::Model>, OAuthError> {
    let db = db.conn();
    let rows = oauth_connections::Entity::find()
        .filter(oauth_connections::Column::UserId.eq(user_id))
        .all(db)
        .await?;
    // 接続ごとの問い合わせは並べる（1 件が遅くても他を待たせない）
    futures::future::try_join_all(
        rows.into_iter()
            .map(|row| backfill_provider_login(db, settings, http, row)),
    )
    .await
}

/// 連携を解除する。最後のログイン手段になる連携は解除させない。
pub async fn disconnect_connection(
    db: &impl DbConn<Conn = DatabaseConnection>,
    settings: &OAuthSettings,
    user_id: Uuid,
    provider: &str,
    instance_url: Option<&str>,
) -> Result<(), OAuthError> {
    let db = db.conn();
    let db_provider = resolve_disconnect_provider(settings, provider)?;

    if OAuthSettings::is_self_hosted_provider(&db_provider) && instance_url.is_none() {
        return Err(OAuthError::BadRequest);
    }

    let mut filter = oauth_connections::Entity::find()
        .filter(oauth_connections::Column::UserId.eq(user_id))
        .filter(oauth_connections::Column::Provider.eq(&db_provider));

    if let Some(instance_url) = instance_url {
        let normalized = normalize_instance_url(instance_url).map_err(OAuthError::Internal)?;
        filter = filter.filter(oauth_connections::Column::InstanceUrl.eq(normalized));
    }

    with_transaction::<(), OAuthError, _>(db, |txn| {
        Box::pin(async move {
            let user = users::Entity::find_by_id(user_id)
                .lock_exclusive()
                .one(txn)
                .await?
                .ok_or(OAuthError::Unauthorized)?;

            let connection = filter
                .one(txn)
                .await?
                .ok_or(OAuthError::ConnectionNotFound)?;

            // 連携専用のプロバイダーはログイン手段に数えない（それだけ残るとログインできない）。
            // 解除してもログイン手段は減らないので、最後の手段の検査はログイン用の連携だけにかける
            if OAuthSettings::is_sign_in_provider(&connection.provider) {
                let connection_count = oauth_connections::Entity::find()
                    .filter(oauth_connections::Column::UserId.eq(user_id))
                    .filter(oauth_connections::Column::Provider.is_not_in(LINK_ONLY_PROVIDERS))
                    .count(txn)
                    .await?;

                let passkey_count = count_user_passkeys(txn, user_id)
                    .await
                    .map_err(|e| OAuthError::Internal(e.into()))?;
                if connection_count <= 1 && user.password_hash.is_none() && passkey_count == 0 {
                    return Err(OAuthError::LastAuthMethod);
                }
            }

            oauth_connections::Entity::delete_by_id(connection.id)
                .exec(txn)
                .await?;

            Ok(())
        })
    })
    .await
}

/// パスワードを持たない利用者に、初回のパスワードを付ける。
pub async fn set_initial_password(
    db: &impl DbConn<Conn = DatabaseConnection>,
    user_id: Uuid,
    password: String,
) -> Result<(), OAuthError> {
    let db = db.conn();
    let user = users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(OAuthError::Unauthorized)?;

    if user.password_hash.is_some() {
        return Err(OAuthError::PasswordAlreadySet);
    }

    let password_hash = create_password_hash_async(password)
        .await
        .map_err(OAuthError::from)?;

    // ハッシュの計算の間に停止・強制削除されたか、別の要求が付けていれば書かない
    let txn = db.begin().await?;
    let user = lock_user(&txn, user_id)
        .await?
        .ok_or(OAuthError::Unauthorized)?;
    if user.is_suspended {
        return Err(OAuthError::AccountSuspended);
    }
    if user.password_hash.is_some() {
        return Err(OAuthError::PasswordAlreadySet);
    }
    let mut active: users::ActiveModel = user.into();
    active.password_hash = Set(Some(password_hash));
    active.update(&txn).await?;
    txn.commit().await?;

    Ok(())
}

/// コールバックで得た外部アカウントから利用者を決める。既存の連携ならトークンを更新し、
/// `link_user_id` があれば連携を足し、どちらでもなければ利用者を作る。
#[allow(clippy::too_many_arguments)]
pub async fn resolve_user_and_connection(
    db: &impl DbConn<Conn = DatabaseConnection>,
    settings: &OAuthSettings,
    provider_slug: &str,
    db_provider: &str,
    instance_url: Option<&str>,
    provider_info: &ProviderUserInfo,
    token: &TokenResponse,
    link_user_id: Option<Uuid>,
) -> Result<ResolvedOAuthUser, OAuthError> {
    let db = db.conn();
    let normalized_instance = match instance_url {
        Some(url) => Some(normalize_instance_url(url).map_err(OAuthError::Internal)?),
        None => None,
    };

    let existing = find_connection(
        db,
        db_provider,
        &provider_info.provider_user_id,
        normalized_instance.as_deref(),
    )
    .await?;

    if let Some(conn) = existing {
        if let Some(expected_user_id) = link_user_id
            && conn.user_id != expected_user_id
        {
            return Err(OAuthError::ConnectionExists);
        }
        let user_id = conn.user_id;
        let user = users::Entity::find_by_id(user_id)
            .one(db)
            .await?
            .ok_or(OAuthError::Unauthorized)?;
        if user.is_bot() {
            return Err(OAuthError::Unauthorized);
        }
        update_connection_tokens(db, settings, conn, provider_info, token).await?;
        return Ok(ResolvedOAuthUser {
            user_id,
            verify_email_to: None,
        });
    }

    if let Some(link_user_id) = link_user_id {
        // 別々のアカウントを同時に結んでも 1 件になるよう、利用者の行で直列にする
        let txn = db.begin().await?;
        let user = users::Entity::find_by_id(link_user_id)
            .lock_exclusive()
            .one(&txn)
            .await?
            .ok_or(OAuthError::Unauthorized)?;
        // 認証の後に停止・強制削除された利用者に、認証情報を足さない
        if user.is_suspended {
            return Err(OAuthError::AccountSuspended);
        }
        ensure_no_provider_conflict(
            &txn,
            link_user_id,
            db_provider,
            normalized_instance.as_deref(),
        )
        .await?;
        insert_connection_txn(
            settings,
            &txn,
            link_user_id,
            db_provider,
            normalized_instance.as_deref(),
            provider_info,
            token,
        )
        .await?;
        txn.commit().await?;
        return Ok(ResolvedOAuthUser {
            user_id: link_user_id,
            verify_email_to: None,
        });
    }

    // 新しい利用者を作るのは、登録が開いておる時だけ（既存の利用者のログインと連携は上で済んでおる）
    if !user_registration_enabled(db).await? {
        return Err(OAuthError::RegistrationDisabled);
    }

    if let Some(email) = provider_info.email.as_deref() {
        let normalized = normalize_email(email);
        if users::Entity::find()
            .filter(users::Column::Email.eq(normalized))
            .one(db)
            .await?
            .is_some()
        {
            return Err(OAuthError::EmailConflict);
        }
    }

    create_oauth_user_and_connection(
        db,
        settings,
        provider_slug,
        db_provider,
        normalized_instance.as_deref(),
        provider_info,
        token,
    )
    .await
}

/// 管理画面の「新規登録を受け付ける」（`system_settings.user_registration_enabled`）。
async fn user_registration_enabled(db: &sea_orm::DatabaseConnection) -> Result<bool, OAuthError> {
    common::system_settings::ensure_system_settings_row(db).await?;
    let settings = system_settings::Entity::find()
        .filter(system_settings::Column::Singleton.eq(true))
        .one(db)
        .await?
        .ok_or_else(|| {
            OAuthError::Internal(anyhow::anyhow!(
                "system_settings singleton row missing after ensure"
            ))
        })?;
    Ok(settings.user_registration_enabled)
}

/// provider が知らせる email の確認済みの印を、そのまま採ってよいか。
///
/// `gitlab_selfhosted` と `forgejo` の instance は運用者の外に在りうるゆえ、その印は採らず、通常の確認
/// mail で確かめる。他の provider は、その provider 自身（または運用者が設定した OIDC の
/// issuer）が確かめた印を採る。
fn provider_email_verified(provider_slug: &str, provider_info: &ProviderUserInfo) -> bool {
    match provider_slug {
        "gitlab_selfhosted" | FORGEJO_PROVIDER => false,
        _ => provider_info.email_verified.unwrap_or(false),
    }
}

/// provider へ送る HTTP クライアント。self-hosted の GitLab と Forgejo はリダイレクトを追わない（許可の一覧の instance が
/// 一覧の外や内部のアドレスへ転送しても、そこへ client secret やトークンを送らない）。
pub fn provider_http<'a>(default: &'a reqwest::Client, provider_slug: &str) -> &'a reqwest::Client {
    match provider_slug {
        "gitlab_selfhosted" => crate::gitlab::client::http(),
        FORGEJO_PROVIDER => crate::forgejo::client::http(),
        _ => default,
    }
}

async fn find_connection(
    db: &sea_orm::DatabaseConnection,
    provider: &str,
    provider_user_id: &str,
    instance_url: Option<&str>,
) -> Result<Option<oauth_connections::Model>, OAuthError> {
    let mut query = oauth_connections::Entity::find()
        .filter(oauth_connections::Column::Provider.eq(provider))
        .filter(oauth_connections::Column::ProviderUserId.eq(provider_user_id));

    query = match instance_url {
        Some(url) => query.filter(oauth_connections::Column::InstanceUrl.eq(url)),
        None => query.filter(oauth_connections::Column::InstanceUrl.is_null()),
    };

    query.one(db).await.map_err(OAuthError::from)
}

async fn ensure_no_provider_conflict(
    db: &impl sea_orm::ConnectionTrait,
    user_id: Uuid,
    provider: &str,
    instance_url: Option<&str>,
) -> Result<(), OAuthError> {
    let mut query = oauth_connections::Entity::find()
        .filter(oauth_connections::Column::UserId.eq(user_id))
        .filter(oauth_connections::Column::Provider.eq(provider));

    query = match instance_url {
        Some(url) => query.filter(oauth_connections::Column::InstanceUrl.eq(url)),
        None => query.filter(oauth_connections::Column::InstanceUrl.is_null()),
    };

    if query.one(db).await?.is_some() {
        return Err(OAuthError::ConnectionExists);
    }

    Ok(())
}

async fn insert_connection_txn(
    settings: &OAuthSettings,
    db: &impl sea_orm::ConnectionTrait,
    user_id: Uuid,
    provider: &str,
    instance_url: Option<&str>,
    provider_info: &ProviderUserInfo,
    token: &TokenResponse,
) -> Result<(), OAuthError> {
    let user = users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(OAuthError::Unauthorized)?;
    if user.is_bot() {
        return Err(OAuthError::Unauthorized);
    }
    let access_token_enc = encrypt_token(&settings.encryption_key, &token.access_token)
        .map_err(OAuthError::Internal)?;
    let refresh_token_enc = match &token.refresh_token {
        Some(rt) => {
            Some(encrypt_token(&settings.encryption_key, rt).map_err(OAuthError::Internal)?)
        }
        None => None,
    };

    let now = Utc::now();
    let login = provider_login(provider_info);
    let connection = oauth_connections::ActiveModel {
        id: Set(Uuid::new_v4()),
        user_id: Set(user_id),
        provider: Set(provider.to_string()),
        provider_user_id: Set(provider_info.provider_user_id.clone()),
        provider_email: Set(provider_info.email.clone()),
        instance_url: Set(instance_url.map(str::to_string)),
        access_token_enc: Set(Some(access_token_enc)),
        refresh_token_enc: Set(refresh_token_enc),
        token_expires_at: Set(token.expires_at.map(Into::into)),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        provider_login: Set(login.clone()),
    };

    if let Some(login) = &login {
        release_provider_login(db, provider, instance_url, login, None).await?;
    }
    oauth_connections::Entity::insert(connection)
        .exec(db)
        .await
        .map_err(|e| {
            if is_postgres_unique_violation(&e) {
                OAuthError::ConnectionExists
            } else {
                OAuthError::Internal(e.into())
            }
        })?;

    Ok(())
}

/// 接続に控えるログイン名。GitHub のログイン名は大文字小文字を区別しないので小文字に揃える。
fn provider_login(provider_info: &ProviderUserInfo) -> Option<String> {
    let login = provider_info.username.trim().to_lowercase();
    (!login.is_empty()).then_some(login)
}

/// 同じプロバイダー・インスタンスで `login` を控えている別の接続から、その控えを外す。
///
/// ログイン名は改名で別の人に移るので、新しく控える前に前の持ち主から外す。トランザクションの中で呼ぶ。
/// 一意は `idx_oauth_connections_provider_login` が守る。`(provider, instance_url)` ごとの lock は、
/// 同時の保存を一意制約違反にせず順に並べるためのもの（外す → 自分の行へ書くまでを 1 本ずつにする）。
async fn release_provider_login(
    db: &impl sea_orm::ConnectionTrait,
    provider: &str,
    instance_url: Option<&str>,
    login: &str,
    keep: Option<Uuid>,
) -> Result<(), sea_orm::DbErr> {
    common::db::execute_bound(
        db,
        "SELECT pg_advisory_xact_lock(hashtext(?))",
        vec![
            format!(
                "oauth_login:{provider}:{}",
                instance_url.unwrap_or_default()
            )
            .into(),
        ],
    )
    .await?;
    let mut update = oauth_connections::Entity::update_many()
        .col_expr(
            oauth_connections::Column::ProviderLogin,
            sea_orm::sea_query::Expr::value(Option::<String>::None),
        )
        .filter(oauth_connections::Column::Provider.eq(provider))
        .filter(oauth_connections::Column::ProviderLogin.eq(login));
    update = match instance_url {
        Some(url) => update.filter(oauth_connections::Column::InstanceUrl.eq(url)),
        None => update.filter(oauth_connections::Column::InstanceUrl.is_null()),
    };
    if let Some(keep) = keep {
        update = update.filter(oauth_connections::Column::Id.ne(keep));
    }
    update.exec(db).await?;
    Ok(())
}

/// ログイン名を控える前（`m20260911010000_oauth_provider_login`）からある接続は
/// `provider_login` が空のまま残る。保存済みのアクセストークンでプロバイダーに問い合わせて補完する。
///
/// トークンの期限切れ・失効・通信の失敗では補完できないので、空のまま返して一覧は止めない
/// （画面は再連携を案内する）。届かないホストで一覧が待たされないよう、問い合わせは
/// [`BACKFILL_TIMEOUT`] で打ち切る。DB の失敗は伝播する。
/// ponytail: 補完できない接続は一覧を開くたびに問い合わせ直す。件数が問題になったら試した時刻を控える
async fn backfill_provider_login(
    db: &DatabaseConnection,
    settings: &OAuthSettings,
    http: &reqwest::Client,
    mut row: oauth_connections::Model,
) -> Result<oauth_connections::Model, OAuthError> {
    if row.provider_login.is_some() || row.token_expires_at.is_some_and(|at| at <= Utc::now()) {
        return Ok(row);
    }
    let Some(access_token_enc) = row.access_token_enc.clone() else {
        return Ok(row);
    };
    // 汎用 OIDC の接続（`oidc:{issuer}`）など、slug から引けないものは対象外
    let Ok(provider) = resolve_provider(&row.provider, settings, row.instance_url.as_deref())
    else {
        return Ok(row);
    };
    let info = tokio::time::timeout(BACKFILL_TIMEOUT, async {
        let access_token = decrypt_token(&settings.encryption_key, &access_token_enc)?;
        let http = provider_http(http, &row.provider);
        let endpoints = provider.endpoints(http).await?;
        provider
            .fetch_user_info(http, &endpoints, &access_token)
            .await
    })
    .await;
    let login = match info {
        Ok(Ok(info)) => provider_login(&info),
        Ok(Err(error)) => {
            warn!(connection_id = %row.id, provider = %row.provider, error = %error, "could not backfill provider login");
            None
        }
        Err(_) => {
            warn!(connection_id = %row.id, provider = %row.provider, "provider login backfill timed out");
            None
        }
    };
    let Some(login) = login else {
        return Ok(row);
    };
    // 外部への問い合わせは済んでいる。lock を持つのはこの付け替えの間だけ
    let txn = db.begin().await?;
    release_provider_login(
        &txn,
        &row.provider,
        row.instance_url.as_deref(),
        &login,
        Some(row.id),
    )
    .await?;
    oauth_connections::Entity::update_many()
        .col_expr(
            oauth_connections::Column::ProviderLogin,
            sea_orm::sea_query::Expr::value(Some(login.clone())),
        )
        .filter(oauth_connections::Column::Id.eq(row.id))
        .exec(&txn)
        .await?;
    txn.commit().await?;
    row.provider_login = Some(login);
    Ok(row)
}

/// 補完の問い合わせ 1 件にかける上限。
const BACKFILL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

async fn update_connection_tokens(
    db: &DatabaseConnection,
    settings: &OAuthSettings,
    conn: oauth_connections::Model,
    provider_info: &ProviderUserInfo,
    token: &TokenResponse,
) -> Result<(), OAuthError> {
    let access_token_enc = encrypt_token(&settings.encryption_key, &token.access_token)
        .map_err(OAuthError::Internal)?;
    let refresh_token_enc = match &token.refresh_token {
        Some(rt) => {
            Some(encrypt_token(&settings.encryption_key, rt).map_err(OAuthError::Internal)?)
        }
        None => conn.refresh_token_enc.clone(),
    };

    // 改名していれば新しい名前に付け替える（ログインのたびに控え直す）
    let login = provider_login(provider_info);
    let txn = db.begin().await?;
    if let Some(login) = &login {
        release_provider_login(
            &txn,
            &conn.provider,
            conn.instance_url.as_deref(),
            login,
            Some(conn.id),
        )
        .await?;
    }

    let mut active: oauth_connections::ActiveModel = conn.into();
    active.provider_login = Set(login);
    active.access_token_enc = Set(Some(access_token_enc));
    active.refresh_token_enc = Set(refresh_token_enc);
    active.token_expires_at = Set(token.expires_at.map(Into::into));
    active.updated_at = Set(Utc::now().into());
    active.update(&txn).await?;
    txn.commit().await?;

    Ok(())
}

async fn create_oauth_user_and_connection(
    db: &DatabaseConnection,
    settings: &OAuthSettings,
    provider_slug: &str,
    db_provider: &str,
    instance_url: Option<&str>,
    provider_info: &ProviderUserInfo,
    token: &TokenResponse,
) -> Result<ResolvedOAuthUser, OAuthError> {
    let user_id = Uuid::new_v4();
    let username = derive_unique_username(db, &provider_info.username).await?;
    let email = provider_info
        .email
        .as_ref()
        .map(|e| normalize_email(e))
        .unwrap_or_else(|| format!("{user_id}@oauth.local"));

    if users::is_bot_email(&email) {
        return Err(OAuthError::Unauthorized);
    }
    let access_token_enc = encrypt_token(&settings.encryption_key, &token.access_token)
        .map_err(OAuthError::Internal)?;
    let refresh_token_enc = match &token.refresh_token {
        Some(rt) => {
            Some(encrypt_token(&settings.encryption_key, rt).map_err(OAuthError::Internal)?)
        }
        None => None,
    };
    let now = Utc::now();
    let login = provider_login(provider_info);
    let email_verified = provider_email_verified(provider_slug, provider_info);
    // 確認 mail を送る先。provider が email を知らせぬ時の仮の宛先には送らない
    let verify_email_to = (!email_verified && provider_info.email.is_some()).then(|| email.clone());

    let user = users::ActiveModel {
        id: Set(user_id),
        username: Set(username.clone()),
        bio: Set(Some(String::new())),
        avatar_url: Set(provider_info.avatar_url.clone()),
        email: Set(email.clone()),
        email_verified: Set(email_verified),
        password_hash: Set(None),
        is_admin: Set(false),
        is_suspended: Set(false),
        ..Default::default()
    };

    let connection = oauth_connections::ActiveModel {
        id: Set(Uuid::new_v4()),
        user_id: Set(user_id),
        provider: Set(db_provider.to_string()),
        provider_user_id: Set(provider_info.provider_user_id.clone()),
        provider_email: Set(provider_info.email.clone()),
        instance_url: Set(instance_url.map(str::to_string)),
        access_token_enc: Set(Some(access_token_enc)),
        refresh_token_enc: Set(refresh_token_enc),
        token_expires_at: Set(token.expires_at.map(Into::into)),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        provider_login: Set(login.clone()),
    };
    let provider = db_provider.to_string();
    let instance_url = instance_url.map(str::to_string);

    let user_id = with_transaction::<Uuid, OAuthError, _>(db, |txn| {
        Box::pin(async move {
            if let Err(e) = users::Entity::insert(user).exec(txn).await {
                if is_postgres_unique_violation(&e) {
                    return Err(classify_user_unique_violation(txn, &email, &username).await?);
                }
                return Err(OAuthError::Internal(e.into()));
            }

            if let Some(login) = &login {
                release_provider_login(txn, &provider, instance_url.as_deref(), login, None)
                    .await?;
            }
            oauth_connections::Entity::insert(connection)
                .exec(txn)
                .await
                .map_err(|e| {
                    if is_postgres_unique_violation(&e) {
                        OAuthError::ConnectionExists
                    } else {
                        OAuthError::Internal(e.into())
                    }
                })?;

            Ok(user_id)
        })
    })
    .await?;

    Ok(ResolvedOAuthUser {
        user_id,
        verify_email_to,
    })
}

async fn derive_unique_username(
    db: &sea_orm::DatabaseConnection,
    base: &str,
) -> Result<String, OAuthError> {
    let sanitized: String = base
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(50)
        .collect();

    let base = if sanitized.is_empty() {
        "oauth_user".to_string()
    } else {
        sanitized
    };

    for i in 0..100 {
        let candidate = if i == 0 {
            base.clone()
        } else {
            format!("{base}_{}", i + 1)
        };

        let exists = users::Entity::find()
            .filter(users::Column::Username.eq(&candidate))
            .one(db)
            .await?
            .is_some();

        if !exists {
            return Ok(candidate);
        }
    }

    Err(OAuthError::Internal(anyhow::anyhow!(
        "failed to derive unique username"
    )))
}

async fn classify_user_unique_violation(
    db: &impl sea_orm::ConnectionTrait,
    email: &str,
    username: &str,
) -> Result<OAuthError, OAuthError> {
    if users::Entity::find()
        .filter(users::Column::Email.eq(email))
        .one(db)
        .await?
        .is_some()
    {
        return Ok(OAuthError::EmailConflict);
    }

    if users::Entity::find()
        .filter(users::Column::Username.eq(username))
        .one(db)
        .await?
        .is_some()
    {
        return Ok(OAuthError::UsernameConflict);
    }

    Ok(OAuthError::Internal(anyhow::anyhow!(
        "unexpected unique constraint on user insert"
    )))
}

fn resolve_disconnect_provider(
    settings: &OAuthSettings,
    provider: &str,
) -> Result<String, OAuthError> {
    if provider == "oidc" {
        return settings
            .db_provider_key("oidc")
            .ok_or(OAuthError::ProviderNotConfigured);
    }

    if settings.is_provider_configured(provider) {
        return settings
            .db_provider_key(provider)
            .ok_or(OAuthError::ProviderNotConfigured);
    }

    Ok(provider.to_string())
}
