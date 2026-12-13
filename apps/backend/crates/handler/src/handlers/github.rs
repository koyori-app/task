use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use hmac::{Hmac, KeyInit, Mac};
use sea_orm::prelude::Uuid;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, TransactionTrait};
use sha2::Sha256;
use std::collections::HashSet;
use subtle::ConstantTimeEq;

use crate::AppState;
use crate::error::{AppError, ServerError};
use crate::extractors::{AuthUser, has_tenant_access};
use crate::handlers::project_members::{
    ProjectAdminGround, project_admin_ground, require_project_admin,
};
use crate::openapi::CrudErrors;
use crate::settings::GithubAppSettings;
use entity::{forge_integrations, github_issue_links, projects, tenants};
use job::github_issue_sync::{self, GithubIssueSyncJob};
use job::github_webhook::{self, GithubWebhookJob};
use payload::github::*;
use service::forge::integration::{self, Integration};
use service::github::{
    github_app,
    install_state::{
        self, AuthorizedInstallation, AuthorizedInstallationsPayload, GithubOAuthStateKind,
        GithubOAuthStatePayload, RepoSelectPayload, SelectBasis, TTL_SECS,
    },
    repositories::{contains_repository, select_primary_repository},
    user_installations::{
        covers_all_repositories, installation_repository_count, is_incomplete_listing,
        list_user_installation_repositories,
    },
    webhook_events,
};

type HmacSha256 = Hmac<Sha256>;

/// 連携を変えられる人が、連携先を何を根拠に選べるか。
///
/// インストールからは GitHub 側の組織のリポジトリがまとめて見える。それをどれでも連携先に
/// 選ばせてよいかは、連携を変えてよいかとは別の問いで、プロジェクト `Admin` の ACE は
/// GitHub 側の組織について何も言っていない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IntegrationAccess {
    /// オーナー、またはそのプロジェクトに入れるテナント `Admin`。テナントが使っている
    /// インストールを、テナントの信頼で任せられる。
    TenantTrusted,
    /// プロジェクト `Admin` の ACE だけで通る人。連携先は GitHub の確認
    /// （インストールが見える全リポジトリの admin）でしか選べない。
    ProjectAdmin,
}

/// 入口と、再利用の根拠にする連携行の両方が通る唯一の判定。
///
/// 所属・2FA・プロジェクトへ入れることは `has_tenant_access` が見る。連携を変えられなければ 403。
async fn integration_access(
    state: &AppState,
    user_id: Uuid,
    tenant_id: Uuid,
    project_id: Uuid,
) -> Result<IntegrationAccess, AppError> {
    has_tenant_access(state, user_id, tenant_id, Some(project_id)).await?;
    match project_admin_ground(&state.db, tenant_id, project_id, user_id).await? {
        Some(ProjectAdminGround::TenantOwner | ProjectAdminGround::TenantAdmin) => {
            Ok(IntegrationAccess::TenantTrusted)
        }
        Some(ProjectAdminGround::ProjectAce) => Ok(IntegrationAccess::ProjectAdmin),
        None => Err(AppError::Forbidden),
    }
}

/// 連携を変えられる人: オーナー、プロジェクト Admin、そのプロジェクトに入れるテナント Admin
/// （Webhook 管理と同じ式。docs/dev/design/tenant-project-authz.md）。セッション専用。
///
/// 戻り値は、その人が連携先を選べる根拠。連携先を選ばない口は捨ててよい。
pub(crate) async fn require_integration_manager(
    state: &AppState,
    auth: &AuthUser,
    tenant_id: Uuid,
    project_id: Uuid,
) -> Result<IntegrationAccess, AppError> {
    auth.require_session()?;
    integration_access(state, auth.user_id, tenant_id, project_id).await
}

