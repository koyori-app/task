use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
};
use axum_session::Session;
use axum_session_redispool::SessionRedisPool;
use axum_valid::Valid;
use chrono::Utc;
use sea_orm::prelude::Uuid;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter,
    QuerySelect, TransactionTrait,
};
use thiserror::Error;
use tracing::{debug, warn};

use crate::error::{ServerError, internal_server_error};
use crate::extractors::{AuthUser, CurrentUser, OptionalAuthUser, user_from_session};
use crate::openapi::OAuthErrors;
use auth_core::client::{TokenResponse, exchange_code};
use auth_core::crypto::{decrypt_token, encrypt_token};
use auth_core::pkce::{generate_pkce_pair, generate_state};
use auth_core::provider::{ProviderUserInfo, build_authorize_url};
use auth_core::state::{
    build_frontend_oauth_error_redirect, build_frontend_redirect, sanitize_redirect_path,
};
use auth_core::url_guard::normalize_instance_url;
use entity::{oauth_connections, system_settings, users};
use job::{VerificationEmailJob, verification_email};
use service::auth::{AuthError, create_password_hash_async};
use service::db::{is_postgres_unique_violation, with_transaction};
use service::email::normalize_email;
use service::login_session::establish_login_session;
use service::oauth::{
    DISCORD_PROVIDER, FORGEJO_PROVIDER, GITHUB_APP_PROVIDER, LINK_ONLY_PROVIDERS, OAuthSettings,
    OAuthStatePayload, consume_state, get_credentials, resolve_provider, store_state,
};
use service::passkeys::count_user_passkeys;
use service::reauth::{mark_reauthed, require_recent_auth};

use payload::oauth::*;

use crate::AppState;

const OAUTH_PENDING_STATE_KEY: &str = "oauth_pending_state";
const OAUTH_PENDING_PROVIDER_KEY: &str = "oauth_pending_provider";

