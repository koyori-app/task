//! GitLab 連携（docs/dev/features/tasks/gitlab-integration.md）。
//!
//! 接続は、利用者の OAuth2 の認可（連携専用。ログインの OAuth とは別）でプロジェクトの
//! Maintainer を確かめ、利用者のトークンで Webhook を作る。同期・MR の取得は
//! インスタンスの bot のトークンで行う。連携行は `service::forge::integration` の関数
//! からだけ引き、必ず `host = 'gitlab'` で絞る。許可の一覧に無い URL へは通信しない。

use auth_core::client::exchange_code;
use auth_core::crypto::{decrypt_token, encrypt_token};
use auth_core::pkce::generate_pkce_pair;
use auth_core::provider::{ProviderConfig, ProviderEndpoints, build_authorize_url};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
};
use common::settings::{GitlabInstanceSettings, GitlabIntegrationSettings};
use forge_gitlab::webhook::SigningToken;
use job::github_webhook::{self, GithubWebhookJob};
use payload::gitlab::*;
use rand::Rng;
use service::forge::events::{ForgeEvent, ForgeRepo};
use service::forge::integration::{self, GITLAB_HOST, GitlabIntegration as GitlabRow, Integration};
use service::gitlab::client::{
    GitlabError, HookEvents, NewHook, ProjectRef, WebhookCleanup, bot_client,
    delete_webhook_best_effort, hook_gone_after_not_found, user_client, version_supported,
};
use service::gitlab::install_state::{self, GitlabOAuthState, GitlabSelectPayload, LeftHook};
use service::gitlab::projects;
use service::gitlab::webhook::{
    self as delivery, DeliveryHeaders, EVENT_HEADER, Rejection, WEBHOOK_ID_HEADER,
    WEBHOOK_SIGNATURE_HEADER, WEBHOOK_TIMESTAMP_HEADER,
};
use service::gitlab::webhook_events::{self, Dropped};
use uuid::Uuid;

use crate::AppState;
use crate::error::AppError;
use crate::extractors::AuthUser;
use crate::handlers::forge::token_from_headers;
use crate::handlers::github::{
    enqueue_import, integration_already_connected, require_integration_manager,
    settings_redirect_url,
};
use crate::handlers::project_members::require_project_admin;
use crate::openapi::CrudErrors;

/// 選択トークンを載せるリクエストヘッダー。クエリに載せるとアクセスログに残る。
const SELECT_TOKEN_HEADER: &str = "X-Gitlab-Select-Token";

/// 連携の OAuth の scope。Webhook の登録と project の読みに `api` が要る。
/// ログインの OAuth（`read_user`）とは別で、`auth-core-gitlab` の provider は使わない。
const OAUTH_SCOPES: [&str; 1] = ["api"];

fn instance_not_allowed() -> AppError {
    AppError::BadRequestDetail("oauth-instance-not-allowed".into())
}

fn endpoints(instance: &GitlabInstanceSettings) -> ProviderEndpoints {
    ProviderEndpoints {
        authorize_url: format!("{}/oauth/authorize", instance.url),
        token_url: format!("{}/oauth/token", instance.url),
        userinfo_url: format!("{}/api/v4/user", instance.url),
        scopes: OAUTH_SCOPES.to_vec(),
        use_oidc_id_token: false,
    }
}

fn callback_url(state: &AppState) -> String {
    format!("{}/v1/gitlab/callback", state.oauth_settings.app_base_url)
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/authorize",
    tag = "GitLab",
    summary = "GitLab の認可 URL 取得（連携するプロジェクトの選択の開始）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        GitlabAuthorizeQuery,
    ),
    responses(
        (status = 200, body = GitlabAuthorizeUrlResponse, description = "GitLab の認可 URL"),
        (status = 400, description = "許可の一覧に無いインスタンス（oauth-instance-not-allowed）", body = crate::error::ServerError),
        CrudErrors,
    )
)]
pub async fn start_gitlab_authorize(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Query(query): Query<GitlabAuthorizeQuery>,
) -> Result<Json<GitlabAuthorizeUrlResponse>, AppError> {
    let gitlab = state.settings.require_gitlab()?;
    require_integration_manager(&state, &auth, tenant_id, project_id).await?;
    let instance = gitlab
        .instance(&query.instance_url)
        .ok_or_else(instance_not_allowed)?;
    authorize_url(&state, &auth, tenant_id, project_id, instance, None).await
}