/// `project_ids` のうち、本人がオーナーか入れるテナント `Admin` であるプロジェクト。
/// テナントの信頼で再利用するときの、根拠にしてよい連携行を絞るのに使う。
///
/// プロジェクト `Admin` の ACE だけのプロジェクトは数えない。数えると、ACE を持つだけの人
/// （テナントを外れたあとも残る個人プロジェクトの持ち主を含む）が、そのインストールが見える
/// 全リポジトリを連携先に選べてしまう。
async fn tenant_trusted_project_ids(
    state: &AppState,
    tenant_id: Uuid,
    user_id: Uuid,
    project_ids: Vec<Uuid>,
) -> Result<HashSet<Uuid>, AppError> {
    let candidates: HashSet<Uuid> = project_ids.into_iter().collect();
    let mut trusted = HashSet::with_capacity(candidates.len());
    for project_id in candidates {
        match integration_access(state, user_id, tenant_id, project_id).await {
            Ok(IntegrationAccess::TenantTrusted) => {
                trusted.insert(project_id);
            }
            Ok(IntegrationAccess::ProjectAdmin)
            | Err(AppError::Forbidden | AppError::ForbiddenDetail(_)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(trusted)
}

/// `kind = Authorize` の state を保存し、そのトークンを返す。
///
/// インストール画面を通らないので、束縛する installation はここでは決めない。
/// 候補は callback が GitHub に問い合わせて決める。
async fn store_authorize_state(
    state: &AppState,
    auth: &AuthUser,
    tenant_id: Uuid,
    project_id: Uuid,
) -> Result<String, AppError> {
    let state_token = install_state::new_state_token();
    install_state::store_state(
        &state.redis_client,
        &state_token,
        &GithubOAuthStatePayload {
            tenant_id,
            project_id,
            user_id: auth.user_id,
            kind: GithubOAuthStateKind::Authorize,
            installation_id: None,
        },
    )
    .await
    .map_err(AppError::Internal)?;
    Ok(state_token)
}

fn install_redirect_url(github: &GithubAppSettings, state: &str) -> String {
    format!(
        "https://github.com/apps/{}/installations/new?state={}",
        github.github_app_name, state
    )
}

/// GitHub のユーザー認可の URL。インストール画面を通らずに利用者を確かめる。
///
/// `redirect_uri` は付けない。GitHub は App に登録した Callback URL の 1 件目
/// （`/v1/github/callback`）へ戻す。
fn authorize_redirect_url(github: &GithubAppSettings, state: &str) -> String {
    format!(
        "https://github.com/login/oauth/authorize?client_id={}&state={}",
        github.github_app_client_id, state
    )
}

/// インストール完了後に戻す frontend の設定ページ URL。
/// frontend のルートは display_id / プロジェクトキー基準（`/{display_id}/projects/{key}/settings`）
/// のため、UUID から引き直して組み立てる（UUID 直書きの旧 URL は実在せず 404 になっていた）。
pub(crate) async fn settings_redirect_url(
    db: &sea_orm::DatabaseConnection,
    frontend_base_url: &str,
    tenant_id: Uuid,
    project_id: Uuid,
) -> Result<String, AppError> {
    let tenant = tenants::Entity::find_by_id(tenant_id)
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    let project = projects::Entity::find_by_id(project_id)
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    let base = frontend_base_url.trim_end_matches('/');
    Ok(format!(
        "{base}/{}/projects/{}/settings?section=integrations",
        tenant.display_id, project.key
    ))
}

/// callback の失敗を、設定画面へ理由付きで戻すリダイレクトにする。
///
/// callback は GitHub からの着地点なので、素のエラーを返すとユーザーは何も分からない
/// GitHub のページに取り残される。理由コードは frontend が文言に落とす。
///
/// 呼び出し側がそのまま `return` できるよう、ハンドラーの戻り値の形で返す。
fn callback_error_redirect(redirect_to: &str, reason: &str) -> Result<Response, AppError> {
    Ok(Redirect::temporary(&format!("{redirect_to}&github_error={reason}")).into_response())
}

/// GitHub Webhook 署名検証（HMAC-SHA256, ConstantTimeEq）。
pub fn verify_webhook_signature(secret: &str, signature_header: &str, body: &[u8]) -> bool {
    let Some(hex_digest) = signature_header.strip_prefix("sha256=") else {
        return false;
    };
    let Ok(expected) = hex::decode(hex_digest) else {
        return false;
    };
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC can take key of any size");
    mac.update(body);
    let computed = mac.finalize().into_bytes();
    expected.ct_eq(computed.as_slice()).into()
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/install",
    tag = "GitHub",
    summary = "GitHub App インストール URL 取得",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    responses(
        (status = 200, body = GithubInstallUrlResponse, description = "GitHub インストール URL"),
        CrudErrors,
    )
)]
pub async fn start_github_install(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<GithubInstallUrlResponse>, AppError> {
    let github = state.settings.require_github_app()?;
    require_integration_manager(&state, &auth, tenant_id, project_id).await?;

    let existing_installation_id = integration::find_github_for_project(&state.db, project_id)
        .await?
        .map(|row| row.installation_id);

    let state_token = install_state::new_state_token();
    install_state::store_state(
        &state.redis_client,
        &state_token,
        &GithubOAuthStatePayload {
            tenant_id,
            project_id,
            user_id: auth.user_id,
            kind: GithubOAuthStateKind::Install,
            installation_id: existing_installation_id,
        },
    )
    .await
    .map_err(AppError::Internal)?;

    let url = install_redirect_url(github, &state_token);
    Ok(Json(GithubInstallUrlResponse { url }))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/authorize",
    tag = "GitHub",
    summary = "GitHub のユーザー認可 URL 取得（インストール済みのアカウント・組織の確認）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    responses(
        (status = 200, body = GithubInstallUrlResponse, description = "GitHub のユーザー認可 URL"),
        CrudErrors,
    )
)]
pub async fn start_github_authorize(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<GithubInstallUrlResponse>, AppError> {
    let github = state.settings.require_github_app()?;
    require_integration_manager(&state, &auth, tenant_id, project_id).await?;

    let state_token = store_authorize_state(&state, &auth, tenant_id, project_id).await?;
    let url = authorize_redirect_url(github, &state_token);
    Ok(Json(GithubInstallUrlResponse { url }))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/callback",
    tag = "GitHub",
    summary = "GitHub App インストールコールバック",
    params(GithubCallbackQuery),
    responses(
        (status = 302, description = "設定画面へリダイレクト"),
        (status = 400, description = "無効な state / setup_action=request"),
        (status = 403, description = "ユーザー不一致"),
    )
)]
pub async fn github_callback(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<GithubCallbackQuery>,
) -> Result<Response, AppError> {
    let github = state.settings.require_github_app()?;

    // TODO(調査用ログ): 連携が無言で失敗する原因の切り分けが済んだら削除する
    tracing::info!(
        installation_id = ?query.installation_id,
        setup_action = ?query.setup_action,
        has_code = query.code.is_some(),
        state_len = query.state.len(),
        "github callback: entered"
    );

    if let Err(e) = auth.require_session() {
        tracing::warn!("github callback: no session cookie on the callback request");
        return Err(e);
    }

    // setup_action=request はオーナーへの承認リクエスト段階。インストール未完了なので拒否。
    if query.setup_action.as_deref() == Some("request") {
        tracing::info!(
            installation_id = ?query.installation_id,
            "github callback: setup_action=request, installation pending owner approval"
        );
        return Err(AppError::BadRequest);
    }

    let Some(payload) = install_state::consume_state(&state.redis_client, &query.state)
        .await
        .map_err(AppError::Internal)?
    else {
        tracing::warn!(
            installation_id = ?query.installation_id,
            state_len = query.state.len(),
            "github callback: state not found in redis (expired, already consumed, or never stored)"
        );
        return Err(AppError::BadRequest);
    };

    if payload.user_id != auth.user_id {
        tracing::warn!(
            state_user_id = %payload.user_id,
            session_user_id = %auth.user_id,
            "github callback: user mismatch between install and callback"
        );
        return Err(AppError::Forbidden);
    }

    // TODO(調査用ログ): 上と同じタイミングで削除する
    tracing::info!(
        tenant_id = %payload.tenant_id,
        project_id = %payload.project_id,
        bound_installation_id = ?payload.installation_id,
        "github callback: state consumed"
    );

    // install の時点で通っていても、ここで見直す（その後にロールを外された人を通さない）。
    // 連携先を選ぶ根拠も、install の時点ではなく今の状態で決める。
    let access =
        match require_integration_manager(&state, &auth, payload.tenant_id, payload.project_id)
            .await
        {
            Ok(access) => access,
            Err(e) => {
                tracing::warn!(
                    tenant_id = %payload.tenant_id,
                    project_id = %payload.project_id,
                    "github callback: not allowed to manage the integration"
                );
                return Err(e);
            }
        };

    let app = github_app(&state.http_client, github);
    // GitHub からの着地点なので、以降の失敗は素のエラーではなく設定画面へ理由付きで戻す。
    let redirect_to = match settings_redirect_url(
        &state.db,
        &github.github_app_frontend_base_url,
        payload.tenant_id,
        payload.project_id,
    )
    .await
    {
        Ok(url) => url,
        Err(e) => {
            tracing::warn!(
                tenant_id = %payload.tenant_id,
                project_id = %payload.project_id,
                "github callback: failed to build the settings redirect url"
            );
            return Err(e);
        }
    };
    // TODO(調査用ログ): 切り分けが済んだら削除する
    tracing::info!(redirect_to = %redirect_to, "github callback: redirect target resolved");

    // 経路はクエリの形（installation_id の有無）ではなく、state の種別で決める。
    // クエリは利用者が書き換えられるので、それで経路を選ばせない。
    let installation_id = match payload.kind {
        GithubOAuthStateKind::Authorize => {
            return authorize_callback(&state, github, &auth, &payload, &query, &redirect_to).await;
        }
        GithubOAuthStateKind::Install => {
            // プロジェクト Admin の ACE だけで通る人は、インストール画面から戻っても
            // クエリの installation_id と code を読まない。以降の経路は「束縛済み」「選択待ちの
            // 控え」「同じテナントが使用中」で所有者確認を省き、通ればインストールが見える
            // 全リポジトリを任せる。それはテナントの信頼がある人にだけ許す。
            // 全リポジトリの admin であることを確かめるユーザー認可の経路へ回す。
            if access == IntegrationAccess::ProjectAdmin {
                tracing::info!(
                    "github callback: project admin without tenant trust; redirecting to user authorization"
                );
                return redirect_to_github_authorize(
                    &state,
                    github,
                    &auth,
                    payload.tenant_id,
                    payload.project_id,
                )
                .await;
            }
            let Some(installation_id) = query.installation_id else {
                tracing::warn!("github callback: install state without installation_id");
                return Err(AppError::BadRequest);
            };
            installation_id
        }
    };

    // 新規インストールは state の TTL 内に作成されたものだけ受け付ける（古い
    // installation_id を差し込む攻撃を防ぐ）。再連携時は state に束縛済みの ID と照合する。
    //
    // リポジトリ選択を放棄したインストールは、DB に行が無いまま古くなるため鮮度チェックに
    // 落ちる。そのプロジェクトの選択待ちとして控えてある ID と一致する場合だけ、束縛済みと
    // 同じ扱いにして通す。一致しなければ通常の新規インストール判定に戻すので、別の
    // インストールへ乗り換える動線を塞がない。
    let expected_installation_id = match payload.installation_id {
        Some(bound) => Some(bound),
        None => {
            let pending =
                install_state::peek_pending_installation(&state.redis_client, payload.project_id)
                    .await
                    .map_err(AppError::Internal)?
                    .filter(|pending| *pending == installation_id);
            match pending {
                Some(id) => Some(id),
                // 同じテナントの別プロジェクトが既に使っているインストールなら、そのテナントが
                // 正規に入れたものだと分かっている。1 インストールに複数リポジトリが見える
                // 構成では「同じ org の別リポジトリを別プロジェクトへ」が普通に起きるので、
                // 鮮度チェックだけで弾くと 10 分を過ぎた時点で連携できなくなる。
                // 数えるのは、本人がオーナーか入れるテナント Admin であるプロジェクトのものだけ。
                // それ以外のプロジェクトが使っているインストールは、新規と同じ確認（鮮度と code）へ回す。
                None if installation_used_in_tenant(
                    &state,
                    payload.tenant_id,
                    auth.user_id,
                    installation_id,
                )
                .await? =>
                {
                    Some(installation_id)
                }
                None => None,
            }
        }
    };

    // TODO(調査用ログ): 切り分けが済んだら削除する
    tracing::info!(
        expected_installation_id = ?expected_installation_id,
        query_installation_id = installation_id,
        "github callback: installation binding resolved"
    );

    // 所有者確認。新規に束縛するときだけ行う。
    //
    // installation_id はクエリで差し込めるので、これが無いと「他人が入れた
    // インストール」をそのまま自分のプロジェクトへ紐付けられる。インストール時の
    // ユーザー認可で GitHub が付ける code を交換し、そのユーザーが見えるインストールに
    // 当該 ID が含まれることを GitHub 自身に答えさせる。User インストールでも
    // Organization インストールでも同じ経路で確かめられる。
    //
    // 束縛先が既に決まっている（expected_installation_id が Some）ときは省く。
    // その束縛に入るのは「state に載せた連携済みの ID」「このプロジェクトの選択待ちの
    // 控え」「同じテナントが使用中のインストール（本人がオーナーか入れるテナント Admin で
    // あるプロジェクトのもの）」のいずれか。この所有者確認の導入後に
    // 作られた束縛なら、どれも確認済みの callback からしか生まれない。導入前からある
    // 連携行（forge_integrations）は鮮度チェックだけで作られており、この不変条件の対象外。
    // ここで code を要求すると、リポジトリを足して戻る・選び直すといった復旧の動線が、
    // GitHub が code を付け直すかどうかに左右される。
    if expected_installation_id.is_none() {
        let Some(code) = query.code.as_deref() else {
            tracing::warn!(
                installation_id,
                "github callback: no authorization code; enable user authorization on the app"
            );
            return callback_error_redirect(&redirect_to, "installation_authorization_required");
        };
        match app.verify_installation_access(code, installation_id).await {
            Ok(true) => {}
            Ok(false) => {
                tracing::warn!(
                    installation_id,
                    "github callback: installation does not belong to the authenticated user"
                );
                return callback_error_redirect(&redirect_to, "installation_forbidden");
            }
            // 拒否ではなく GitHub 側の不調。アンインストールを促さないよう理由を分ける。
            Err(e) => {
                tracing::warn!(error = %e, "github callback: installation ownership check failed");
                return callback_error_redirect(&redirect_to, "github_unavailable");
            }
        }
    }

    let installation = match app
        .verify_installation(
            installation_id,
            expected_installation_id,
            chrono::Duration::seconds(TTL_SECS as i64),
        )
        .await
    {
        Ok(installation) => installation,
        Err(e) => {
            tracing::warn!(error = %e, "github callback installation verification failed");
            // GitHub からの着地点なので、素のエラーではなく設定画面へ理由付きで戻す。
            // 選択を放棄したまま控えが切れたインストールもここに来る（対処は入れ直し）。
            // 一時障害でアンインストールを促さないよう、拒否と不調は分ける。
            // GitHub 側から消えている場合はアンインストールする対象が無いので、
            // 入れ直しを促す拒否ともさらに分ける。
            let reason = if is_installation_gone(&e) {
                "installation_gone"
            } else if is_installation_rejected(&e) {
                "installation_rejected"
            } else {
                "github_unavailable"
            };
            return callback_error_redirect(&redirect_to, reason);
        }
    };

    // 検証は通っているので、ここで落ちても戻れるように控えておく
    // （控えが無いと、鮮度が切れたあと入れ直すまで連携できなくなる）。
    let unavailable = async |e: anyhow::Error| -> Result<Response, AppError> {
        tracing::warn!(error = %e, "github callback: github api unavailable");
        install_state::store_pending_installation(
            &state.redis_client,
            payload.project_id,
            installation_id,
        )
        .await
        .map_err(AppError::Internal)?;
        callback_error_redirect(&redirect_to, "github_unavailable")
    };
    let access = match app.installation_access_token(installation.id).await {
        Ok(access) => access,
        Err(e) => return unavailable(e).await,
    };
    let repositories = match app.list_repositories(&access.token).await {
        Ok(repositories) => repositories,
        Err(e) => return unavailable(e).await,
    };

    // TODO(調査用ログ): 切り分けが済んだら削除する
    tracing::info!(
        repository_count = repositories.len(),
        auto_selected = ?select_primary_repository(&repositories).map(|r| format!("{}/{}", r.owner, r.name)),
        "github callback: repositories listed"
    );

    // 0 件は連携先を選びようがない（GitHub 側でリポジトリ選択を外した状態）。
    // GitHub からの着地点なので、素のエラーではなく設定画面へ理由付きで戻す。
    if repositories.is_empty() {
        // リポジトリを足して戻ってきたとき、鮮度チェックで弾かれないよう控えておく。
        install_state::store_pending_installation(
            &state.redis_client,
            payload.project_id,
            installation_id,
        )
        .await
        .map_err(AppError::Internal)?;
        tracing::warn!(
            installation_id,
            "github callback: installation has no accessible repositories"
        );
        return callback_error_redirect(&redirect_to, "no_repositories");
    }

    // 複数見えるときは連携せず、選択トークンを発行して設定ページへ戻す。
    // installation_id はトークン側（Redis）に束縛し、リクエストでは受け取らない。
    let Some(repo) = select_primary_repository(&repositories) else {
        let select_token = install_state::new_state_token();
        install_state::store_select_token(
            &state.redis_client,
            &select_token,
            &RepoSelectPayload {
                tenant_id: payload.tenant_id,
                project_id: payload.project_id,
                user_id: auth.user_id,
                installation_id,
                // ここへ来るのはオーナーか入れるテナント Admin だけ。
                basis: SelectBasis::TenantTrust,
            },
        )
        .await
        .map_err(AppError::Internal)?;
        install_state::store_pending_installation(
            &state.redis_client,
            payload.project_id,
            installation_id,
        )
        .await
        .map_err(AppError::Internal)?;
        // TODO(調査用ログ): 切り分けが済んだら削除する
        tracing::info!(
            repository_count = repositories.len(),
            "github callback: multiple repositories; redirecting with a select token"
        );
        // トークンはクエリではなくフラグメントに載せる。
        // フラグメントは次の HTTP リクエストに乗らないので、
        // frontend / CDN のアクセスログにトークンが残らない
        // （ブラウザ履歴には一時的に残るが、frontend が読んだ直後に URL から落とす）。
        return Ok(
            Redirect::temporary(&format!("{redirect_to}#github_select={select_token}"))
                .into_response(),
        );
    };

    match upsert_integration(
        &state,
        github,
        payload.project_id,
        auth.user_id,
        installation_id,
        &repo.owner,
        &repo.name,
    )
    .await
    {
        Ok(Ok(())) => {}
        // ロック内でのトークンの取り直しに失敗した。上の取得失敗と同じく、素のエラーではなく
        // 設定画面へ理由付きで戻す（一時障害なら控えて、鮮度が切れても再試行できるようにする）。
        Ok(Err(e)) if is_installation_gone(&e) => {
            tracing::warn!(error = %e, "github callback: installation disappeared while connecting");
            return callback_error_redirect(&redirect_to, "installation_gone");
        }
        Ok(Err(e)) => return unavailable(e).await,
        Err(e) => {
            tracing::warn!(
                project_id = %payload.project_id,
                repo = %format!("{}/{}", repo.owner, repo.name),
                "github callback: upsert_integration failed"
            );
            return Err(e);
        }
    }
    // TODO(調査用ログ): 切り分けが済んだら削除する
    tracing::info!(
        project_id = %payload.project_id,
        repo = %format!("{}/{}", repo.owner, repo.name),
        "github callback: integration stored"
    );
    // 連携は済んでいるので、後片付けの失敗で着地点をエラーにしない（TTL で切れる）。
    if let Err(e) = install_state::delete_pending_installation_if(
        &state.redis_client,
        payload.project_id,
        installation_id,
    )
    .await
    {
        tracing::warn!(error = %e, "discard pending github installation failed; TTL will expire it");
    }

    Ok(Redirect::temporary(&redirect_to).into_response())
}

/// インストールの callback から、GitHub のユーザー認可へ回す。
///
/// 新しい `kind = Authorize` の state を作るので、戻りは [`authorize_callback`] が受ける。
/// そちらは再び飛ばさないので、行き来は 1 回で終わる。利用者が認可を拒否・放置すれば
/// 何も残らない（state は TTL で切れる）。
async fn redirect_to_github_authorize(
    state: &AppState,
    github: &GithubAppSettings,
    auth: &AuthUser,
    tenant_id: Uuid,
    project_id: Uuid,
) -> Result<Response, AppError> {
    let state_token = store_authorize_state(state, auth, tenant_id, project_id).await?;
    Ok(Redirect::temporary(&authorize_redirect_url(github, &state_token)).into_response())
}

/// ユーザー認可（`kind = Authorize`）の callback。
///
/// インストール画面を通らないので、束縛する installation はクエリからは取らない。
/// 認可コードを交換したユーザーアクセストークンで、その利用者が見えるインストールを
/// GitHub に答えさせ、それを候補として認可トークン（Redis）に束縛する。連携行は作らない。
/// 候補のどれを連携してよいか（全リポジトリの admin）は、選択のときに確かめる。
async fn authorize_callback(
    state: &AppState,
    github: &GithubAppSettings,
    auth: &AuthUser,
    payload: &GithubOAuthStatePayload,
    query: &GithubCallbackQuery,
    redirect_to: &str,
) -> Result<Response, AppError> {
    let app = github_app(&state.http_client, github);

    // 利用者が GitHub の画面で拒否すると、code の代わりに error が付いて戻る。
    let code = match (query.error.as_deref(), query.code.as_deref()) {
        (None, Some(code)) => code,
        (error, _) => {
            tracing::warn!(error = ?error, "github authorize callback: authorization was not granted");
            return callback_error_redirect(redirect_to, "authorization_denied");
        }
    };
    let user_token = match app.exchange_user_code(code).await {
        Ok(Some(token)) => token,
        Ok(None) => {
            tracing::warn!("github authorize callback: authorization code was rejected");
            return callback_error_redirect(redirect_to, "authorization_denied");
        }
        // 拒否ではなく GitHub 側の不調。やり直せば通るので理由を分ける。
        Err(e) => {
            tracing::warn!(error = %e, "github authorize callback: code exchange failed");
            return callback_error_redirect(redirect_to, "github_unavailable");
        }
    };
    let mut installation_ids = match app.list_user_installation_ids(&user_token).await {
        Ok(ids) => ids,
        Err(e) => {
            tracing::warn!(error = %e, "github authorize callback: listing user installations failed");
            return callback_error_redirect(redirect_to, "github_unavailable");
        }
    };

    // 連携済みのプロジェクトは、今のインストールに対する選択トークンしか確定できない
    // （`connect_github_repository`）。選べない候補を出さないよう、今のインストールだけに絞る。
    // それが利用者から見えなければ、この経路で連携先を替えることはできない。
    if let Some(current) =
        integration::find_github_for_project(&state.db, payload.project_id).await?
    {
        installation_ids.retain(|id| *id == current.installation_id);
        if installation_ids.is_empty() {
            tracing::warn!(
                installation_id = current.installation_id,
                "github authorize callback: the connected installation is not visible to the user"
            );
            return callback_error_redirect(redirect_to, "installation_forbidden");
        }
    }

    let mut installations = Vec::with_capacity(installation_ids.len());
    for installation_id in installation_ids {
        match app.fetch_installation(installation_id).await {
            Ok(info) => installations.push(AuthorizedInstallation {
                candidate_id: Uuid::new_v4(),
                installation_id: info.id,
                account_login: info.account_login,
            }),
            // 一覧を取ってから引くまでの間に消えたものは、候補から外すだけでよい。
            Err(e) if is_installation_gone(&e) => {
                tracing::info!(
                    installation_id,
                    "github authorize callback: installation disappeared; skipped"
                );
            }
            Err(e) => {
                tracing::warn!(error = %e, installation_id, "github authorize callback: fetching installation failed");
                return callback_error_redirect(redirect_to, "github_unavailable");
            }
        }
    }
    if installations.is_empty() {
        tracing::info!("github authorize callback: no installations visible to the user");
        return callback_error_redirect(redirect_to, "no_installations");
    }

    // ユーザーアクセストークンは選択のときの権限確認に使う。暗号化して Redis にだけ置き、
    // DB・ジョブ・ログ・レスポンス・URL には出さない。
    let user_token_enc =
        auth_core::crypto::encrypt_token(&github.github_token_encryption_key, &user_token)
            .map_err(AppError::Internal)?;
    let authorize_token = install_state::new_state_token();
    install_state::store_authorized_installations(
        &state.redis_client,
        &authorize_token,
        &AuthorizedInstallationsPayload {
            tenant_id: payload.tenant_id,
            project_id: payload.project_id,
            user_id: auth.user_id,
            user_token_enc,
            installations,
        },
    )
    .await
    .map_err(AppError::Internal)?;

    // 選択トークンと同じく、クエリではなくフラグメントで返す（アクセスログに残さない）。
    Ok(Redirect::temporary(&format!(
        "{redirect_to}#github_installations={authorize_token}"
    ))
    .into_response())
}

/// 連携レコードの UPSERT。callback（自動選択）と選択確定 API で共有する。
///
/// 解除（`delete_github_integration`）と同じ installation_id キーの advisory lock を
/// 取ってから書き込む。解除側が「共有判定 → アンインストール → 行削除」を行う間に
/// ここが連携行を増減させると、アンインストール済みの installation を指す行だけが
/// 残る（またはその逆の）競合が成立するため、installation の全変更経路で直列化する。
///
/// 内側の `Err` はロック内での Installation Access Token の取り直しの失敗（GitHub 側の
/// 消滅か一時障害）。呼び出し元ごとに復旧の仕方が違う（callback は設定画面へ理由付きで
/// 戻す、選択確定 API はステータスで返す）ので、DB などの失敗（外側の `Err`）と分けて返す。
async fn upsert_integration(
    state: &AppState,
    github: &GithubAppSettings,
    project_id: Uuid,
    user_id: Uuid,
    installation_id: i64,
    repo_owner: &str,
    repo_name: &str,
) -> Result<Result<(), anyhow::Error>, AppError> {
    let app = github_app(&state.http_client, github);
    let now = chrono::Utc::now();

    // ロックすべき「現在行の installation_id」は読むまで分からないので、
    // 事前読み → ロック → 読み直しで確定し、ずれていたら取り直す。
    let mut previous_installation_id = integration::find_github_for_project(&state.db, project_id)
        .await?
        .map(|m| m.installation_id);

    loop {
        let txn = state.db.begin().await?;

        // 別の installation へ付け替える場合は新旧両方を昇順でロックする
        // （複数ロックの取得順を固定しないとデッドロックし得る）。
        // transaction-scoped advisory lock なので commit / rollback 時に必ず解放される。
        let mut lock_ids = vec![installation_id];
        if let Some(old) = previous_installation_id
            && old != installation_id
        {
            lock_ids.push(old);
        }
        lock_ids.sort_unstable();
        for id in &lock_ids {
            common::db::execute_bound(&txn, "SELECT pg_advisory_xact_lock(?)", vec![(*id).into()])
                .await?;
        }

        // ロック待ちの間に行が変わっていたら、その installation_id のロックを取り直す。
        // 1 プロジェクトに連携は 1 つなので、Forgejo と連携中なら行に触らずに断る。
        let existing = match integration::lock_for_project(&txn, project_id).await? {
            Some(Integration::Github(row)) => Some(row),
            Some(Integration::Forgejo(_) | Integration::Gitlab(_)) => {
                return Err(integration_already_connected());
            }
            None => None,
        };
        if let Some(current) = existing.as_ref().map(|m| m.installation_id)
            && !lock_ids.contains(&current)
        {
            previous_installation_id = Some(current);
            txn.rollback().await?;
            continue;
        }

        // インストールがまだ使えることはロックの内側で確かめ、そのトークンを保存する。
        // ロックの外で済ませると、その後に最後の参照の解除がアンインストールまで終えた
        // installation へ連携行を作ってしまう（解除は同じロック下で GitHub 側を消す）。
        let access = match app.installation_access_token(installation_id).await {
            Ok(access) => access,
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    installation_id,
                    "github installation access token failed while connecting"
                );
                return Ok(Err(e));
            }
        };
        let token_enc =
            auth_core::crypto::encrypt_token(&github.github_token_encryption_key, &access.token)
                .map_err(AppError::Internal)?;

        if let Some(model) = existing {
            // 再連携: created_by / created_at は変更しない
            let repo_changed = model.repo_owner != repo_owner || model.repo_name != repo_name;
            if repo_changed {
                // 旧リポジトリの Issue に紐づくリンクを残すと、書き戻しや再インポートが
                // 新リポジトリの同番号 Issue を上書きする。連携先変更と同一トランザクションで消す。
                github_issue_links::Entity::delete_many()
                    .filter(github_issue_links::Column::ProjectId.eq(project_id))
                    .exec(&txn)
                    .await?;
            }
            integration::update_github(
                &txn,
                model.id,
                project_id,
                installation_id,
                repo_owner,
                repo_name,
                token_enc,
                access.expires_at,
            )
            .await?;
        } else {
            // 同時の接続（ほかのホストを含む）とは project_id の UNIQUE で 1 本だけが通る
            integration::insert_github(
                &txn,
                project_id,
                installation_id,
                repo_owner,
                repo_name,
                token_enc,
                access.expires_at,
                user_id,
                now.into(),
            )
            .await
            .map_err(|e| {
                if common::db::is_postgres_unique_violation(&e) {
                    integration_already_connected()
                } else {
                    e.into()
                }
            })?;
        }
        txn.commit().await?;
        return Ok(Ok(()));
    }
}