#[derive(Error, Debug)]
pub enum OAuthError {
    #[error("internal error")]
    Internal(#[from] anyhow::Error),
    #[error("provider not configured")]
    ProviderNotConfigured,
    #[error("invalid oauth state")]
    InvalidState,
    #[error("email conflict")]
    EmailConflict,
    #[error("username conflict")]
    UsernameConflict,
    #[error("connection already exists")]
    ConnectionExists,
    #[error("connection not found")]
    ConnectionNotFound,
    #[error("password already set")]
    PasswordAlreadySet,
    #[error("cannot remove last auth method")]
    LastAuthMethod,
    #[error("bad request")]
    BadRequest,
    #[error("unauthorized")]
    Unauthorized,
    #[error("account suspended")]
    AccountSuspended,
    #[error("security violation")]
    SecurityViolation,
    #[error("instance not allowed")]
    InstanceNotAllowed,
    #[error("registration disabled")]
    RegistrationDisabled,
    #[error("reauth identity mismatch")]
    ReauthMismatch,
    #[error("recent authentication required")]
    ReauthRequired,
}

impl From<sea_orm::DbErr> for OAuthError {
    fn from(err: sea_orm::DbErr) -> Self {
        OAuthError::Internal(err.into())
    }
}

impl From<AuthError> for OAuthError {
    fn from(err: AuthError) -> Self {
        match err {
            AuthError::Unauthorized => OAuthError::Unauthorized,
            AuthError::ReauthRequired => OAuthError::ReauthRequired,
            other => OAuthError::Internal(anyhow::anyhow!("{other}")),
        }
    }
}

impl IntoResponse for OAuthError {
    fn into_response(self) -> Response {
        match self {
            OAuthError::Internal(e) => {
                debug!("oauth error: {:#?}", e);
                internal_server_error().into_response()
            }
            OAuthError::ProviderNotConfigured => (
                StatusCode::NOT_FOUND,
                Json(ServerError {
                    message: "oauth-provider-not-configured".into(),
                }),
            )
                .into_response(),
            OAuthError::InvalidState => (
                StatusCode::BAD_REQUEST,
                Json(ServerError {
                    message: "invalid-oauth-state".into(),
                }),
            )
                .into_response(),
            OAuthError::EmailConflict => (
                StatusCode::CONFLICT,
                Json(ServerError {
                    message: "oauth-email-conflict".into(),
                }),
            )
                .into_response(),
            OAuthError::UsernameConflict => (
                StatusCode::CONFLICT,
                Json(ServerError {
                    message: "oauth-username-conflict".into(),
                }),
            )
                .into_response(),
            OAuthError::ConnectionExists => (
                StatusCode::CONFLICT,
                Json(ServerError {
                    message: "oauth-connection-exists".into(),
                }),
            )
                .into_response(),
            OAuthError::ConnectionNotFound => (
                StatusCode::NOT_FOUND,
                Json(ServerError {
                    message: "oauth-connection-not-found".into(),
                }),
            )
                .into_response(),
            OAuthError::PasswordAlreadySet => (
                StatusCode::CONFLICT,
                Json(ServerError {
                    message: "password-already-set".into(),
                }),
            )
                .into_response(),
            OAuthError::LastAuthMethod => (
                StatusCode::FORBIDDEN,
                Json(ServerError {
                    message: "oauth-last-auth-method".into(),
                }),
            )
                .into_response(),
            OAuthError::BadRequest => (
                StatusCode::BAD_REQUEST,
                Json(ServerError {
                    message: "bad-request".into(),
                }),
            )
                .into_response(),
            OAuthError::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                Json(ServerError {
                    message: "unauthorized".into(),
                }),
            )
                .into_response(),
            OAuthError::AccountSuspended => (
                StatusCode::FORBIDDEN,
                Json(ServerError {
                    message: "account-suspended".into(),
                }),
            )
                .into_response(),
            OAuthError::InstanceNotAllowed => (
                StatusCode::BAD_REQUEST,
                Json(ServerError {
                    message: "oauth-instance-not-allowed".into(),
                }),
            )
                .into_response(),
            OAuthError::RegistrationDisabled => (
                StatusCode::FORBIDDEN,
                Json(ServerError {
                    message: "registration-disabled".into(),
                }),
            )
                .into_response(),
            OAuthError::ReauthMismatch => (
                StatusCode::FORBIDDEN,
                Json(ServerError {
                    message: "oauth-reauth-mismatch".into(),
                }),
            )
                .into_response(),
            OAuthError::ReauthRequired => (
                StatusCode::FORBIDDEN,
                Json(ServerError {
                    message: "reauth-required".into(),
                }),
            )
                .into_response(),
            OAuthError::SecurityViolation => {
                warn!("oauth security validation failed");
                (
                    StatusCode::BAD_REQUEST,
                    Json(ServerError {
                        message: "bad-request".into(),
                    }),
                )
                    .into_response()
            }
        }
    }
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/oauth/{provider}",
    tag = "Auth",
    summary = "OAuth 認可 URL へリダイレクト",
    params(
        ("provider" = String, Path, description = "github | gitlab | gitlab_selfhosted | forgejo | google | oidc"),
        ("redirect_after" = Option<String>, Query, description = "ログイン後のフロント相対パス"),
        ("error_redirect_after" = Option<String>, Query, description = "プロバイダーエラー時の戻り先（OAuth ボタンのあるページ）"),
        ("instance_url" = Option<String>, Query, description = "GitLab self-hosted インスタンス URL"),
        ("reauth" = Option<bool>, Query, description = "true なら、ログイン済みの利用者が既に結んだ連携で本人確認する（パスキーの追加と削除の再認証）。連携は足さない。ログインできるプロバイダーに限る")
    ),
    responses(
        (status = 307, description = "プロバイダー認可 URL へリダイレクト"),
        OAuthErrors,
    )
)]
pub async fn oauth_start(
    Path(provider): Path<String>,
    Query(query): Query<OAuthStartQuery>,
    optional_auth: OptionalAuthUser,
    session: Session<SessionRedisPool>,
    State(state): State<AppState>,
) -> Result<Redirect, OAuthError> {
    if let Some(auth) = optional_auth.0.as_ref() {
        let user = users::Entity::find_by_id(auth.user_id)
            .one(&state.db)
            .await?
            .ok_or(OAuthError::Unauthorized)?;
        if user.is_bot() {
            return Err(OAuthError::Unauthorized);
        }
    }
    let settings = &state.oauth_settings;

    if !settings.is_provider_configured(&provider) {
        return Err(OAuthError::ProviderNotConfigured);
    }
    // 連携専用のプロバイダーは、ログイン中の利用者にしか結べない（ここで利用者を作らない）
    if !OAuthSettings::is_sign_in_provider(&provider) && optional_auth.0.is_none() {
        return Err(OAuthError::Unauthorized);
    }
    // 再認証は、ログイン済み（半認証でない）の利用者が、ログインに使える連携で行う
    let reauth = query.reauth.unwrap_or(false);
    if reauth
        && (optional_auth.0.is_none()
            || !OAuthSettings::is_sign_in_provider(&provider)
            || session.get::<bool>("half_authed").unwrap_or(false))
    {
        return Err(OAuthError::Unauthorized);
    }
    // ログイン中の開始は、連携を足す操作になる。cookie だけで通すと、盗んだ者が自分の外部アカウントを
    // 結び、その連携で再認証を満たせてしまう（再認証の手段を足す操作なので、再認証を要する）。
    // 連携専用のプロバイダーは、ログインにも再認証にも使えず、足しても手段は増えないので求めない
    if !reauth && optional_auth.0.is_some() && OAuthSettings::is_sign_in_provider(&provider) {
        require_recent_auth(&session, state.settings.reauth_window_secs)?;
    }

    let instance_url = if OAuthSettings::is_self_hosted_provider(&provider) {
        let raw = query
            .instance_url
            .as_deref()
            .ok_or(OAuthError::BadRequest)?;
        // 運用者の許可の一覧に在る instance だけを受ける。一覧の形（正規化した URL）で控える
        let instance = settings
            .allowed_instance_url(&provider, raw)
            .ok_or(OAuthError::InstanceNotAllowed)?;
        Some(normalize_instance_url(instance).map_err(OAuthError::Internal)?)
    } else {
        None
    };

    let provider_impl = resolve_provider(&provider, settings, instance_url.as_deref())
        .map_err(OAuthError::Internal)?;
    let endpoints = provider_impl
        .endpoints(provider_http(&state, &provider))
        .await
        .map_err(OAuthError::Internal)?;
    let credentials = get_credentials(&provider, settings, instance_url.as_deref())
        .map_err(OAuthError::Internal)?;

    let pkce = generate_pkce_pair();
    let oauth_state = generate_state();
    let raw_redirect = query
        .redirect_after
        .as_deref()
        .unwrap_or(settings.default_redirect_path.as_str());
    let redirect_after = sanitize_redirect_path(raw_redirect).map_err(|e| {
        warn!("oauth redirect_after rejected: {e}");
        OAuthError::SecurityViolation
    })?;

    // プロバイダーがエラーを返したときの戻り先。未指定なら成功用にフォールバックする。
    let raw_error_redirect = query
        .error_redirect_after
        .as_deref()
        .unwrap_or(raw_redirect);
    let error_redirect_after = sanitize_redirect_path(raw_error_redirect).map_err(|e| {
        warn!("oauth error_redirect_after rejected: {e}");
        OAuthError::SecurityViolation
    })?;

    let link_user_id = optional_auth.0.map(|auth| auth.user_id);

    store_state(
        &state.redis_client,
        &oauth_state,
        &OAuthStatePayload {
            provider: provider.clone(),
            code_verifier: pkce.code_verifier,
            redirect_after,
            error_redirect_after,
            link_user_id,
            instance_url: instance_url.clone(),
            reauth,
        },
    )
    .await
    .map_err(OAuthError::Internal)?;

    session.set(OAUTH_PENDING_STATE_KEY, oauth_state.clone());
    session.set(OAUTH_PENDING_PROVIDER_KEY, provider.clone());

    let redirect_uri = settings.callback_url(&provider);
    let mut authorize_url = build_authorize_url(
        &endpoints,
        &credentials.client_id,
        &redirect_uri,
        &oauth_state,
        &pkce.code_challenge,
    );
    // 再認証では、プロバイダー側にも認証を促す。OIDC 標準の `prompt=login` を解する物に限る
    // （GitHub と Google には、再認証を強いる手段が無い。連携先の本人でなければ、下の照合で断る）
    if reauth
        && matches!(
            provider.as_str(),
            "gitlab" | "gitlab_selfhosted" | FORGEJO_PROVIDER | "oidc"
        )
    {
        authorize_url.push_str("&prompt=login");
    }

    Ok(Redirect::temporary(&authorize_url))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/oauth/{provider}/callback",
    tag = "Auth",
    summary = "OAuth コールバック",
    params(
        ("provider" = String, Path, description = "github | gitlab | gitlab_selfhosted | forgejo | google | oidc"),
        ("code" = String, Query, description = "認可コード"),
        ("state" = String, Query, description = "CSRF state")
    ),
    responses(
        (status = 307, description = "フロントエンドへリダイレクト"),
        OAuthErrors,
    )
)]
pub async fn oauth_callback(
    Path(provider): Path<String>,
    Query(query): Query<OAuthCallbackQuery>,
    session: Session<SessionRedisPool>,
    State(state): State<AppState>,
) -> Result<Redirect, OAuthError> {
    let settings = &state.oauth_settings;

    if !settings.is_provider_configured(&provider) {
        return Err(OAuthError::ProviderNotConfigured);
    }

    if let Some(error) = &query.error {
        warn!(
            oauth_error = %error,
            error_description = query.error_description.as_deref().unwrap_or(""),
            provider = %provider,
            "oauth provider returned authorization error"
        );
        session.remove(OAUTH_PENDING_STATE_KEY);
        session.remove(OAUTH_PENDING_PROVIDER_KEY);

        let error_redirect_after = if let Some(state_param) = &query.state {
            consume_state(&state.redis_client, state_param)
                .await
                .ok()
                .flatten()
                .map(|p| p.error_redirect_after)
                .unwrap_or_else(|| settings.default_redirect_path.clone())
        } else {
            settings.default_redirect_path.clone()
        };

        let frontend_redirect = build_frontend_oauth_error_redirect(
            &state.settings.email_verification_app_url,
            &error_redirect_after,
        )
        .map_err(|e| {
            warn!("oauth error redirect build failed: {e}");
            OAuthError::SecurityViolation
        })?;
        return Ok(Redirect::temporary(&frontend_redirect));
    }

    let code = query.code.ok_or(OAuthError::BadRequest)?;
    let oauth_state_param = query.state.ok_or(OAuthError::BadRequest)?;

    let pending_state: Option<String> = session.get(OAUTH_PENDING_STATE_KEY);
    let pending_provider: Option<String> = session.get(OAUTH_PENDING_PROVIDER_KEY);
    if pending_state.as_deref() != Some(oauth_state_param.as_str())
        || pending_provider.as_deref() != Some(provider.as_str())
    {
        return Err(OAuthError::InvalidState);
    }
    session.remove(OAUTH_PENDING_STATE_KEY);
    session.remove(OAUTH_PENDING_PROVIDER_KEY);

    let payload = consume_state(&state.redis_client, &oauth_state_param)
        .await
        .map_err(OAuthError::Internal)?
        .ok_or(OAuthError::InvalidState)?;

    if payload.provider != provider {
        return Err(OAuthError::InvalidState);
    }
    // 開始時に弾いているが、state を作った後にログアウトされても利用者を作らず、
    // 2FA の前まで戻ったセッションにも結ばない
    if !OAuthSettings::is_sign_in_provider(&provider)
        && (payload.link_user_id.is_none() || session.get::<bool>("half_authed").unwrap_or(false))
    {
        return Err(OAuthError::InvalidState);
    }

    if let Some(link_user_id) = payload.link_user_id {
        let session_user_id: Option<Uuid> = session.get("user_id");
        if session_user_id != Some(link_user_id) {
            return Err(OAuthError::InvalidState);
        }
        // 開始の後に失効したセッションへ結ぶと、下の establish_login_session で有効に戻ってしまう
        if user_from_session(&session, &state).await?.is_suspended {
            return Err(OAuthError::AccountSuspended);
        }
    }
    // 連携の追加と再認証は完全認証のセッションだけ。開始の後に入り直して半認証になったら断る
    if payload.link_user_id.is_some() && session.get::<bool>("half_authed").unwrap_or(false) {
        return Err(OAuthError::InvalidState);
    }
    if payload.reauth
        && (payload.link_user_id.is_none() || !OAuthSettings::is_sign_in_provider(&provider))
    {
        return Err(OAuthError::InvalidState);
    }

    let instance_url = payload.instance_url.as_deref();
    // 開始の後に許可の一覧から外れた instance とも、トークンの交換をしない（client secret を送らぬ）
    if OAuthSettings::is_self_hosted_provider(&provider)
        && instance_url
            .and_then(|url| settings.allowed_instance_url(&provider, url))
            .is_none()
    {
        return Err(OAuthError::InstanceNotAllowed);
    }
    let provider_impl =
        resolve_provider(&provider, settings, instance_url).map_err(OAuthError::Internal)?;
    let http = provider_http(&state, &provider);
    let endpoints = provider_impl
        .endpoints(http)
        .await
        .map_err(OAuthError::Internal)?;
    let credentials =
        get_credentials(&provider, settings, instance_url).map_err(OAuthError::Internal)?;
    let redirect_uri = settings.callback_url(&provider);

    let token = exchange_code(
        http,
        &endpoints,
        &credentials,
        &code,
        &redirect_uri,
        &payload.code_verifier,
    )
    .await
    .map_err(OAuthError::Internal)?;

    let provider_info = provider_impl
        .fetch_user_info(http, &endpoints, &token.access_token)
        .await
        .map_err(OAuthError::Internal)?;

    let db_provider = settings
        .db_provider_key(&provider)
        .ok_or(OAuthError::ProviderNotConfigured)?;

    if payload.reauth {
        let result = finish_oauth_reauth(
            &state,
            &session,
            &payload,
            &db_provider,
            instance_url,
            &provider_info,
            &token,
        )
        .await;
        // 照合が違えば、印を立てずに元の画面へ戻す（JSON の頁で止めない）。画面は戻った後に本人確認を出し直す
        if matches!(result, Err(OAuthError::ReauthMismatch)) {
            let frontend_redirect = build_frontend_oauth_error_redirect(
                &state.settings.email_verification_app_url,
                &payload.error_redirect_after,
            )
            .map_err(|e| {
                warn!("oauth reauth error redirect build failed: {e}");
                OAuthError::SecurityViolation
            })?;
            return Ok(Redirect::temporary(&frontend_redirect));
        }
        return result;
    }

    let user_id = resolve_user_and_connection(
        &state,
        &provider,
        &db_provider,
        instance_url,
        &provider_info,
        &token,
        payload.link_user_id,
    )
    .await?;

    let user_model = users::Entity::find_by_id(user_id)
        .one(&state.db)
        .await?
        .ok_or(OAuthError::Unauthorized)?;

    if user_model.is_suspended {
        return Err(OAuthError::AccountSuspended);
    }

    // 連携の追加（link）はログイン中のセッションに足すだけで、作り直さない（半認証に落とさない）。
    // 印も立てぬ。盗まれたセッションで自分の連携を足して、再認証を満たせてしまう
    let twofa_required = if payload.link_user_id.is_some() {
        None
    } else {
        let twofa_required = establish_login_session(&session, &state.db, &user_model)
            .await
            .map_err(OAuthError::from)?;
        if twofa_required.is_none() {
            mark_reauthed(&session);
        }
        twofa_required
    };

    if twofa_required.is_some() {
        let twofa_redirect = format!(
            "{}/auth/2fa?redirect_after={}",
            state
                .settings
                .email_verification_app_url
                .trim_end_matches('/'),
            urlencoding::encode(&payload.redirect_after)
        );
        return Ok(Redirect::temporary(&twofa_redirect));
    }

    // フロント基底 URL は email 認証と同一（単一フロント前提）。OAuth 専用 URL は未分離。
    // email_verification_app_url is the configured frontend base URL (shared with verification emails).
    let frontend_redirect = build_frontend_redirect(
        &state.settings.email_verification_app_url,
        &payload.redirect_after,
    )
    .map_err(|e| {
        warn!("oauth success redirect build failed: {e}");
        OAuthError::SecurityViolation
    })?;

    Ok(Redirect::temporary(&frontend_redirect))
}