/// 認可の state を置き、GitLab の認可画面の URL を返す。`remove_hook` は backend の控えだけを渡す。
async fn authorize_url(
    state: &AppState,
    auth: &AuthUser,
    tenant_id: Uuid,
    project_id: Uuid,
    instance: &GitlabInstanceSettings,
    remove_hook: Option<LeftHook>,
) -> Result<Json<GitlabAuthorizeUrlResponse>, AppError> {
    let pkce = generate_pkce_pair();
    let state_token = install_state::new_state_token();
    install_state::store_state(
        &state.redis_client,
        &state_token,
        &GitlabOAuthState {
            tenant_id,
            project_id,
            user_id: auth.user_id,
            instance_url: instance.url.clone(),
            code_verifier: pkce.code_verifier,
            remove_hook,
        },
    )
    .await
    .map_err(AppError::Internal)?;

    let url = build_authorize_url(
        &endpoints(instance),
        &instance.client_id,
        &callback_url(state),
        &state_token,
        &pkce.code_challenge,
    );
    Ok(Json(GitlabAuthorizeUrlResponse { url }))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/left-webhook/authorize",
    tag = "GitLab",
    summary = "解除のときに消せなかった GitLab の Webhook を、利用者の認可で消す（認可 URL の取得）",
    description = "解除のときに bot で消せなかった Webhook を、解除できる人の GitLab の認可（OAuth）で消す。\
                   消す Webhook は backend の控え（`left_webhook`）だけから決め、要求からは受けない。\
                   callback が消した結果を `gitlab_webhook=removed` か `gitlab_error=webhook_not_removed` で設定画面へ返す",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    responses(
        (status = 200, body = GitlabAuthorizeUrlResponse, description = "GitLab の認可 URL"),
        (status = 400, description = "控えのインスタンスが許可の一覧から外れた（oauth-instance-not-allowed）", body = crate::error::ServerError),
        (status = 404, description = "消せなかった Webhook の控えが無い（消した後・期限切れ）", body = crate::error::ServerError),
        CrudErrors,
    )
)]
pub async fn start_gitlab_left_webhook_removal(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<GitlabAuthorizeUrlResponse>, AppError> {
    let gitlab = state.settings.require_gitlab()?;
    require_integration_manager(&state, &auth, tenant_id, project_id).await?;
    let hook = install_state::load_left_hook(&state.redis_client, project_id)
        .await
        .map_err(AppError::Internal)?
        .ok_or(AppError::NotFound)?;
    // 一覧から外れたインスタンスへは通信しない（認可画面へも送らない）
    let instance = gitlab
        .instance(&hook.instance_url)
        .ok_or_else(instance_not_allowed)?;
    authorize_url(&state, &auth, tenant_id, project_id, instance, Some(hook)).await
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/callback",
    tag = "GitLab",
    summary = "GitLab の認可コールバック",
    params(GitlabCallbackQuery),
    responses(
        (status = 307, description = "設定画面へリダイレクト（選択トークンは URL フラグメント）"),
        (status = 400, description = "無効な state"),
        (status = 403, description = "利用者の不一致"),
    )
)]
pub async fn gitlab_callback(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<GitlabCallbackQuery>,
) -> Result<Response, AppError> {
    let gitlab = state.settings.require_gitlab()?;
    auth.require_session()?;

    let Some(payload) = install_state::consume_state(&state.redis_client, &query.state)
        .await
        .map_err(AppError::Internal)?
    else {
        return Err(AppError::BadRequest);
    };
    if payload.user_id != auth.user_id {
        return Err(AppError::Forbidden);
    }
    let redirect_to = settings_redirect_url(
        &state.db,
        &gitlab.frontend_base_url,
        payload.tenant_id,
        payload.project_id,
    )
    .await?;
    let (tenant_id, project_id) = (payload.tenant_id, payload.project_id);

    // 理由を付けていない失敗（Redis・DB の障害など）も、JSON ではなく設定画面へ戻す。
    // 障害を隠さないよう、ここで error として残す。
    match finish_callback(&state, gitlab, &auth, payload, &query, &redirect_to).await {
        Ok(response) => Ok(response),
        Err(e) => {
            tracing::error!(
                error = ?e,
                %tenant_id,
                %project_id,
                "gitlab callback: failed after the redirect target was resolved"
            );
            Ok(
                Redirect::temporary(&format!("{redirect_to}&gitlab_error=internal_error"))
                    .into_response(),
            )
        }
    }
}