/// プロジェクトが別のホストと連携中（または同時の接続に負けた）
pub(crate) fn integration_already_connected() -> AppError {
    AppError::ConflictDetail("integration-already-connected".into())
}

/// そのテナントのプロジェクトのうち、本人がオーナーか入れるテナント `Admin` であるどれかが、
/// 既にこのインストールを使っているか。
async fn installation_used_in_tenant(
    state: &AppState,
    tenant_id: Uuid,
    user_id: Uuid,
    installation_id: i64,
) -> Result<bool, AppError> {
    let project_ids = integration::github()
        .filter(forge_integrations::Column::InstallationId.eq(installation_id))
        .inner_join(projects::Entity)
        .filter(projects::Column::TenantId.eq(tenant_id))
        .all(&state.db)
        .await?
        .into_iter()
        .map(|row| row.project_id)
        .collect();
    let trusted = tenant_trusted_project_ids(state, tenant_id, user_id, project_ids).await?;
    Ok(!trusted.is_empty())
}

/// インストールが GitHub 側から消えているか。
///
/// ponytail: forge-github がステータスをエラー型に持たないため文字列で判定している。
/// 型で受け取れるようになったら差し替える。
fn is_installation_gone(error: &anyhow::Error) -> bool {
    // 403（サスペンド）はレート制限とも区別できないため、ここには含めない。
    let message = error.to_string();
    message.contains("failed: 404") || message.contains("failed: 410")
}