/// 再認証のコールバック。結んでおる連携が本人の物と照合できた時だけ、印を立てる。
/// 連携は足さず、セッションも作り直さぬ（`resolve_user_and_connection` を通さぬ）。
///
/// 照合できたら、交換したトークンを照合した連携の行へ保存してから印を立てる（保存できなければ
/// 再認証も成り立たせない）。照合が違えば行に触らない。
async fn finish_oauth_reauth(
    state: &AppState,
    session: &Session<SessionRedisPool>,
    payload: &OAuthStatePayload,
    db_provider: &str,
    instance_url: Option<&str>,
    provider_info: &ProviderUserInfo,
    token: &TokenResponse,
) -> Result<Redirect, OAuthError> {
    let user_id = payload.link_user_id.ok_or(OAuthError::InvalidState)?;
    let normalized_instance = match instance_url {
        Some(url) => Some(normalize_instance_url(url).map_err(OAuthError::Internal)?),
        None => None,
    };
    let connection = find_connection(
        &state.db,
        db_provider,
        &provider_info.provider_user_id,
        normalized_instance.as_deref(),
    )
    .await?;
    let Some(connection) = connection.filter(|c| c.user_id == user_id) else {
        return Err(OAuthError::ReauthMismatch);
    };
    let user = users::Entity::find_by_id(user_id)
        .one(&state.db)
        .await?
        .ok_or(OAuthError::Unauthorized)?;
    if user.is_bot() || user.is_suspended {
        return Err(OAuthError::AccountSuspended);
    }
    update_connection_tokens(state, connection, provider_info, token).await?;
    mark_reauthed(session);
    let frontend_redirect = build_frontend_redirect(
        &state.settings.email_verification_app_url,
        &payload.redirect_after,
    )
    .map_err(|e| {
        warn!("oauth reauth redirect build failed: {e}");
        OAuthError::SecurityViolation
    })?;
    Ok(Redirect::temporary(&frontend_redirect))
}