/// 戻り先が決まった後の callback。`Err` は呼び出し側が `internal_error` で設定画面へ戻す。
async fn finish_callback(
    state: &AppState,
    gitlab: &GitlabIntegrationSettings,
    auth: &AuthUser,
    payload: GitlabOAuthState,
    query: &GitlabCallbackQuery,
    redirect_to: &str,
) -> Result<Response, AppError> {
    let fail = |reason: &str| -> Result<Response, AppError> {
        Ok(Redirect::temporary(&format!("{redirect_to}&gitlab_error={reason}")).into_response())
    };

    if query.error.is_some() {
        return fail("authorization_denied");
    }
    let Some(code) = query.code.as_deref() else {
        return fail("authorization_denied");
    };
    let Some(instance) = gitlab.instance(&payload.instance_url) else {
        // 運用者が許可の一覧から外した。外へは通信しない
        return fail("gitlab_unavailable");
    };
    let token = match exchange_code(
        service::gitlab::client::http(),
        &endpoints(instance),
        &ProviderConfig {
            client_id: instance.client_id.clone(),
            client_secret: instance.client_secret.clone(),
        },
        code,
        &callback_url(state),
        &payload.code_verifier,
    )
    .await
    {
        Ok(token) => token,
        Err(error) => {
            // 応答の `error_description` は相手の自由記述なので出さず、通信の誤りだけを残す
            let error = error
                .downcast_ref::<reqwest::Error>()
                .map(tracing::field::display);
            tracing::warn!(error, instance_url = %instance.url, "gitlab token exchange failed");
            return fail("gitlab_unavailable");
        }
    };

    // 消せなかった Webhook を消すための認可なら、選択トークンを作らずに消して戻る
    if let Some(hook) = payload.remove_hook {
        // 認可の間に権限を外されていないか、もう一度確かめる
        match require_integration_manager(state, auth, payload.tenant_id, payload.project_id).await
        {
            Ok(_) => {}
            // テナントから外れた人は NotFound、2FA の強制に満たない人は ForbiddenDetail になる
            Err(AppError::Forbidden | AppError::ForbiddenDetail(_) | AppError::NotFound) => {
                return fail("forbidden");
            }
            Err(e) => return Err(e),
        }
        return remove_left_hook(
            state,
            gitlab,
            payload.project_id,
            &hook,
            &token.access_token,
            redirect_to,
        )
        .await;
    }

    let select_token = install_state::new_state_token();
    install_state::store_select_token(
        &state.redis_client,
        &select_token,
        &GitlabSelectPayload {
            tenant_id: payload.tenant_id,
            project_id: payload.project_id,
            user_id: payload.user_id,
            instance_url: instance.url.clone(),
            user_access_token_enc: encrypt_token(&gitlab.token_encryption_key, &token.access_token)
                .map_err(AppError::Internal)?,
        },
    )
    .await
    .map_err(AppError::Internal)?;

    // クエリではなくフラグメントで渡す（frontend / CDN のアクセスログと Referer に残さない）
    Ok(Redirect::temporary(&format!("{redirect_to}#gitlab_select={select_token}")).into_response())
}

/// 利用者のトークンで、控えの Webhook を消す。消せたか（もう無かったを含む）を設定画面へ返す。
/// トークンはこの中でだけ使い、保存しない。誤りの文と応答の本文はログに出さない。
async fn remove_left_hook(
    state: &AppState,
    gitlab: &GitlabIntegrationSettings,
    project_id: Uuid,
    hook: &LeftHook,
    access_token: &str,
    redirect_to: &str,
) -> Result<Response, AppError> {
    let removed = match user_client(gitlab, &hook.instance_url, access_token) {
        Ok(client) => match client
            .delete_hook(&ProjectRef::Id(hook.repo_id), hook.webhook_id)
            .await
        {
            Ok(()) => true,
            // もう無い（GitLab で手で消した）。読めないプロジェクトも 404 なので、読めて Maintainer
            // 以上と確かめられたときだけ
            Err(error)
                if error.status() == Some(404)
                    && hook_gone_after_not_found(&client, hook.repo_id).await =>
            {
                true
            }
            Err(error) => {
                tracing::warn!(
                    status = error.status(),
                    repo_id = hook.repo_id,
                    webhook_id = hook.webhook_id,
                    "gitlab left hook could not be deleted with the user's token"
                );
                false
            }
        },
        // 認可の間に許可の一覧から外された
        Err(_) => false,
    };
    if !removed {
        return Ok(
            Redirect::temporary(&format!("{redirect_to}&gitlab_error=webhook_not_removed"))
                .into_response(),
        );
    }
    // 控えが残ると画面は「Webhook が残っている」と出し続けるので、外せるまで removed と言わない。
    // もう一度通せば、削除は 404（もう無い）になり、控えだけを外せる
    install_state::clear_left_hook(&state.redis_client, project_id, hook)
        .await
        .map_err(AppError::Internal)?;
    Ok(Redirect::temporary(&format!("{redirect_to}&gitlab_webhook=removed")).into_response())
}