/// installation の検証が「拒否」なのか、GitHub 側の不調なのか。
///
/// ponytail: forge-github が理由を型で返さないため文字列で判定している。
fn is_installation_rejected(error: &anyhow::Error) -> bool {
    let message = error.to_string();
    message.contains("installation id")
        || message.contains("too old")
        || is_installation_gone(error)
}

/// 選択トークンを検証し、束縛された installation のリポジトリ一覧を取得する。
///
/// `access` は入口（[`require_integration_manager`]）が返した、今の根拠。テナントの信頼で
/// 発行したトークンは、発行後にオーナーでも入れるテナント `Admin` でもなくなった人には
/// 使わせない（403）。GitHub を呼ぶ前に止める。
async fn resolve_select_token(
    state: &AppState,
    auth: &AuthUser,
    access: IntegrationAccess,
    tenant_id: Uuid,
    project_id: Uuid,
    payload: Option<RepoSelectPayload>,
) -> Result<
    (
        RepoSelectPayload,
        Vec<forge_core::Repository>,
        forge_github::InstallationAccessToken,
    ),
    AppError,
> {
    let github = state.settings.require_github_app()?;
    let payload = payload.ok_or(AppError::BadRequest)?;
    // トークンは tenant / project / user / installation に束縛されている。
    // 経路（パス）とずれていたら他人のインストールを紐付ける試みなので拒否する。
    if payload.user_id != auth.user_id {
        return Err(AppError::Forbidden);
    }
    if payload.tenant_id != tenant_id || payload.project_id != project_id {
        return Err(AppError::BadRequest);
    }
    if payload.basis == SelectBasis::TenantTrust && access != IntegrationAccess::TenantTrusted {
        return Err(AppError::Forbidden);
    }

    let app = github_app(&state.http_client, github);
    // インストールがもう無い（アンインストール / 停止）なら選択トークンは死んでいるので
    // 4xx で返す。一時障害まで 4xx にすると、フロントが有効なトークンを捨ててしまう。
    let access = app
        .installation_access_token(payload.installation_id)
        .await
        .map_err(|e| {
            tracing::warn!(
                error = %e,
                installation_id = payload.installation_id,
                "github installation access token failed"
            );
            if is_installation_gone(&e) {
                AppError::BadRequest
            } else {
                AppError::Internal(e)
            }
        })?;
    let repositories = app
        .list_repositories(&access.token)
        .await
        .map_err(AppError::Internal)?;
    Ok((payload, repositories, access))
}

