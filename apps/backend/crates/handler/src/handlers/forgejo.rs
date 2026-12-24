//! Forgejo 連携（docs/dev/features/tasks/9.github-app.md の Forgejo の節）。
//!
//! 接続は、利用者の OAuth2 の認可でリポジトリの admin を確かめ、利用者のトークンで hook を
//! 作る。同期・PR の取得はインスタンスの Bot のトークンで行う。連携行は
//! `service::forge::integration` の関数からだけ引き、必ず `host = 'forgejo'` で絞る。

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
use rand::Rng;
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
use common::settings::{ForgejoInstanceSettings, ForgejoSettings};
use forge_core::Repository;
use job::github_webhook::{self, GithubWebhookJob};
use payload::forgejo::*;
use service::forge::integration::{self, FORGEJO_HOST, Integration};
use service::forge::webhook_headers;
use service::forgejo::client::{
    ForgejoError, HookEvent, NewHook, bot_client, delete_webhook_best_effort, saved_user_token,
    user_client,
};
use service::forgejo::install_state::{self, ForgejoOAuthState, ForgejoSelectPayload};
use service::forgejo::webhook_events::{
    DELIVERY_HEADER, EVENT_HEADER, SIGNATURE_HEADER, verify_signature,
};
use service::forgejo::{repositories, webhook_events};

/// hook に登録する event。`pull_request` / `issues` を入れると、ラベル・担当・レビューなど
/// 全部のサブイベントが届くので、`*_only` と同期だけにする。
const HOOK_EVENTS: [&str; 6] = [
    HookEvent::PUSH,
    HookEvent::CREATE,
    HookEvent::DELETE,
    HookEvent::ISSUES_ONLY,
    HookEvent::PULL_REQUEST_ONLY,
    HookEvent::PULL_REQUEST_SYNC,
];

/// 選択トークンを載せるリクエストヘッダー。クエリに載せるとアクセスログに残る。
const SELECT_TOKEN_HEADER: &str = "X-Forgejo-Select-Token";

fn instance_not_allowed() -> AppError {
    AppError::BadRequestDetail("oauth-instance-not-allowed".into())
}

fn endpoints(instance: &ForgejoInstanceSettings) -> ProviderEndpoints {
    ProviderEndpoints {
        authorize_url: format!("{}/login/oauth/authorize", instance.url),
        token_url: format!("{}/login/oauth/access_token", instance.url),
        userinfo_url: format!("{}/api/v1/user", instance.url),
        scopes: vec![],
        use_oidc_id_token: false,
    }
}