/// 選択トークンを経路と本人に照らして確かめ、利用者のトークンを取り出す。
fn check_select_payload(
    gitlab: &GitlabIntegrationSettings,
    auth: &AuthUser,
    tenant_id: Uuid,
    project_id: Uuid,
    payload: Option<&GitlabSelectPayload>,
) -> Result<String, AppError> {
    let payload = payload.ok_or(AppError::BadRequest)?;
    if payload.user_id != auth.user_id {
        return Err(AppError::Forbidden);
    }
    if payload.tenant_id != tenant_id || payload.project_id != project_id {
        return Err(AppError::BadRequest);
    }
    decrypt_token(&gitlab.token_encryption_key, &payload.user_access_token_enc)
        .map_err(AppError::Internal)
}

fn gitlab_failure(error: GitlabError) -> AppError {
    match error.status() {
        // 利用者のトークンが失効している。選び直してもらう
        Some(401) => AppError::BadRequest,
        _ => AppError::Internal(error.into()),
    }
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/projects",
    tag = "GitLab",
    summary = "選択トークンの利用者が Maintainer 以上のプロジェクト一覧",
    params(
        ("tenant_id" = Uuid, Path),
        ("project_id" = Uuid, Path),
        ("X-Gitlab-Select-Token" = String, Header),
    ),
    responses((status = 200, body = GitlabProjectsResponse, description = "プロジェクト一覧"), CrudErrors)
)]
pub async fn list_gitlab_projects(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Result<Json<GitlabProjectsResponse>, AppError> {
    let gitlab = state.settings.require_gitlab()?;
    require_integration_manager(&state, &auth, tenant_id, project_id).await?;

    let select_token = token_from_headers(&headers, SELECT_TOKEN_HEADER)?;
    // 一覧は何度でも開けるようトークンを消費しない（確定は POST /connect）
    let stored = install_state::peek_select_token(&state.redis_client, select_token)
        .await
        .map_err(AppError::Internal)?;
    let user_token = check_select_payload(gitlab, &auth, tenant_id, project_id, stored.as_ref())?;
    let instance_url = stored.map(|p| p.instance_url).unwrap_or_default();
    let client = user_client(gitlab, &instance_url, &user_token).map_err(AppError::Internal)?;
    let listed = projects::list_maintainer_projects(&client)
        .await
        .map_err(gitlab_failure)?;
    Ok(Json(GitlabProjectsResponse {
        projects: listed
            .into_iter()
            .filter_map(|project| {
                let (owner, name) =
                    projects::split_path_with_namespace(&project.path_with_namespace)?;
                Some(GitlabProjectItem {
                    id: project.id,
                    owner,
                    name,
                })
            })
            .collect(),
    }))
}

/// Webhook の署名の token（`whsec_{base64}`、32 バイトの乱数の鍵）を作る。
fn new_signing_token() -> SigningToken {
    let mut key = [0u8; 32];
    rand::rng().fill_bytes(&mut key);
    SigningToken::from_key(key)
}

/// GitLab が hook の登録を断った理由を、利用者に出せる形に直す。
fn webhook_failure(error: GitlabError) -> AppError {
    match error.status() {
        Some(401) => AppError::BadRequest,
        Some(403) => AppError::ForbiddenDetail("gitlab-project-maintainer-required".into()),
        // 宛先が private の address だった（GitLab は既定で断る）など、GitLab が登録を受け付けない
        Some(400 | 422) => AppError::ConflictDetail("gitlab-webhook-rejected".into()),
        _ => AppError::Internal(error.into()),
    }
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/connect",
    tag = "GitLab",
    summary = "選択したプロジェクトを連携（Webhook の登録）",
    params(
        ("tenant_id" = Uuid, Path),
        ("project_id" = Uuid, Path),
    ),
    request_body = GitlabConnectRequest,
    responses(
        (status = 204, description = "連携完了"),
        (status = 400, description = "許可の一覧に無いインスタンス（oauth-instance-not-allowed）、プロジェクトの path を扱えない（gitlab-project-path-unsupported）", body = crate::error::ServerError),
        (status = 403, description = "利用者がプロジェクトの Maintainer でない（gitlab-project-maintainer-required）", body = crate::error::ServerError),
        (status = 409, description = "別のホストと連携中（integration-already-connected）、bot が足りない（gitlab-bot-access-missing）、GitLab の版が古い（gitlab-version-unsupported）、Webhook を登録できない（gitlab-webhook-rejected・gitlab-signing-token-unsupported）", body = crate::error::ServerError),
        CrudErrors,
    )
)]
pub async fn connect_gitlab_project(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<GitlabConnectRequest>,
) -> Result<StatusCode, AppError> {
    let gitlab = state.settings.require_gitlab()?;
    require_integration_manager(&state, &auth, tenant_id, project_id).await?;

    // ここまでの拒否ではトークンを消費しない（選び直せる）
    let stored = install_state::peek_select_token(&state.redis_client, &body.select_token)
        .await
        .map_err(AppError::Internal)?;
    let user_token = check_select_payload(gitlab, &auth, tenant_id, project_id, stored.as_ref())?;
    let host_url = stored.map(|p| p.instance_url).unwrap_or_default();
    // 許可の一覧に無い URL へは、ここから先も一切通信しない
    if gitlab.instance(&host_url).is_none() {
        return Err(instance_not_allowed());
    }

    // (1) Webhook を作る前に、別のホストと連携中でないことを確かめる（ロック無し）
    if let Some(Integration::Github(_) | Integration::Forgejo(_)) =
        integration::find_for_project(&state.db, project_id).await?
    {
        return Err(integration_already_connected());
    }

    // 版の下限（署名の token が使える 19.1）。bot の token で引く
    let bot = bot_client(gitlab, &host_url).map_err(AppError::Internal)?;
    let metadata = bot
        .metadata()
        .await
        .map_err(|e| AppError::Internal(e.into()))?;
    if !version_supported(&metadata) {
        return Err(AppError::ConflictDetail(
            "gitlab-version-unsupported".into(),
        ));
    }

    let user = user_client(gitlab, &host_url, &user_token).map_err(AppError::Internal)?;
    if projects::verify_user_project_maintainer(&user, body.project_id)
        .await
        .map_err(gitlab_failure)?
        .is_none()
    {
        return Err(AppError::ForbiddenDetail(
            "gitlab-project-maintainer-required".into(),
        ));
    }
    // 連携の行の owner / name は、bot が引いた API の `path_with_namespace` の表記で入れる
    let Some(info) = projects::verify_bot_project_access(&bot, body.project_id)
        .await
        .map_err(|e| AppError::Internal(e.into()))?
    else {
        return Err(AppError::ConflictDetail("gitlab-bot-access-missing".into()));
    };
    let Some((repo_owner, repo_name)) =
        projects::split_path_with_namespace(&info.path_with_namespace)
    else {
        return Err(AppError::BadRequestDetail(
            "gitlab-project-path-unsupported".into(),
        ));
    };

    // 同じトークンでの POST が同時に来ても、取れた 1 本だけが先へ進む
    let Some((taken, expires_at)) =
        install_state::take_select_token(&state.redis_client, &body.select_token)
            .await
            .map_err(AppError::Internal)?
    else {
        return Err(AppError::BadRequest);
    };
    // 戻すときは、元の失効時刻のままにする（有効期限を延ばさない）
    let restore = || async {
        if let Err(error) = install_state::restore_select_token(
            &state.redis_client,
            &body.select_token,
            &taken,
            expires_at,
        )
        .await
        {
            tracing::warn!(error = %error, "restore gitlab select token failed");
        }
    };

    // 受け口は連携ごとの URL。登録する前に連携の id を決めて、宛先に埋める
    let integration_id = Uuid::new_v4();
    let signing_token = new_signing_token();
    let secret_enc = match encrypt_token(&gitlab.token_encryption_key, &signing_token.to_whsec()) {
        Ok(enc) => enc,
        Err(error) => {
            restore().await;
            return Err(AppError::Internal(error));
        }
    };
    let target = ProjectRef::Id(info.id);
    let hook = match user
        .create_hook(
            &target,
            &NewHook {
                url: gitlab.webhook_url(integration_id),
                signing_token,
                events: HookEvents {
                    push: true,
                    merge_requests: true,
                    note: true,
                    issues: true,
                },
            },
        )
        .await
    {
        Ok(hook) => hook,
        Err(error) => {
            restore().await;
            return Err(webhook_failure(error));
        }
    };
    // 署名の token は応答に返らない。受け付けた印が無い（署名に対応しない版）なら消して断る
    if hook.signing_token_present != Some(true) {
        if let Err(error) = user.delete_hook(&target, hook.id).await {
            tracing::warn!(error = %error, webhook_id = hook.id, "compensating gitlab hook delete failed");
        }
        restore().await;
        return Err(AppError::ConflictDetail(
            "gitlab-signing-token-unsupported".into(),
        ));
    }

    // (2) プロジェクトの行をロックして読み直し、旧い GitLab の行を消してから新しい世代で入れる
    let committed = service::gitlab::connection::replace(
        &state.db,
        integration_id,
        project_id,
        &host_url,
        &repo_owner,
        &repo_name,
        info.id,
        hook.id,
        secret_enc,
        auth.user_id,
    )
    .await;

    match committed {
        Ok(previous) => {
            // 繋ぎ直しでも、旧い hook は新しい hook と別物なので消す（bot で。失敗は警告だけ）
            if let Some(row) = previous {
                delete_webhook_best_effort(gitlab, &row.host_url, row.repo_id, row.webhook_id)
                    .await;
            }
            Ok(StatusCode::NO_CONTENT)
        }
        Err(error) => {
            // 作った hook を消し、選び直せるようにトークンを戻す。消せなくても、受け口の宛先に
            // 連携の行が無いので配信は 404 になる
            if let Err(delete_error) = user.delete_hook(&target, hook.id).await {
                tracing::warn!(error = %delete_error, webhook_id = hook.id, "compensating gitlab hook delete failed");
            }
            restore().await;
            Err(error)
        }
    }
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/integration",
    tag = "GitLab",
    summary = "GitLab 連携状態取得",
    params(
        ("tenant_id" = Uuid, Path),
        ("project_id" = Uuid, Path),
    ),
    responses(
        (status = 200, body = GitlabIntegrationResponse, description = "GitLab 連携の状態"),
        CrudErrors,
    )
)]
pub async fn get_gitlab_integration(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<GitlabIntegrationResponse>, AppError> {
    // GitLab を設定していない環境では 404（画面はカードを出さない）
    let gitlab = state.settings.require_gitlab()?;
    auth.require_session()?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let can_manage =
        match require_project_admin(&state.db, tenant_id, project_id, auth.user_id).await {
            Ok(()) => true,
            Err(AppError::Forbidden) => false,
            Err(error) => return Err(error),
        };
    let instances = gitlab
        .instances
        .iter()
        .map(|instance| instance.url.clone())
        .collect();
    // 消せなかった Webhook は、消せる人（連携を変えられる人）にだけ見せる
    let left_webhook = if can_manage {
        install_state::load_left_hook(&state.redis_client, project_id)
            .await
            .map_err(AppError::Internal)?
            .map(|hook| GitlabLeftWebhook {
                host_url: hook.instance_url,
                repo_path: hook.repo_path,
                webhook_url: hook.webhook_url,
            })
    } else {
        None
    };

    // GitHub・Forgejo と連携しているプロジェクトは「未連携」として答える
    Ok(Json(
        match integration::find_gitlab_for_project(&state.db, project_id).await? {
            Some(row) => GitlabIntegrationResponse {
                connected: true,
                host_url: Some(row.host_url),
                repo_owner: Some(row.repo_owner),
                repo_name: Some(row.repo_name),
                connected_at: Some(row.created_at.with_timezone(&chrono::Utc)),
                can_manage,
                instances,
                left_webhook,
            },
            None => GitlabIntegrationResponse {
                connected: false,
                host_url: None,
                repo_owner: None,
                repo_name: None,
                connected_at: None,
                can_manage,
                instances,
                left_webhook,
            },
        },
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/integration",
    tag = "GitLab",
    summary = "GitLab 連携解除",
    description = "連携行を先に消して必ず成功させる。GitLab の Webhook の削除はその後に bot で試みるだけで、\
                   失敗しても 200 を返す。`webhook_removed = false` なら、残った Webhook を連携の状態の \
                   `left_webhook` に載せる（解除できる人が GitLab の認可で消すか、GitLab のプロジェクトの設定から手で消す）",
    params(
        ("tenant_id" = Uuid, Path),
        ("project_id" = Uuid, Path),
    ),
    responses((status = 200, body = GitlabDisconnectResponse, description = "解除完了"), CrudErrors)
)]
pub async fn delete_gitlab_integration(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<GitlabDisconnectResponse>, AppError> {
    // 設定を外した後も解除できるようにする（Webhook の削除だけを省く）
    require_integration_manager(&state, &auth, tenant_id, project_id).await?;

    // DB を先に確定する。外部の HTTP はロックの中で呼ばない
    let row = service::gitlab::connection::disconnect(&state.db, project_id).await?;

    let webhook_removed = delete_project_webhook(&state, &row).await == WebhookCleanup::Removed;
    if !webhook_removed && let Some(gitlab) = state.settings.gitlab.as_ref() {
        // bot で消せなかった（bot が Developer の運用など）。解除した人の GitLab の認可で消せるよう、
        // 消す先を backend に覚える
        let hook = LeftHook {
            instance_url: row.host_url.clone(),
            repo_id: row.repo_id,
            webhook_id: row.webhook_id,
            repo_path: format!("{}/{}", row.repo_owner, row.repo_name),
            webhook_url: gitlab.webhook_url(row.id),
        };
        if let Err(error) =
            install_state::store_left_hook(&state.redis_client, project_id, &hook).await
        {
            // 解除は確定している。画面からは消せないので、GitLab の設定から手で消してもらう
            tracing::warn!(error = %error, "gitlab left hook note could not be stored");
        }
    }
    Ok(Json(GitlabDisconnectResponse { webhook_removed }))
}

/// 連携の解除・プロジェクトの削除の後に、GitLab の Webhook を消してみる
/// （削除前に読んだ連携行を渡す）。設定を外してあれば消せない。
pub(crate) async fn delete_project_webhook(
    state: &AppState,
    row: &integration::GitlabIntegration,
) -> WebhookCleanup {
    let Some(gitlab) = state.settings.gitlab.as_ref() else {
        return WebhookCleanup::Failed;
    };
    delete_webhook_best_effort(gitlab, &row.host_url, row.repo_id, row.webhook_id).await
}

/// 受け取りを断る応答。理由は呼び側へ細かく返さない。
pub enum WebhookError {
    /// 連携が無い・GitLab の連携でない
    NotFound,
    /// 署名のヘッダーが無い、署名か時刻が合わない
    Unauthorized,
    /// ヘッダーの値が空か大きさの上限を超える
    BadRequest,
    Internal(anyhow::Error),
}

impl IntoResponse for WebhookError {
    fn into_response(self) -> Response {
        match self {
            Self::NotFound => AppError::NotFound.into_response(),
            Self::BadRequest => AppError::BadRequest.into_response(),
            Self::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                Json(crate::error::ServerError {
                    message: "unauthorized".into(),
                }),
            )
                .into_response(),
            Self::Internal(error) => AppError::Internal(error).into_response(),
        }
    }
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/import",
    tag = "GitLab",
    summary = "GitLab Issue の取り込みを開始",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    responses(
        (status = 202, description = "取り込みジョブを登録しました"),
        (status = 409, description = "取り込みは既に実行中です", body = crate::error::ServerError),
        CrudErrors,
    )
)]
pub async fn import_gitlab_issues(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    state.settings.require_gitlab()?;
    require_integration_manager(&state, &auth, tenant_id, project_id).await?;

    integration::find_gitlab_for_project(&state.db, project_id)
        .await?
        .ok_or(AppError::NotFound)?;

    enqueue_import(&state, project_id).await
}

/// 署名を検めた本文を正規化する。改名・移動を見つけたら、連携の行を書き換えてから写す。
async fn ingest(
    state: &AppState,
    gitlab: &GitlabIntegrationSettings,
    row: &GitlabRow,
    body: &[u8],
) -> Result<Result<Vec<ForgeEvent>, Dropped>, WebhookError> {
    let value = match webhook_events::parse(body) {
        Ok(value) => value,
        Err(dropped) => return Ok(Err(dropped)),
    };
    // Issue 系など、project を持たない形もある。その場合も処理しない event は黙って捨てる
    let Some((project_id, path)) = webhook_events::project_of(&value) else {
        return Ok(Err(Dropped("project is missing")));
    };
    if project_id != row.repo_id {
        return Ok(Err(Dropped("project id does not match the integration")));
    }
    let repo = ForgeRepo {
        host: GITLAB_HOST.to_string(),
        host_url: row.host_url.clone(),
        repo_owner: row.repo_owner.clone(),
        repo_name: row.repo_name.clone(),
    };
    let events = match webhook_events::normalize(&repo, row.repo_id, &value) {
        Ok(events) if !events.is_empty() => events,
        other => return Ok(other),
    };

    // 改名・移動の event は project の Webhook に無いので、配信の path との差で気づく。
    // 本文の path は改名前の配信の再送でも届くので、そのまま信じず bot で引き直す
    let current = format!("{}/{}", row.repo_owner, row.repo_name);
    if path.eq_ignore_ascii_case(&current) {
        return Ok(Ok(events));
    }
    let Some((owner, name)) = current_names(gitlab, row).await else {
        return Ok(Ok(events));
    };
    if format!("{owner}/{name}").eq_ignore_ascii_case(&current) {
        return Ok(Ok(events));
    }
    integration::rename_gitlab(&state.db, row, &owner, &name)
        .await
        .map_err(|e| WebhookError::Internal(e.into()))?;
    let repo = ForgeRepo {
        repo_owner: owner,
        repo_name: name,
        ..repo
    };
    Ok(webhook_events::normalize(&repo, row.repo_id, &value))
}

/// bot が `GET /projects/:id` で引いた今の名前空間と名前。引けなければ `None`（行は変えない）。
async fn current_names(
    gitlab: &GitlabIntegrationSettings,
    row: &GitlabRow,
) -> Option<(String, String)> {
    let client = bot_client(gitlab, &row.host_url)
        .inspect_err(|error| tracing::warn!(error = %error, "build gitlab bot client failed"))
        .ok()?;
    projects::current_names(&client, row.repo_id, projects::RENAME_CONFIRM_TIMEOUT).await
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/webhook/{integration_id}",
    tag = "GitLab",
    summary = "GitLab Webhook 受信（連携ごとの URL）",
    description = "本文は raw のまま受け、署名（`webhook-signature`）と `webhook-timestamp` を、本文を読む前に検める。\
                   `X-Gitlab-Token` は見ない。本文は 2 MiB まで。受けた配信は `webhook-id` を鍵に待ち行列へ積み、\
                   同じ鍵の二度目は捨てる。取り込むのは push・MR・Issue で、他の event と型の外れる本文は 200 で捨てる",
    params(("integration_id" = Uuid, Path, description = "連携ID（Webhook の宛先に入っている）")),
    responses(
        (status = 200, description = "受信成功（重複も 200）"),
        (status = 400, description = "ヘッダーの値が空か大きすぎる"),
        (status = 401, description = "署名が無い・署名か時刻が合わない"),
        (status = 404, description = "連携が無い、または GitLab の連携でない"),
        (status = 413, description = "本文が大きすぎる"),
    )
)]
pub async fn gitlab_webhook(
    State(state): State<AppState>,
    Path(integration_id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, WebhookError> {
    let gitlab = state
        .settings
        .require_gitlab()
        .map_err(|_| WebhookError::NotFound)?;
    let Some(row) = integration::find_gitlab_by_id(&state.db, integration_id)
        .await
        .map_err(|e| WebhookError::Internal(e.into()))?
    else {
        return Err(WebhookError::NotFound);
    };

    // 検めの順: (1) ヘッダーの有無と大きさ (2) 時刻 (3) 署名 の後で、はじめて本文を JSON として読む
    let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let (Some(id), Some(timestamp), Some(signature)) = (
        header(WEBHOOK_ID_HEADER),
        header(WEBHOOK_TIMESTAMP_HEADER),
        header(WEBHOOK_SIGNATURE_HEADER),
    ) else {
        return Err(WebhookError::Unauthorized);
    };
    let delivery_headers =
        DeliveryHeaders::new(id, timestamp, signature).map_err(|_| WebhookError::BadRequest)?;
    if let Err(rejection) = delivery::verify_delivery(
        &gitlab.token_encryption_key,
        &row.webhook_secret_enc,
        &delivery_headers,
        &body,
        chrono::Utc::now().timestamp(),
    ) {
        tracing::warn!(%integration_id, reason = %rejection, "gitlab webhook rejected");
        return Err(match rejection {
            // 保存した token が読めないのは、こちらの設定の問題
            Rejection::Secret => WebhookError::Internal(anyhow::anyhow!(
                "stored gitlab signing token could not be read for integration {integration_id}"
            )),
            Rejection::Header | Rejection::Signature(_) => WebhookError::Unauthorized,
        });
    }

    // 処理しない配信と型の外れる配信も 200 で捨てる。4xx を返し続けると GitLab が Webhook を止める
    let events = match ingest(&state, gitlab, &row, &body).await? {
        Ok(events) if events.is_empty() => return Ok(StatusCode::OK),
        Ok(events) => events,
        Err(Dropped(reason)) => {
            tracing::info!(%integration_id, reason, "gitlab webhook dropped");
            return Ok(StatusCode::OK);
        }
    };

    let event = delivery::job_event(header(EVENT_HEADER));
    let jobs = events
        .into_iter()
        .map(|forge_event| GithubWebhookJob {
            integration_id: row.id,
            project_id: row.project_id,
            event: event.clone(),
            delivery_id: Some(id.to_owned()),
            // ホスト固有の本文はジョブ（apalis.jobs）に残さない
            payload: serde_json::Value::Null,
            forge_event: Some(forge_event),
            backfill_page: None,
        })
        .collect();
    // 重複は `webhook-id` を鍵に捨てる（再送。二度目も 200）
    github_webhook::enqueue_delivery(
        &state.pg_pool,
        GITLAB_HOST,
        &row.host_url,
        &format!("{}:{id}", row.id),
        jobs,
    )
    .await
    .map_err(WebhookError::Internal)?;
    Ok(StatusCode::OK)
}