/// 選択トークンを載せるリクエストヘッダー。
///
/// callback はトークンをクエリではなくフラグメントで返している（クエリだと
/// frontend / CDN のアクセスログと Referer に残るため）。ここでクエリに載せ直すと
/// backend とその手前のプロキシのアクセスログに残り、その手当てが台無しになるので、
/// ヘッダーで受け取る。
const SELECT_TOKEN_HEADER: &str = "X-Github-Select-Token";

fn select_token_from_headers(headers: &HeaderMap) -> Result<&str, AppError> {
    headers
        .get(SELECT_TOKEN_HEADER)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .ok_or(AppError::BadRequest)
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/repositories",
    tag = "GitHub",
    summary = "選択トークンに紐づくリポジトリ一覧",
    params(
        ("tenant_id" = Uuid, Path),
        ("project_id" = Uuid, Path),
        ("X-Github-Select-Token" = String, Header),
    ),
    responses((status = 200, body = GithubRepositoriesResponse, description = "リポジトリ一覧"), CrudErrors)
)]
pub async fn list_github_repositories(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Result<Json<GithubRepositoriesResponse>, AppError> {
    state.settings.require_github_app()?;
    let access = require_integration_manager(&state, &auth, tenant_id, project_id).await?;

    let select_token = select_token_from_headers(&headers)?;
    // 一覧は何度でも開けるようトークンを消費しない（確定は POST /connect 側）。
    let stored = install_state::peek_select_token(&state.redis_client, select_token)
        .await
        .map_err(AppError::Internal)?;
    let (_, repositories, _) =
        resolve_select_token(&state, &auth, access, tenant_id, project_id, stored).await?;

    Ok(Json(GithubRepositoriesResponse {
        repositories: repositories
            .into_iter()
            .map(|r| GithubRepositoryItem {
                owner: r.owner,
                name: r.name,
            })
            .collect(),
    }))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/connect",
    tag = "GitHub",
    summary = "選択したリポジトリを連携",
    params(
        ("tenant_id" = Uuid, Path),
        ("project_id" = Uuid, Path),
    ),
    request_body = GithubConnectRequest,
    responses((status = 204, description = "連携完了"), CrudErrors)
)]
pub async fn connect_github_repository(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<GithubConnectRequest>,
) -> Result<StatusCode, AppError> {
    let github = state.settings.require_github_app()?;
    let access = require_integration_manager(&state, &auth, tenant_id, project_id).await?;

    // 根拠の見直しは peek の段階で行う。止まるときはトークンを消費しない。
    let stored = install_state::peek_select_token(&state.redis_client, &body.select_token)
        .await
        .map_err(AppError::Internal)?;
    let (payload, repositories, _) =
        resolve_select_token(&state, &auth, access, tenant_id, project_id, stored).await?;

    // 別タブに残った古い選択トークンで、連携先が黙って巻き戻るのを防ぐ。
    // 連携済みなら、その installation に対するトークンでなければ受け付けない。
    if let Some(current) = integration::find_github_for_project(&state.db, project_id).await?
        && current.installation_id != payload.installation_id
    {
        return Err(AppError::BadRequest);
    }

    // 送られてきたリポジトリが、その installation の可視範囲にあることを必ず確認する。
    if !contains_repository(&repositories, &body.repo_owner, &body.repo_name) {
        return Err(AppError::BadRequest);
    }

    // 検証を通った 1 リクエストだけを DB 更新へ通す（再利用防止）。
    // ここまで消さないので、検証で弾かれたユーザーは選び直せる。
    // 同じトークンでの POST が同時に来ても、取れなかった側はここで止まる。
    let Some((claimed, select_token_ttl)) =
        install_state::claim_select_token(&state.redis_client, &body.select_token)
            .await
            .map_err(AppError::Internal)?
    else {
        return Err(AppError::BadRequest);
    };

    let upserted = match upsert_integration(
        &state,
        github,
        project_id,
        auth.user_id,
        claimed.installation_id,
        &body.repo_owner,
        &body.repo_name,
    )
    .await
    {
        Ok(Ok(())) => Ok(()),
        // インストールがもう無ければ選択トークンは死んでいるので 4xx。
        // 一時障害まで 4xx にすると、フロントが有効なトークンを捨ててしまう。
        Ok(Err(e)) if is_installation_gone(&e) => Err(AppError::BadRequest),
        Ok(Err(e)) => Err(AppError::Internal(e)),
        Err(e) => Err(e),
    };
    if let Err(e) = upserted {
        // 連携できていないので、選び直せるようにトークンを戻す（有効期限は延ばさない）。
        if let Err(restore_err) = install_state::restore_select_token(
            &state.redis_client,
            &body.select_token,
            &claimed,
            select_token_ttl,
        )
        .await
        {
            tracing::warn!(error = %restore_err, "restore github repo select token failed");
        }
        return Err(e);
    }

    // 連携できたので控えを捨てる。
    // 連携自体は成功しているので、後片付けの失敗ではエラーを返さない（TTL で切れる）。
    if let Err(e) = install_state::delete_pending_installation_if(
        &state.redis_client,
        project_id,
        claimed.installation_id,
    )
    .await
    {
        tracing::warn!(error = %e, "discard pending github installation failed; TTL will expire it");
    }

    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/installations",
    tag = "GitHub",
    summary = "同じテナントで利用中の GitHub インストール一覧（再利用候補）",
    params(
        ("tenant_id" = Uuid, Path),
        ("project_id" = Uuid, Path),
    ),
    responses((status = 200, body = GithubReusableInstallationsResponse, description = "再利用できるインストール一覧"), CrudErrors)
)]
pub async fn list_reusable_github_installations(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<GithubReusableInstallationsResponse>, AppError> {
    state.settings.require_github_app()?;
    let access = require_integration_manager(&state, &auth, tenant_id, project_id).await?;
    // プロジェクト Admin の ACE だけで通る人には、テナントの信頼による再利用を出さない
    // （GitHub のユーザー認可の経路から進む）。
    if access == IntegrationAccess::ProjectAdmin {
        return Ok(Json(GithubReusableInstallationsResponse {
            installations: Vec::new(),
        }));
    }

    // 候補はこのテナントの連携行だけから作る（App 全体のインストール一覧は見せない）。
    // 同じ installation を複数プロジェクトが使っていても 1 件にまとめ、最初の連携行を代表にする。
    let rows = integration::github_all(
        &state.db,
        integration::github()
            .inner_join(projects::Entity)
            .filter(projects::Column::TenantId.eq(tenant_id))
            .order_by_asc(forge_integrations::Column::CreatedAt)
            .order_by_asc(forge_integrations::Column::Id),
    )
    .await?;
    // 本人がオーナーか入れるテナント Admin であるプロジェクトの行だけを候補にする
    // （オーナーは全部）。ACE だけのプロジェクト（自分の Inbox など）の行は根拠にしない。
    let trusted = tenant_trusted_project_ids(
        &state,
        tenant_id,
        auth.user_id,
        rows.iter().map(|row| row.project_id).collect(),
    )
    .await?;
    let mut seen = HashSet::new();
    let installations = rows
        .into_iter()
        .filter(|row| trusted.contains(&row.project_id))
        .filter(|row| seen.insert(row.installation_id))
        .map(|row| GithubReusableInstallationItem {
            source_integration_id: row.id,
            account_login: row.repo_owner,
        })
        .collect();

    Ok(Json(GithubReusableInstallationsResponse { installations }))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/reuse",
    tag = "GitHub",
    summary = "同じテナントで利用中のインストールからリポジトリ選択を開始",
    params(
        ("tenant_id" = Uuid, Path),
        ("project_id" = Uuid, Path),
    ),
    request_body = GithubReuseRequest,
    responses(
        (status = 200, body = GithubReuseResponse, description = "選択トークン"),
        (status = 410, description = "インストールが GitHub 側で削除済み", body = ServerError),
        CrudErrors,
    )
)]
pub async fn reuse_github_installation(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<GithubReuseRequest>,
) -> Result<impl IntoResponse, AppError> {
    let github = state.settings.require_github_app()?;
    let access = require_integration_manager(&state, &auth, tenant_id, project_id).await?;
    // 再利用はテナントの信頼による経路。行き先のプロジェクトでも、本人がオーナーか入れる
    // テナント Admin でなければ使えない（候補が空なのと同じく、存在しない応答にする）。
    if access == IntegrationAccess::ProjectAdmin {
        return Err(AppError::NotFound);
    }

    // installation_id はリクエストで受け取らず、同じテナントの連携行から引く。
    // 信頼する範囲は callback の `installation_used_in_tenant` と同じ。
    let source = integration::github_one(
        &state.db,
        integration::github()
            .filter(forge_integrations::Column::Id.eq(body.source_integration_id))
            .inner_join(projects::Entity)
            .filter(projects::Column::TenantId.eq(tenant_id)),
    )
    .await?
    .ok_or(AppError::NotFound)?;
    // 本人がオーナーでも入れるテナント Admin でもないプロジェクトの連携行は、存在しないのと
    // 同じ応答にする。
    if tenant_trusted_project_ids(&state, tenant_id, auth.user_id, vec![source.project_id])
        .await?
        .is_empty()
    {
        return Err(AppError::NotFound);
    }

    // 利用中の連携から来ているので、新規インストール向けの鮮度チェックや code は求めない。
    // GitHub 側で消えていれば 410。一時障害（403 を含む）は 5xx にして再試行させる。
    github_app(&state.http_client, github)
        .installation_access_token(source.installation_id)
        .await
        .map_err(|e| {
            tracing::warn!(
                error = %e,
                installation_id = source.installation_id,
                "github reuse: installation access token failed"
            );
            if is_installation_gone(&e) {
                AppError::Gone
            } else {
                AppError::Internal(e)
            }
        })?;

    // 以降は callback が発行したトークンと同じ経路（一覧 → 確定）に乗せる。
    let select_token = install_state::new_state_token();
    install_state::store_select_token(
        &state.redis_client,
        &select_token,
        &RepoSelectPayload {
            tenant_id,
            project_id,
            user_id: auth.user_id,
            installation_id: source.installation_id,
            basis: SelectBasis::TenantTrust,
        },
    )
    .await
    .map_err(AppError::Internal)?;

    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(GithubReuseResponse { select_token }),
    ))
}