fn callback_url(state: &AppState) -> String {
    format!("{}/v1/forgejo/callback", state.oauth_settings.app_base_url)
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/authorize",
    tag = "Forgejo",
    summary = "Forgejo の認可 URL 取得（連携するリポジトリの選択の開始）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ForgejoAuthorizeQuery,
    ),
    responses(
        (status = 200, body = ForgejoAuthorizeUrlResponse, description = "Forgejo の認可 URL"),
        CrudErrors,
    )
)]
pub async fn start_forgejo_authorize(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Query(query): Query<ForgejoAuthorizeQuery>,
) -> Result<Json<ForgejoAuthorizeUrlResponse>, AppError> {
    let forgejo = state.settings.require_forgejo()?;
    require_integration_manager(&state, &auth, tenant_id, project_id).await?;
    let instance = forgejo
        .instance(&query.instance_url)
        .ok_or_else(instance_not_allowed)?;

    let pkce = generate_pkce_pair();
    let state_token = install_state::new_state_token();
    install_state::store_state(
        &state.redis_client,
        &state_token,
        &ForgejoOAuthState {
            tenant_id,
            project_id,
            user_id: auth.user_id,
            instance_url: instance.url.clone(),
            code_verifier: pkce.code_verifier,
        },
    )
    .await
    .map_err(AppError::Internal)?;

    let url = build_authorize_url(
        &endpoints(instance),
        &instance.client_id,
        &callback_url(&state),
        &state_token,
        &pkce.code_challenge,
    );
    Ok(Json(ForgejoAuthorizeUrlResponse { url }))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/callback",
    tag = "Forgejo",
    summary = "Forgejo の認可コールバック",
    params(ForgejoCallbackQuery),
    responses(
        (status = 307, description = "設定画面へリダイレクト（選択トークンは URL フラグメント）"),
        (status = 400, description = "無効な state"),
        (status = 403, description = "利用者の不一致"),
    )
)]
pub async fn forgejo_callback(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<ForgejoCallbackQuery>,
) -> Result<Response, AppError> {
    let forgejo = state.settings.require_forgejo()?;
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
        &forgejo.frontend_base_url,
        payload.tenant_id,
        payload.project_id,
    )
    .await?;
    let (tenant_id, project_id) = (payload.tenant_id, payload.project_id);

    // 理由を付けていない失敗（Redis・DB の障害など）も、JSON ではなく設定画面へ戻す。
    // 障害を隠さないよう、ここで error として残す。
    match finish_callback(&state, forgejo, payload, &query, &redirect_to).await {
        Ok(response) => Ok(response),
        Err(e) => {
            tracing::error!(
                error = ?e,
                %tenant_id,
                %project_id,
                "forgejo callback: failed after the redirect target was resolved"
            );
            Ok(
                Redirect::temporary(&format!("{redirect_to}&forgejo_error=internal_error"))
                    .into_response(),
            )
        }
    }
}

/// 戻り先が決まった後の callback。`Err` は呼び出し側が `internal_error` で設定画面へ戻す。
async fn finish_callback(
    state: &AppState,
    forgejo: &ForgejoSettings,
    payload: ForgejoOAuthState,
    query: &ForgejoCallbackQuery,
    redirect_to: &str,
) -> Result<Response, AppError> {
    let fail = |reason: &str| -> Result<Response, AppError> {
        Ok(Redirect::temporary(&format!("{redirect_to}&forgejo_error={reason}")).into_response())
    };

    if query.error.is_some() {
        return fail("authorization_denied");
    }
    let Some(code) = query.code.as_deref() else {
        return fail("authorization_denied");
    };
    let Some(instance) = forgejo.instance(&payload.instance_url) else {
        // 運用者が許可の一覧から外した
        return fail("forgejo_unavailable");
    };
    let token = match exchange_code(
        service::forgejo::client::http(),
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
            tracing::warn!(error, instance_url = %instance.url, "forgejo token exchange failed");
            return fail("forgejo_unavailable");
        }
    };

    let select_token = install_state::new_state_token();
    install_state::store_select_token(
        &state.redis_client,
        &select_token,
        &ForgejoSelectPayload {
            tenant_id: payload.tenant_id,
            project_id: payload.project_id,
            user_id: payload.user_id,
            instance_url: instance.url.clone(),
            user_access_token_enc: encrypt_token(
                &forgejo.token_encryption_key,
                &token.access_token,
            )
            .map_err(AppError::Internal)?,
        },
    )
    .await
    .map_err(AppError::Internal)?;

    // クエリではなくフラグメントで渡す（frontend / CDN のアクセスログと Referer に残さない）
    Ok(
        Redirect::temporary(&format!("{redirect_to}#forgejo_select={select_token}"))
            .into_response(),
    )
}

/// 選択トークンを経路と本人に照らして確かめ、利用者のトークンを取り出す。
fn check_select_payload(
    forgejo: &ForgejoSettings,
    auth: &AuthUser,
    tenant_id: Uuid,
    project_id: Uuid,
    payload: Option<&ForgejoSelectPayload>,
) -> Result<String, AppError> {
    let payload = payload.ok_or(AppError::BadRequest)?;
    if payload.user_id != auth.user_id {
        return Err(AppError::Forbidden);
    }
    if payload.tenant_id != tenant_id || payload.project_id != project_id {
        return Err(AppError::BadRequest);
    }
    decrypt_token(
        &forgejo.token_encryption_key,
        &payload.user_access_token_enc,
    )
    .map_err(AppError::Internal)
}

