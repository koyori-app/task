use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::Redirect,
};
use axum_session::Session;
use axum_session_redispool::SessionRedisPool;
use axum_valid::Valid;
use tracing::warn;
use uuid::Uuid;

use crate::extractors::{CurrentUser, OptionalAuthUser, user_from_session};
use crate::openapi::{InvalidInputError, OAuthErrors};
use auth_core::client::{TokenResponse, exchange_code};
use auth_core::pkce::{generate_pkce_pair, generate_state};
use auth_core::provider::{ProviderUserInfo, build_authorize_url};
use auth_core::state::{
    build_frontend_oauth_error_redirect, build_frontend_redirect, sanitize_redirect_path,
};
use auth_core::url_guard::normalize_instance_url;
use job::{VerificationEmailJob, verification_email};
use service::login_session::establish_login_session;
use service::oauth::connections::{
    self, ensure_not_bot, load_login_user, provider_http, reauth_with_connection,
    resolve_user_and_connection,
};
use service::oauth::{
    DISCORD_PROVIDER, FORGEJO_PROVIDER, GITHUB_APP_PROVIDER, OAuthError, OAuthSettings,
    OAuthStatePayload, consume_state, get_credentials, resolve_provider, store_state,
};
use service::reauth::{mark_reauthed, require_recent_auth};

use payload::oauth::*;

use crate::AppState;

const OAUTH_PENDING_STATE_KEY: &str = "oauth_pending_state";
const OAUTH_PENDING_PROVIDER_KEY: &str = "oauth_pending_provider";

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
        ("instance_url" = Option<String>, Query, description = "運用者が許した self-hosted の instance の URL（`/oauth/providers` の `instance_url`）"),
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
        ensure_not_bot(&state.db, auth.user_id).await?;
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
    if !reauth
        && let Some(auth) = optional_auth.0.as_ref()
        && OAuthSettings::is_sign_in_provider(&provider)
    {
        require_recent_auth(&session, auth.user_id, state.settings.reauth_window_secs)?;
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
        .endpoints(provider_http(&state.http_client, &provider))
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
    let http = provider_http(&state.http_client, &provider);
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

    let resolved = resolve_user_and_connection(
        &state.db,
        settings,
        &provider,
        &db_provider,
        instance_url,
        &provider_info,
        &token,
        payload.link_user_id,
    )
    .await?;
    let user_id = resolved.user_id;

    // 確認済みでない email は、password の登録と同じ確認 mail の流れに載せる。送れずとも
    // 利用者は作れておるゆえ止めない（再送の口から送り直せる）
    if let Some(email) = resolved.verify_email_to
        && let Err(e) = verification_email::enqueue(
            state.verification_email_storage.as_ref(),
            VerificationEmailJob::new(user_id, email),
        )
        .await
    {
        warn!(user_id = %user_id, error = ?e, "oauth verification email enqueue failed");
    }

    let user_model = load_login_user(&state.db, user_id).await?;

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
            mark_reauthed(&session, user_model.id);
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
    reauth_with_connection(
        &state.db,
        &state.oauth_settings,
        user_id,
        db_provider,
        instance_url,
        provider_info,
        token,
    )
    .await?;
    mark_reauthed(session, user_id);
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

/// discovery で列挙する OAuth プロバイダー slug。
const OAUTH_PROVIDER_SLUGS: [&str; 8] = [
    "github",
    "gitlab",
    "gitlab_selfhosted",
    FORGEJO_PROVIDER,
    "google",
    "oidc",
    GITHUB_APP_PROVIDER,
    DISCORD_PROVIDER,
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
        .into_iter()
        .filter(|slug| settings.is_provider_configured(slug))
        .filter_map(|slug| Some((slug, settings.db_provider_key(slug)?)))
        .flat_map(|(slug, connection_provider)| {
            let entries = if OAuthSettings::is_self_hosted_provider(slug) {
                settings
                    .self_hosted_instances(slug)
                    .into_iter()
                    .map(|(url, name)| (Some(url.to_string()), Some(name.to_string())))
                    .collect()
            } else {
                vec![(None, None)]
            };
            entries
                .into_iter()
                .map(move |(instance_url, display_name)| OAuthProviderItem {
                    provider: slug.to_string(),
                    connection_provider: connection_provider.clone(),
                    instance_url,
                    display_name,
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
    let rows = connections::list_connections(
        &state.db,
        &state.oauth_settings,
        &state.http_client,
        user.id,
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
        ("instance_url" = Option<String>, Query, description = "解除する self-hosted の連携の instance の URL（`/oauth/connections` の `instance_url`）")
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
    user: CurrentUser,
) -> Result<StatusCode, OAuthError> {
    connections::disconnect_connection(
        &state.db,
        &state.oauth_settings,
        user.id,
        &provider,
        query.instance_url.as_deref(),
    )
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
        InvalidInputError,
    )
)]
pub async fn set_initial_password(
    State(state): State<AppState>,
    session: Session<SessionRedisPool>,
    user: CurrentUser,
    Valid(Json(payload)): Valid<Json<SetPasswordRequest>>,
) -> Result<StatusCode, OAuthError> {
    // 初回のパスワードは、パスワードでの再認証の手段になる。cookie だけで通すと、盗んだ者が自分の
    // パスワードを付けて、そのパスワードで再認証を満たせてしまう
    require_recent_auth(&session, user.id, state.settings.reauth_window_secs)?;

    connections::set_initial_password(&state.db, user.id, payload.password.clone()).await?;

    Ok(StatusCode::NO_CONTENT)
}