/// 認可トークンを載せるリクエストヘッダー。扱いは [`SELECT_TOKEN_HEADER`] と同じ
/// （クエリに載せるとアクセスログに残るので、ヘッダーで受け取る）。
const AUTHORIZE_TOKEN_HEADER: &str = "X-Github-Authorize-Token";

fn authorize_token_from_headers(headers: &HeaderMap) -> Result<&str, AppError> {
    headers
        .get(AUTHORIZE_TOKEN_HEADER)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .ok_or(AppError::BadRequest)
}

/// 認可トークンを読み、束縛（利用者・テナント・プロジェクト）を確かめる。消さない。
///
/// 割り当ては [`resolve_select_token`] と同じ。利用者が違えば 403、経路（パス）と
/// ずれていれば 400。
async fn resolve_authorize_token(
    state: &AppState,
    auth: &AuthUser,
    tenant_id: Uuid,
    project_id: Uuid,
    token: &str,
) -> Result<AuthorizedInstallationsPayload, AppError> {
    let payload = install_state::peek_authorized_installations(&state.redis_client, token)
        .await
        .map_err(AppError::Internal)?
        .ok_or(AppError::BadRequest)?;
    if payload.user_id != auth.user_id {
        return Err(AppError::Forbidden);
    }
    if payload.tenant_id != tenant_id || payload.project_id != project_id {
        return Err(AppError::BadRequest);
    }
    Ok(payload)
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/authorized-installations",
    tag = "GitHub",
    summary = "GitHub のユーザー認可で確かめたインストール一覧（連携の候補）",
    params(
        ("tenant_id" = Uuid, Path),
        ("project_id" = Uuid, Path),
        ("X-Github-Authorize-Token" = String, Header),
    ),
    responses((status = 200, body = GithubAuthorizedInstallationsResponse, description = "利用者が見えるインストール一覧"), CrudErrors)
)]
pub async fn list_authorized_github_installations(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, AppError> {
    state.settings.require_github_app()?;
    require_integration_manager(&state, &auth, tenant_id, project_id).await?;

    let token = authorize_token_from_headers(&headers)?;
    let payload = resolve_authorize_token(&state, &auth, tenant_id, project_id, token).await?;

    // installation_id は返さない。候補は callback で振った candidate_id で指させる。
    let installations = payload
        .installations
        .into_iter()
        .map(|installation| GithubAuthorizedInstallationItem {
            candidate_id: installation.candidate_id,
            account_login: installation.account_login,
        })
        .collect();

    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(GithubAuthorizedInstallationsResponse { installations }),
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/authorized-installations/select",
    tag = "GitHub",
    summary = "GitHub のユーザー認可で確かめたインストールからリポジトリ選択を開始",
    params(
        ("tenant_id" = Uuid, Path),
        ("project_id" = Uuid, Path),
    ),
    request_body = GithubAuthorizedSelectRequest,
    responses(
        (status = 200, body = GithubReuseResponse, description = "選択トークン"),
        (status = 410, description = "インストールが GitHub 側で削除済み", body = ServerError),
        CrudErrors,
    )
)]
pub async fn select_authorized_github_installation(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<GithubAuthorizedSelectRequest>,
) -> Result<impl IntoResponse, AppError> {
    let github = state.settings.require_github_app()?;
    require_integration_manager(&state, &auth, tenant_id, project_id).await?;

    let payload =
        resolve_authorize_token(&state, &auth, tenant_id, project_id, &body.authorize_token)
            .await?;
    // installation_id はリクエストで受け取らず、callback が束縛した集合から引く。
    let installation_id = payload
        .installations
        .iter()
        .find(|installation| installation.candidate_id == body.candidate_id)
        .map(|installation| installation.installation_id)
        .ok_or(AppError::BadRequest)?;
    let user_token = auth_core::crypto::decrypt_token(
        &github.github_token_encryption_key,
        &payload.user_token_enc,
    )
    .map_err(AppError::Internal)?;

    // GitHub 側で消えていれば 410。一時障害（403 を含む）は 5xx にして、同じ認可トークンで
    // 再試行させる（4xx にするとフロントが有効なトークンを捨てる）。
    let app = github_app(&state.http_client, github);
    let access = app
        .installation_access_token(installation_id)
        .await
        .map_err(|e| {
            tracing::warn!(
                error = %e,
                installation_id,
                "github authorized select: installation access token failed"
            );
            if is_installation_gone(&e) {
                AppError::Gone
            } else {
                AppError::Internal(e)
            }
        })?;
    let repositories = app
        .list_repositories(&access.token)
        .await
        .map_err(AppError::Internal)?;
    if repositories.is_empty() {
        return Err(AppError::ConflictDetail(
            "github-installation-no-repositories".into(),
        ));
    }
    // 上の一覧は 100 件 × 100 ページで止まり、残りがあっても成功として返る。読み切れて
    // いない一覧で「全リポジトリの admin」を認めると、確かめていないリポジトリまで含めて
    // インストール全体を任せることになる。GitHub の総数と一致するときだけ先へ進む。
    let incomplete =
        || AppError::ConflictDetail("github-installation-repositories-incomplete".into());
    let total_count = installation_repository_count(&state.http_client, &access.token)
        .await
        .map_err(AppError::Internal)?;
    if repositories.len() != total_count {
        tracing::warn!(
            installation_id,
            listed = repositories.len(),
            total_count,
            "github authorized select: installation repositories were not fully listed"
        );
        return Err(incomplete());
    }

    // 連携後は、インストールが見える全リポジトリから連携先を選べる（同じテナント内の
    // 再利用でも選べる）。1 件でも admin でないリポジトリがあると、利用者が GitHub 上で
    // 読めないリポジトリのコードや Issue を Task 経由で読めてしまう。インストールが見える
    // 全リポジトリに利用者が admin 権限を持つことを、発行の直前に毎回 GitHub に答えさせる。
    let admin_required = || AppError::ForbiddenDetail("github-installation-admin-required".into());
    let user_repositories =
        list_user_installation_repositories(&state.http_client, &user_token, installation_id)
            .await
            .map_err(|e| {
                tracing::warn!(
                    error = %e,
                    installation_id,
                    "github authorized select: listing user repositories failed"
                );
                if e.to_string().contains("failed: 401") {
                    // ユーザーアクセストークンが無効（取り消し・期限切れ）。認可からやり直す。
                    AppError::BadRequest
                } else if is_installation_gone(&e) {
                    // 利用者からはもう見えない。
                    admin_required()
                } else if is_incomplete_listing(&e) {
                    // ユーザー側の一覧を読み切れなかった。部分的な一覧では認可しない。
                    incomplete()
                } else {
                    AppError::Internal(e)
                }
            })?;
    if !covers_all_repositories(&repositories, &user_repositories) {
        tracing::warn!(
            installation_id,
            "github authorized select: user is not an admin of every repository"
        );
        return Err(admin_required());
    }

    // 以降は callback が発行したトークンと同じ経路（一覧 → 確定）に乗せる。
    // 認可トークンは消さない（別の候補を選び直せる。TTL で切れる）。
    let select_token = install_state::new_state_token();
    install_state::store_select_token(
        &state.redis_client,
        &select_token,
        &RepoSelectPayload {
            tenant_id,
            project_id,
            user_id: auth.user_id,
            installation_id,
            // 全リポジトリの admin を上で確かめた。テナントのロールに関係なく使える。
            basis: SelectBasis::GithubVerified,
        },
    )
    .await
    .map_err(AppError::Internal)?;

    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(GithubReuseResponse { select_token }),
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/webhook",
    tag = "GitHub",
    summary = "GitHub Webhook 受信",
    responses(
        (status = 200, description = "受信成功"),
        (status = 403, description = "署名不一致"),
    )
)]
pub async fn github_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, AppError> {
    let github = state.settings.require_github_app()?;
    let signature = headers
        .get("X-Hub-Signature-256")
        .and_then(|v| v.to_str().ok())
        .ok_or(AppError::Forbidden)?;
    if !verify_webhook_signature(&github.github_app_webhook_secret, signature, &body) {
        return Err(AppError::Forbidden);
    }

    let event = headers
        .get("X-GitHub-Event")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("unknown")
        .to_string();
    let delivery_id = headers
        .get("X-GitHub-Delivery")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    let payload: serde_json::Value =
        serde_json::from_slice(&body).map_err(|_| AppError::BadRequest)?;

    // push / pull_request / create / delete は受信口で正規化してから積む。ジョブ（apalis.jobs に永続化される）には
    // ホスト固有のペイロードを残さず、タスク側の処理はホストを知らない形で受け取る。
    let forge_event = match event.as_str() {
        "push" => Some(webhook_events::push_event(&payload).map_err(|_| AppError::BadRequest)?),
        // 処理しない action（labeled 等）は従来どおりペイロードのまま積む
        "pull_request" => {
            webhook_events::pull_request_event(&payload).map_err(|_| AppError::BadRequest)?
        }
        // タグの作成・削除は従来どおりペイロードのまま積む
        "create" | "delete" => webhook_events::branch_event(&payload, event == "create")
            .map_err(|_| AppError::BadRequest)?,
        _ => None,
    };

    let installation_id = payload
        .get("installation")
        .and_then(|i| i.get("id"))
        .and_then(|id| id.as_i64())
        .or_else(|| payload.get("installation_id").and_then(|id| id.as_i64()));

    // payload に repository が含まれる場合はリポジトリ単位で絞り込む。
    // installation 全体イベント (installation, installation_repositories 等) は
    // repository フィールドを持たないため、その場合は installation 配下の全件を対象とする。
    let repo_filter: Option<(String, String)> = payload.get("repository").and_then(|r| {
        let owner = r.get("owner")?.get("login")?.as_str()?.to_owned();
        let name = r.get("name")?.as_str()?.to_owned();
        Some((owner, name))
    });

    if let Some(installation_id) = installation_id {
        let mut query = integration::github()
            .filter(forge_integrations::Column::InstallationId.eq(installation_id));

        if let Some((ref owner, ref name)) = repo_filter {
            query = query.filter(forge_integrations::Column::RepositoryId.in_subquery(
                service::forge::repository::ids_by_name(
                    integration::GITHUB_HOST,
                    integration::GITHUB_HOST_URL,
                    owner,
                    name,
                    false,
                ),
            ));
        }

        let integrations = query.all(&state.db).await?;

        if integrations.is_empty() {
            tracing::warn!(
                installation_id,
                event = %event,
                delivery_id = ?delivery_id,
                repo = ?repo_filter,
                "github webhook: no integration found"
            );
        }

        let jobs: Vec<GithubWebhookJob> = integrations
            .into_iter()
            .map(|integration| GithubWebhookJob {
                integration_id: integration.id,
                project_id: integration.project_id,
                event: event.clone(),
                delivery_id: delivery_id.clone(),
                payload: if forge_event.is_some() {
                    serde_json::Value::Null
                } else {
                    payload.clone()
                },
                forge_event: forge_event.clone(),
                // 取り直しの続きはワーカーが自分で積む
                backfill_page: None,
            })
            .collect();

        match delivery_id.as_deref() {
            // 受信記録とジョブ投入を 1 トランザクションで確定する。同じ配信の再送は何も積まない
            Some(delivery_id) => {
                github_webhook::enqueue_delivery(
                    &state.pg_pool,
                    webhook_events::HOST,
                    webhook_events::HOST_URL,
                    delivery_id,
                    jobs,
                )
                .await
                .map_err(AppError::Internal)?;
            }
            // 配信 ID が無いと再送を見分けられないので、そのまま積む
            None => {
                for job in jobs {
                    github_webhook::enqueue(&state.github_webhook_storage, job)
                        .await
                        .map_err(AppError::Internal)?;
                }
            }
        }
    }

    Ok(StatusCode::OK)
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/integration",
    tag = "GitHub",
    summary = "GitHub 連携状態取得",
    params(
        ("tenant_id" = Uuid, Path),
        ("project_id" = Uuid, Path),
    ),
    responses((status = 200, body = GithubIntegrationResponse, description = "GitHub 連携の状態"), CrudErrors)
)]
pub async fn get_github_integration(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<GithubIntegrationResponse>, AppError> {
    state.settings.require_github_app()?;
    // 状態を読むだけなら、プロジェクトに入れる人でよい。変えられるかは `can_manage` で返す。
    auth.require_session()?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let can_manage =
        match require_project_admin(&state.db, tenant_id, project_id, auth.user_id).await {
            Ok(()) => true,
            Err(AppError::Forbidden) => false,
            Err(error) => return Err(error),
        };

    let integration = integration::find_github_for_project(&state.db, project_id).await?;

    Ok(Json(match integration {
        Some(row) => GithubIntegrationResponse {
            connected: true,
            repo_owner: Some(row.repo_owner),
            repo_name: Some(row.repo_name),
            connected_at: Some(row.created_at.with_timezone(&chrono::Utc)),
            can_manage,
        },
        None => GithubIntegrationResponse {
            connected: false,
            repo_owner: None,
            repo_name: None,
            connected_at: None,
            can_manage,
        },
    }))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/integration",
    tag = "GitHub",
    summary = "GitHub 連携解除",
    params(
        ("tenant_id" = Uuid, Path),
        ("project_id" = Uuid, Path),
    ),
    responses((status = 204, description = "解除完了"), CrudErrors)
)]
pub async fn delete_github_integration(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    let github = state.settings.require_github_app()?;
    let access = require_integration_manager(&state, &auth, tenant_id, project_id).await?;

    let integration = integration::find_github_for_project(&state.db, project_id).await?;

    let Some(row) = integration else {
        return Err(AppError::NotFound);
    };

    let mut installation_id = row.installation_id;
    // 再連携と競合して後続のロックを消さないよう、解除処理より前の所有権を控える。
    let import_lock_token =
        match service::github::get_import_slot_token(&state.redis_client, project_id).await {
            Ok(token) => token,
            Err(e) => {
                tracing::warn!(error = %e, %project_id, "read github import lock failed");
                None
            }
        };

    loop {
        let txn = state.db.begin().await?;

        // 同じ installation の変更を直列化する（連携側 `upsert_integration` と同じキー）。
        // 共有する 2 プロジェクトを同時に解除して両方が shared=true と判断し
        // GitHub App だけ残す競合や、共有判定の後に連携行が増減する競合を防ぐ。
        // transaction-scoped advisory lock なので commit / rollback 時に必ず解放される。
        common::db::execute_bound(
            &txn,
            "SELECT pg_advisory_xact_lock(?)",
            vec![installation_id.into()],
        )
        .await?;

        // ロック待ちの間に再連携で installation が変わっていたら、新しい ID のロックを
        // 取り直す。古い ID のロック下で新しい installation を解除してはいけない。
        let Some(Integration::Github(locked_row)) =
            integration::lock_for_project(&txn, project_id).await?
        else {
            return Err(AppError::NotFound);
        };
        if locked_row.installation_id != installation_id {
            installation_id = locked_row.installation_id;
            txn.rollback().await?;
            continue;
        }

        // ロック取得後の最新状態で共有判定する。アンインストールはアカウント単位なので、
        // 他プロジェクトが使っている間は GitHub 側を消さない。
        let shared = integration::github()
            .filter(forge_integrations::Column::InstallationId.eq(installation_id))
            .filter(forge_integrations::Column::ProjectId.ne(project_id))
            .one(&txn)
            .await?
            .is_some();

        // GitHub 側を先に解除する（404/410 は冪等成功として処理済み）。DB を先に消すと、
        // GitHub 側の失敗時に installation_id が失われ再試行不能になる。
        //
        // アンインストールは GitHub 側の組織の全対象リポジトリから App を外すので、
        // テナントの信頼で任せられる人に限る。プロジェクト `Admin` の ACE だけで通る人は、
        // プロジェクトの連携行だけを解除し、App は GitHub 側に残す。
        if !shared && access == IntegrationAccess::TenantTrusted {
            github_app(&state.http_client, github)
                .delete_installation(installation_id)
                .await
                .map_err(|e| {
                    tracing::error!(error = %e, installation_id, "github delete_installation failed");
                    AppError::Internal(e)
                })?;
        }

        integration::delete(&txn, locked_row.id).await?;
        txn.commit().await?;
        break;
    }

    // 解除は済んでいるので、後片付けの失敗で失敗扱いにしない（TTL で切れる）。
    if let Err(e) = install_state::delete_pending_installation_if(
        &state.redis_client,
        project_id,
        installation_id,
    )
    .await
    {
        tracing::warn!(error = %e, "discard pending github installation failed; TTL will expire it");
    }

    // 解除前のリポジトリに対応する取り込み枠を残すと、再連携後の取り込みが
    // 実行中と誤判定される。後片付けの失敗で解除自体は失敗させない。
    if let Some(import_lock_token) = import_lock_token
        && let Err(e) = service::github::release_import_slot(
            &state.redis_client,
            project_id,
            &import_lock_token,
        )
        .await
    {
        tracing::warn!(error = %e, %project_id, "release github import lock on disconnect failed");
    }

    Ok(StatusCode::NO_CONTENT)
}