/// discovery で列挙する OAuth プロバイダー slug と、self-hosted インスタンス URL 入力の要否。
const OAUTH_PROVIDER_SLUGS: [(&str, bool); 8] = [
    ("github", false),
    ("gitlab", false),
    ("gitlab_selfhosted", true),
    (FORGEJO_PROVIDER, true),
    ("google", false),
    ("oidc", false),
    (GITHUB_APP_PROVIDER, false),
    (DISCORD_PROVIDER, false),
];

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/oauth/providers",
    tag = "Auth",
    summary = "有効な OAuth プロバイダー一覧",
    responses(
        (status = 200, description = "有効な OAuth プロバイダー一覧", body = OAuthProvidersResponse),
    )
)]
pub async fn list_providers(State(state): State<AppState>) -> Json<OAuthProvidersResponse> {
    let settings = &state.oauth_settings;
    let providers = OAUTH_PROVIDER_SLUGS
        .iter()
        .filter(|(slug, _)| settings.is_provider_configured(slug))
        .filter_map(|(slug, requires_instance_url)| {
            Some(OAuthProviderItem {
                provider: (*slug).to_string(),
                connection_provider: settings.db_provider_key(slug)?,
                requires_instance_url: *requires_instance_url,
                sign_in: OAuthSettings::is_sign_in_provider(slug),
            })
        })
        .collect();

    Json(OAuthProvidersResponse { providers })
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/oauth/connections",
    tag = "Auth",
    summary = "連携済み OAuth プロバイダー一覧",
    responses(
        (status = 200, description = "連携一覧", body = OAuthConnectionsResponse),
        OAuthErrors,
    )
)]
pub async fn list_connections(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<OAuthConnectionsResponse>, OAuthError> {
    let rows = oauth_connections::Entity::find()
        .filter(oauth_connections::Column::UserId.eq(user.id))
        .all(&state.db)
        .await?;
    // 接続ごとの問い合わせは並べる（1 件が遅くても他を待たせない）
    let rows = futures::future::try_join_all(
        rows.into_iter()
            .map(|row| backfill_provider_login(&state, row)),
    )
    .await?;

    let connections = rows
        .into_iter()
        .map(|row| OAuthConnectionItem {
            sign_in: OAuthSettings::is_sign_in_provider(&row.provider),
            provider: row.provider,
            provider_email: row.provider_email,
            instance_url: row.instance_url,
            provider_login: row.provider_login,
            connected_at: row.created_at.to_rfc3339(),
        })
        .collect();

    Ok(Json(OAuthConnectionsResponse { connections }))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/oauth/connections/{provider}",
    tag = "Auth",
    summary = "OAuth 連携解除",
    params(
        ("provider" = String, Path, description = "プロバイダー slug または DB provider キー"),
        ("instance_url" = Option<String>, Query, description = "GitLab self-hosted インスタンス URL")
    ),
    responses(
        (status = 204, description = "連携を解除しました"),
        OAuthErrors,
    )
)]
pub async fn disconnect_connection(
    Path(provider): Path<String>,
    Query(query): Query<DisconnectQuery>,
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<StatusCode, OAuthError> {
    auth.require_session()
        .map_err(|_| OAuthError::Unauthorized)?;

    let db_provider = resolve_disconnect_provider(&state.oauth_settings, &provider)?;

    if OAuthSettings::is_self_hosted_provider(&db_provider) && query.instance_url.is_none() {
        return Err(OAuthError::BadRequest);
    }

    let mut filter = oauth_connections::Entity::find()
        .filter(oauth_connections::Column::UserId.eq(auth.user_id))
        .filter(oauth_connections::Column::Provider.eq(&db_provider));

    if let Some(instance_url) = query.instance_url.as_deref() {
        let normalized = normalize_instance_url(instance_url).map_err(OAuthError::Internal)?;
        filter = filter.filter(oauth_connections::Column::InstanceUrl.eq(normalized));
    }

    with_transaction::<(), OAuthError, _>(&state.db, |txn| {
        Box::pin(async move {
            let user = users::Entity::find_by_id(auth.user_id)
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
                    .filter(oauth_connections::Column::UserId.eq(auth.user_id))
                    .filter(oauth_connections::Column::Provider.is_not_in(LINK_ONLY_PROVIDERS))
                    .count(txn)
                    .await?;

                let passkey_count = count_user_passkeys(txn, auth.user_id)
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
    .await?;

    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/password",
    tag = "Auth",
    summary = "OAuth ユーザーの初回パスワード設定",
    request_body = SetPasswordRequest,
    responses(
        (status = 204, description = "パスワードを設定しました"),
        OAuthErrors,
    )
)]
pub async fn set_initial_password(
    State(state): State<AppState>,
    session: Session<SessionRedisPool>,
    auth: AuthUser,
    Valid(Json(payload)): Valid<Json<SetPasswordRequest>>,
) -> Result<StatusCode, OAuthError> {
    auth.require_session()
        .map_err(|_| OAuthError::Unauthorized)?;
    // 初回のパスワードは、パスワードでの再認証の手段になる。cookie だけで通すと、盗んだ者が自分の
    // パスワードを付けて、そのパスワードで再認証を満たせてしまう
    require_recent_auth(&session, state.settings.reauth_window_secs)?;

    let user = users::Entity::find_by_id(auth.user_id)
        .one(&state.db)
        .await?
        .ok_or(OAuthError::Unauthorized)?;

    if user.password_hash.is_some() {
        return Err(OAuthError::PasswordAlreadySet);
    }

    let password_hash = create_password_hash_async(payload.password.clone())
        .await
        .map_err(OAuthError::from)?;

    let mut active: users::ActiveModel = user.into();
    active.password_hash = Set(Some(password_hash));
    active.update(&state.db).await?;

    Ok(StatusCode::NO_CONTENT)
}

async fn resolve_user_and_connection(
    state: &AppState,
    provider_slug: &str,
    db_provider: &str,
    instance_url: Option<&str>,
    provider_info: &ProviderUserInfo,
    token: &TokenResponse,
    link_user_id: Option<Uuid>,
) -> Result<Uuid, OAuthError> {
    let normalized_instance = match instance_url {
        Some(url) => Some(normalize_instance_url(url).map_err(OAuthError::Internal)?),
        None => None,
    };

    let existing = find_connection(
        &state.db,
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
            .one(&state.db)
            .await?
            .ok_or(OAuthError::Unauthorized)?;
        if user.is_bot() {
            return Err(OAuthError::Unauthorized);
        }
        update_connection_tokens(state, conn, provider_info, token).await?;
        return Ok(user_id);
    }

    if let Some(link_user_id) = link_user_id {
        // 別々のアカウントを同時に結んでも 1 件になるよう、利用者の行で直列にする
        let txn = state.db.begin().await?;
        users::Entity::find_by_id(link_user_id)
            .lock_exclusive()
            .one(&txn)
            .await?
            .ok_or(OAuthError::Unauthorized)?;
        ensure_no_provider_conflict(
            &txn,
            link_user_id,
            db_provider,
            normalized_instance.as_deref(),
        )
        .await?;
        insert_connection_txn(
            state,
            &txn,
            link_user_id,
            db_provider,
            normalized_instance.as_deref(),
            provider_info,
            token,
        )
        .await?;
        txn.commit().await?;
        return Ok(link_user_id);
    }

    // 新しい利用者を作るのは、登録が開いておる時だけ（既存の利用者のログインと連携は上で済んでおる）
    if !user_registration_enabled(&state.db).await? {
        return Err(OAuthError::RegistrationDisabled);
    }

    if let Some(email) = provider_info.email.as_deref() {
        let normalized = normalize_email(email);
        if users::Entity::find()
            .filter(users::Column::Email.eq(normalized))
            .one(&state.db)
            .await?
            .is_some()
        {
            return Err(OAuthError::EmailConflict);
        }
    }

    create_oauth_user_and_connection(
        state,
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

/// provider へ送る HTTP クライアント。Forgejo はリダイレクトを追わない（許可の一覧の instance が
/// 一覧の外や内部のアドレスへ転送しても、そこへ client secret やトークンを送らない）。
fn provider_http<'a>(state: &'a AppState, provider_slug: &str) -> &'a reqwest::Client {
    if provider_slug == FORGEJO_PROVIDER {
        service::forgejo::client::http()
    } else {
        &state.http_client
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
    state: &AppState,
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
    let access_token_enc = encrypt_token(&state.oauth_settings.encryption_key, &token.access_token)
        .map_err(OAuthError::Internal)?;
    let refresh_token_enc = match &token.refresh_token {
        Some(rt) => Some(
            encrypt_token(&state.oauth_settings.encryption_key, rt)
                .map_err(OAuthError::Internal)?,
        ),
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
    state: &AppState,
    mut row: oauth_connections::Model,
) -> Result<oauth_connections::Model, OAuthError> {
    if row.provider_login.is_some() || row.token_expires_at.is_some_and(|at| at <= Utc::now()) {
        return Ok(row);
    }
    let Some(access_token_enc) = row.access_token_enc.clone() else {
        return Ok(row);
    };
    // 汎用 OIDC の接続（`oidc:{issuer}`）など、slug から引けないものは対象外
    let Ok(provider) = resolve_provider(
        &row.provider,
        &state.oauth_settings,
        row.instance_url.as_deref(),
    ) else {
        return Ok(row);
    };
    let info = tokio::time::timeout(BACKFILL_TIMEOUT, async {
        let access_token = decrypt_token(&state.oauth_settings.encryption_key, &access_token_enc)?;
        let http = provider_http(state, &row.provider);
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
    let txn = state.db.begin().await?;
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
    state: &AppState,
    conn: oauth_connections::Model,
    provider_info: &ProviderUserInfo,
    token: &TokenResponse,
) -> Result<(), OAuthError> {
    let access_token_enc = encrypt_token(&state.oauth_settings.encryption_key, &token.access_token)
        .map_err(OAuthError::Internal)?;
    let refresh_token_enc = match &token.refresh_token {
        Some(rt) => Some(
            encrypt_token(&state.oauth_settings.encryption_key, rt)
                .map_err(OAuthError::Internal)?,
        ),
        None => conn.refresh_token_enc.clone(),
    };

    // 改名していれば新しい名前に付け替える（ログインのたびに控え直す）
    let login = provider_login(provider_info);
    let txn = state.db.begin().await?;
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
    state: &AppState,
    provider_slug: &str,
    db_provider: &str,
    instance_url: Option<&str>,
    provider_info: &ProviderUserInfo,
    token: &TokenResponse,
) -> Result<Uuid, OAuthError> {
    let user_id = Uuid::new_v4();
    let username = derive_unique_username(&state.db, &provider_info.username).await?;
    let email = provider_info
        .email
        .as_ref()
        .map(|e| normalize_email(e))
        .unwrap_or_else(|| format!("{user_id}@oauth.local"));

    if users::is_bot_email(&email) {
        return Err(OAuthError::Unauthorized);
    }
    let access_token_enc = encrypt_token(&state.oauth_settings.encryption_key, &token.access_token)
        .map_err(OAuthError::Internal)?;
    let refresh_token_enc = match &token.refresh_token {
        Some(rt) => Some(
            encrypt_token(&state.oauth_settings.encryption_key, rt)
                .map_err(OAuthError::Internal)?,
        ),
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

    let user_id = with_transaction::<Uuid, OAuthError, _>(&state.db, |txn| {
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

    // 確認済みでない email は、password の登録と同じ確認 mail の流れに載せる。送れずとも
    // 利用者は作れておるゆえ止めない（再送の口から送り直せる）
    if let Some(email) = verify_email_to
        && let Err(e) = verification_email::enqueue(
            state.verification_email_storage.as_ref(),
            VerificationEmailJob::new(user_id, email),
        )
        .await
    {
        warn!(user_id = %user_id, error = ?e, "oauth verification email enqueue failed");
    }

    Ok(user_id)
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
    settings: &service::oauth::OAuthSettings,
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