fn forgejo_failure(error: ForgejoError) -> AppError {
    match error.status() {
        // 利用者のトークンが失効している。選び直してもらう
        Some(401) => AppError::BadRequest,
        _ => AppError::Internal(error.into()),
    }
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/repositories",
    tag = "Forgejo",
    summary = "選択トークンの利用者が admin のリポジトリ一覧",
    params(
        ("tenant_id" = Uuid, Path),
        ("project_id" = Uuid, Path),
        ("X-Forgejo-Select-Token" = String, Header),
    ),
    responses((status = 200, body = ForgejoRepositoriesResponse, description = "リポジトリ一覧"), CrudErrors)
)]
pub async fn list_forgejo_repositories(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Result<Json<ForgejoRepositoriesResponse>, AppError> {
    let forgejo = state.settings.require_forgejo()?;
    require_integration_manager(&state, &auth, tenant_id, project_id).await?;

    let select_token = token_from_headers(&headers, SELECT_TOKEN_HEADER)?;
    // 一覧は何度でも開けるようトークンを消費しない（確定は POST /connect）
    let stored = install_state::peek_select_token(&state.redis_client, select_token)
        .await
        .map_err(AppError::Internal)?;
    let user_token = check_select_payload(forgejo, &auth, tenant_id, project_id, stored.as_ref())?;
    let instance_url = stored.map(|p| p.instance_url).unwrap_or_default();
    let client = user_client(forgejo, &instance_url, &user_token).map_err(AppError::Internal)?;
    let repositories = repositories::list_admin_repositories(&client)
        .await
        .map_err(forgejo_failure)?;
    Ok(Json(ForgejoRepositoriesResponse {
        repositories: repositories
            .into_iter()
            .map(|repo| ForgejoRepositoryItem {
                owner: repo.owner.login,
                name: repo.name,
            })
            .collect(),
    }))
}

/// 32 バイトの乱数の hook の秘密鍵（16 進）。
fn new_webhook_secret() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/connect",
    tag = "Forgejo",
    summary = "選択したリポジトリを連携（Webhook の登録）",
    params(
        ("tenant_id" = Uuid, Path),
        ("project_id" = Uuid, Path),
    ),
    request_body = ForgejoConnectRequest,
    responses(
        (status = 204, description = "連携完了"),
        (status = 409, description = "別のホストと連携中（integration-already-connected）、Bot が書き込めない（forgejo-bot-access-missing）", body = crate::error::ServerError),
        CrudErrors,
    )
)]
pub async fn connect_forgejo_repository(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<ForgejoConnectRequest>,
) -> Result<StatusCode, AppError> {
    let forgejo = state.settings.require_forgejo()?;
    require_integration_manager(&state, &auth, tenant_id, project_id).await?;

    // ここまでの拒否ではトークンを消費しない（選び直せる）
    let stored = install_state::peek_select_token(&state.redis_client, &body.select_token)
        .await
        .map_err(AppError::Internal)?;
    let user_token = check_select_payload(forgejo, &auth, tenant_id, project_id, stored.as_ref())?;
    let host_url = stored.map(|p| p.instance_url).unwrap_or_default();

    // (1) hook を作る前に、GitHub・GitLab と連携中でないことを確かめる（ロック無し）
    if let Some(Integration::Github(_) | Integration::Gitlab(_)) =
        integration::find_for_project(&state.db, project_id).await?
    {
        return Err(integration_already_connected());
    }

    let target = Repository::new(&body.repo_owner, &body.repo_name);
    let user = user_client(forgejo, &host_url, &user_token).map_err(AppError::Internal)?;
    let Some(info) = repositories::verify_user_repo_admin(&user, &target)
        .await
        .map_err(forgejo_failure)?
    else {
        return Err(AppError::ForbiddenDetail(
            "forgejo-repo-admin-required".into(),
        ));
    };
    // 正しい大文字小文字の名前で以後を扱う
    let target = Repository::new(&info.owner.login, &info.name);
    let bot = bot_client(forgejo, &host_url).map_err(AppError::Internal)?;
    if !repositories::verify_bot_repo_access(&bot, &target)
        .await
        .map_err(|e| AppError::Internal(e.into()))?
    {
        return Err(AppError::ConflictDetail(
            "forgejo-bot-access-missing".into(),
        ));
    }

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
            tracing::warn!(error = %error, "restore forgejo select token failed");
        }
    };

    // 解除やプロセスの停止で残った hook を片付ける。失敗しても接続は止めない
    match integration::forgejo_webhook_ids(&state.db, &host_url, info.id).await {
        Ok(known) => {
            if let Err(error) = repositories::sweep_stale_webhooks(
                &user,
                &target,
                &forgejo.webhook_url,
                &known,
                chrono::Utc::now(),
            )
            .await
            {
                tracing::warn!(error = %error, "sweep stale forgejo hooks failed");
            }
        }
        Err(error) => tracing::warn!(error = %error, "read forgejo hook ids failed"),
    }

    let secret = new_webhook_secret();
    let secret_enc = match encrypt_token(&forgejo.token_encryption_key, &secret) {
        Ok(enc) => enc,
        Err(error) => {
            restore().await;
            return Err(AppError::Internal(error));
        }
    };
    let hook = match user
        .create_hook(
            &target,
            &NewHook {
                url: forgejo.webhook_url.clone(),
                secret,
                events: HOOK_EVENTS.to_vec(),
            },
        )
        .await
    {
        Ok(hook) => hook,
        Err(error) => {
            restore().await;
            return Err(forgejo_failure(error));
        }
    };

    // (2) プロジェクトの行をロックして読み直し、旧い Forgejo の行を消してから新しい世代で入れる
    let committed = service::forgejo::connection::replace(
        &state.db,
        project_id,
        &host_url,
        &target.owner,
        &target.name,
        info.id,
        hook.id,
        secret_enc,
        auth.user_id,
    )
    .await;

    match committed {
        Ok(previous) => {
            // 同じリポジトリへの繋ぎ直しでも、旧い hook は新しい hook と別物なので消す。
            // 利用者のトークンは発行したインスタンスへだけ送る
            if let Some(row) = previous {
                let token = (row.host_url == host_url).then_some(user_token.as_str());
                delete_webhook_best_effort(
                    forgejo,
                    token,
                    &row.host_url,
                    &Repository::new(&row.repo_owner, &row.repo_name),
                    row.webhook_id,
                )
                .await;
            }
            Ok(StatusCode::NO_CONTENT)
        }
        Err(error) => {
            // 作った hook を消し、選び直せるようにトークンを戻す。消せなくても秘密鍵が
            // どこにも無いので配信は 403 になり、次の接続の掃除で消える
            if let Err(delete_error) = user.delete_hook(&target, hook.id).await {
                tracing::warn!(error = %delete_error, webhook_id = hook.id, "compensating forgejo hook delete failed");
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
    tag = "Forgejo",
    summary = "Forgejo 連携状態取得",
    params(
        ("tenant_id" = Uuid, Path),
        ("project_id" = Uuid, Path),
    ),
    responses(
        (status = 200, body = ForgejoIntegrationResponse, description = "Forgejo 連携の状態"),
        CrudErrors,
    )
)]
pub async fn get_forgejo_integration(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<ForgejoIntegrationResponse>, AppError> {
    // Forgejo を設定していない環境では 404（画面はカードを出さない）
    let forgejo = state.settings.require_forgejo()?;
    auth.require_session()?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let can_manage =
        match require_project_admin(&state.db, tenant_id, project_id, auth.user_id).await {
            Ok(()) => true,
            Err(AppError::Forbidden) => false,
            Err(error) => return Err(error),
        };
    let instances = forgejo.instances.iter().map(|i| i.url.clone()).collect();

    // GitHub と連携しているプロジェクトは「未連携」として答える
    Ok(Json(
        match integration::find_forgejo_for_project(&state.db, project_id).await? {
            Some(row) => ForgejoIntegrationResponse {
                connected: true,
                host_url: Some(row.host_url),
                repo_owner: Some(row.repo_owner),
                repo_name: Some(row.repo_name),
                connected_at: Some(row.created_at.with_timezone(&chrono::Utc)),
                can_manage,
                instances,
            },
            None => ForgejoIntegrationResponse {
                connected: false,
                host_url: None,
                repo_owner: None,
                repo_name: None,
                connected_at: None,
                can_manage,
                instances,
            },
        },
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/integration",
    tag = "Forgejo",
    summary = "Forgejo 連携解除",
    description = "連携行を先に消して必ず成功させる。Forgejo の hook の削除はその後に試みるだけで、\
                   失敗しても 204 を返す（残った hook は次の接続で掃除する）",
    params(
        ("tenant_id" = Uuid, Path),
        ("project_id" = Uuid, Path),
    ),
    responses((status = 204, description = "解除完了"), CrudErrors)
)]
pub async fn delete_forgejo_integration(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    // 設定を外した後も解除できるようにする（hook の削除だけを省く）
    require_integration_manager(&state, &auth, tenant_id, project_id).await?;

    let import_lock_token =
        match service::github::get_import_slot_token(&state.redis_client, project_id).await {
            Ok(token) => token,
            Err(e) => {
                tracing::warn!(error = %e, %project_id, "read import lock failed");
                None
            }
        };

    // DB を先に確定する。外部の HTTP はロックの中で呼ばない
    let row = service::forgejo::connection::disconnect(&state.db, project_id).await?;

    delete_project_webhook(&state, auth.user_id, &row).await;

    if let Some(import_lock_token) = import_lock_token
        && let Err(e) = service::github::release_import_slot(
            &state.redis_client,
            project_id,
            &import_lock_token,
        )
        .await
    {
        tracing::warn!(error = %e, %project_id, "release import lock on disconnect failed");
    }

    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/import",
    tag = "Forgejo",
    summary = "Forgejo Issue の取り込みを開始",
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
pub async fn import_forgejo_issues(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    state.settings.require_forgejo()?;
    require_integration_manager(&state, &auth, tenant_id, project_id).await?;

    integration::find_forgejo_for_project(&state.db, project_id)
        .await?
        .ok_or(AppError::NotFound)?;

    enqueue_import(&state, project_id).await
}

/// プロジェクトの削除の後に、Forgejo の hook を消してみる（削除前に読んだ連携行を渡す）。
pub(crate) async fn delete_project_webhook(
    state: &AppState,
    user_id: Uuid,
    row: &integration::ForgejoIntegration,
) {
    let Some(forgejo) = state.settings.forgejo.as_ref() else {
        return;
    };
    let user_token = saved_user_token(&state.db, &state.oauth_settings, &row.host_url, user_id)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(error = %error, "read saved forgejo token failed; trying the bot");
            None
        });
    delete_webhook_best_effort(
        forgejo,
        user_token.as_deref(),
        &row.host_url,
        &Repository::new(&row.repo_owner, &row.repo_name),
        row.webhook_id,
    )
    .await;
}

/// 本文の名前で引いたリポジトリが配信と同じ `repo_id` なら、その今の owner / name を返す。
///
/// 旧名は 404 かリダイレクトになり（クライアントはリダイレクトを追わない）、失敗は `None`。
async fn current_repository_names(
    forgejo: &ForgejoSettings,
    host_url: &str,
    repo_id: i64,
    owner: &str,
    name: &str,
) -> Option<(String, String)> {
    let bot = bot_client(forgejo, host_url)
        .inspect_err(|error| tracing::warn!(error = %error, "build forgejo bot client failed"))
        .ok()?;
    match bot.repository(&Repository::new(owner, name)).await {
        Ok(info) if info.id == repo_id => Some((info.owner.login, info.name)),
        Ok(_) => None,
        Err(error) => {
            tracing::info!(error = %error, owner, name, "forgejo repository rename not confirmed");
            None
        }
    }
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/webhook",
    tag = "Forgejo",
    summary = "Forgejo Webhook 受信",
    description = "`X-Forgejo-Signature` が一致した連携だけにジョブを積む。処理しない event・action は 200 で捨てる",
    responses(
        (status = 200, description = "受信成功"),
        (status = 400, description = "配信 ID のヘッダーか本文が不正"),
        (status = 403, description = "署名不一致・該当する連携なし"),
        (status = 413, description = "本文が大きすぎる"),
    )
)]
pub async fn forgejo_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, AppError> {
    let forgejo = state.settings.require_forgejo()?;
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let signature = header(SIGNATURE_HEADER).ok_or(AppError::Forbidden)?;
    let repository = webhook_events::repository_ref(&body).ok_or(AppError::BadRequest)?;
    let host_url =
        webhook_events::host_url_for(forgejo, &repository.html_url).ok_or(AppError::Forbidden)?;

    // 秘密鍵は連携（hook）ごと。署名が一致した行だけを対象にする
    let matched: Vec<_> = integration::find_forgejo_by_repo_id(&state.db, host_url, repository.id)
        .await?
        .into_iter()
        .filter(|row| {
            decrypt_token(&forgejo.token_encryption_key, &row.webhook_secret_enc)
                .is_ok_and(|secret| verify_signature(secret.as_bytes(), signature, &body))
        })
        .collect();
    if matched.is_empty() {
        return Err(AppError::Forbidden);
    }

    let raw_header = |name: &str| headers.get(name).map(|v| v.as_bytes());
    let delivery_id = webhook_headers::delivery_id(raw_header(DELIVERY_HEADER))
        .map_err(|_| AppError::BadRequest)?
        .map(str::to_owned);
    let event = webhook_headers::event_name(raw_header(EVENT_HEADER)).to_string();
    let Some(forge_event) =
        webhook_events::normalize(host_url, &event, &body).map_err(|_| AppError::BadRequest)?
    else {
        return Ok(StatusCode::OK);
    };

    // 改名・移管で owner / name が変わっていたら行に書き戻す（repo_id は変わらない）。
    // 本文の名前は改名前の配信の再送でも届くので、そのまま信じず Bot で今の名前を取り直す
    if let Some((owner, name)) = webhook_events::repository_names(&body)
        && matched
            .iter()
            .any(|row| row.repo_owner != owner || row.repo_name != name)
        && let Some((owner, name)) =
            current_repository_names(forgejo, host_url, repository.id, &owner, &name).await
    {
        for row in matched
            .iter()
            .filter(|row| row.repo_owner != owner || row.repo_name != name)
        {
            integration::rename_forgejo(&state.db, row, &owner, &name).await?;
        }
    }

    for row in matched {
        let job = GithubWebhookJob {
            integration_id: row.id,
            project_id: row.project_id,
            event: event.clone(),
            delivery_id: delivery_id.clone(),
            payload: serde_json::Value::Null,
            forge_event: Some(forge_event.clone()),
            backfill_page: None,
        };
        match delivery_id.as_deref() {
            // 同じリポジトリを複数のプロジェクトが別の hook で連携していても互いの配信を潰さない
            Some(delivery_id) => {
                github_webhook::enqueue_delivery(
                    &state.pg_pool,
                    FORGEJO_HOST,
                    host_url,
                    &format!("{}:{delivery_id}", row.id),
                    vec![job],
                )
                .await
                .map_err(AppError::Internal)?;
            }
            None => github_webhook::enqueue(&state.github_webhook_storage, job)
                .await
                .map_err(AppError::Internal)?,
        }
    }
    Ok(StatusCode::OK)
}