/// 書き戻しジョブを積む（ベストエフォート）。
///
/// 呼び出し時点で書き戻し要求はタスク更新と同じトランザクション内の
/// `pending_push`（`service::github::sync::mark_pending_push`）として永続化済み。
/// ここでの登録失敗は API エラーにせず、定期スイープに回収を任せる。
pub(crate) async fn enqueue_issue_push(state: &AppState, task_id: Uuid) {
    if !state.settings.any_forge_issue_sync_enabled() {
        return;
    }
    if let Err(e) = github_issue_sync::enqueue(
        &state.github_issue_sync_storage,
        GithubIssueSyncJob::Push { task_id },
    )
    .await
    {
        tracing::warn!(error = %e, %task_id, "enqueue github issue push failed; sweep will retry");
    }
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/import",
    tag = "GitHub",
    summary = "GitHub Issue の取り込みを開始",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    responses(
        (status = 202, description = "取り込みジョブを登録しました"),
        (status = 409, description = "取り込みは既に実行中です", body = ServerError),
        CrudErrors,
    )
)]
pub async fn import_github_issues(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    state.settings.require_github_app()?;
    require_integration_manager(&state, &auth, tenant_id, project_id).await?;

    integration::find_github_for_project(&state.db, project_id)
        .await?
        .ok_or(AppError::NotFound)?;

    enqueue_import(&state, project_id).await
}

/// 取り込みジョブを積む。ジョブはプロジェクトの今の連携先のホストから取り込む
pub(crate) async fn enqueue_import(
    state: &AppState,
    project_id: Uuid,
) -> Result<StatusCode, AppError> {
    // 同じプロジェクトの取り込みが待機中・実行中なら積み直さない。
    // Redis に触れない場合は握り潰して従来どおり積む（重複防止は最適化であって
    // 認可ではないため、ここで API を落とさない）
    let lock_token = match service::github::try_acquire_import_slot(&state.redis_client, project_id)
        .await
    {
        Ok(Some(token)) => Some(token),
        Ok(None) => {
            tracing::info!(%project_id, "github import already queued; rejecting duplicate enqueue");
            return Err(AppError::Conflict);
        }
        Err(e) => {
            tracing::warn!(error = %e, %project_id, "github import lock unavailable; enqueueing anyway");
            None
        }
    };

    if let Err(e) = github_issue_sync::enqueue(
        &state.github_issue_sync_storage,
        GithubIssueSyncJob::Import {
            project_id,
            lock_token: lock_token.clone(),
        },
    )
    .await
    {
        // 積めなかったのにロックだけ残ると、TTL のあいだやり直せなくなる
        if let Some(lock_token) = lock_token
            && let Err(release_err) =
                service::github::release_import_slot(&state.redis_client, project_id, &lock_token)
                    .await
        {
            tracing::warn!(error = %release_err, %project_id, "release github import lock failed");
        }
        return Err(AppError::Internal(e));
    }

    Ok(StatusCode::ACCEPTED)
}
