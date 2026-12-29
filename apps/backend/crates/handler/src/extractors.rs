use std::ops::Deref;

use axum::{
    extract::{FromRequestParts, Path},
    http::{header::AUTHORIZATION, request::Parts},
    response::{IntoResponse, Response},
};
use axum_session_redispool::SessionRedisPool;
use uuid::Uuid;

use entity::tasks::TaskCreatedVia;
use entity::{scopes::Scope, tenants, users};

use std::collections::HashSet;

use crate::auth_helpers::explicit_member_project_ids;
use crate::client_ip::ClientIp;
use crate::middlewares::sentry_context;
use crate::{AppState, error::AppError};
use common::ids::{ProjectId, TenantId};
use service::access::{AccessSubject, authorize_tenant};
use service::auth::{
    AuthError, DEVICE_TOKEN_PREFIX, authenticate_device_token, authenticate_personal_token,
    personal_token_tenant_ids,
};
use service::login_session::user_satisfies_2fa_with;
use service::oauth_server::ACCESS_TOKEN_PREFIX;
use service::oauth_server::grant::authenticate_access_token;
use service::reauth::require_recent_auth;

type Session = axum_session::Session<SessionRedisPool>;

/// MCP の入口宛ての要求に付ける目印。`/mcp` の入口と、ツールの内向きの呼び出しだけが
/// 要求の extension に載せる。extension は外から偽装できないので、OAuth のアクセストークン
/// （MCP の入口宛てに発行したもの）を REST API へ直接は使えない。
#[derive(Clone, Copy)]
pub struct McpAudience;

async fn session_from_parts(parts: &mut Parts, state: &AppState) -> Result<Session, AuthError> {
    Session::from_request_parts(parts, state)
        .await
        .map_err(|_| AuthError::Internal(anyhow::anyhow!("session layer missing")))
}

pub(crate) async fn user_from_session(
    session: &Session,
    state: &AppState,
) -> Result<users::Model, AuthError> {
    let user_id = session
        .get::<Uuid>("user_id")
        .ok_or(AuthError::Unauthorized)?;
    let issued_at_ms = session.get::<i64>("issued_at_ms").unwrap_or(0);

    let user = service::account::find_user(&state.db, user_id)
        .await?
        .ok_or(AuthError::Unauthorized)?;

    if user.is_bot() {
        return Err(AuthError::Forbidden);
    }
    if let Some(revoked_at) = user.sessions_revoked_at
        && issued_at_ms < revoked_at.timestamp_millis()
    {
        return Err(AuthError::Unauthorized);
    }

    Ok(user)
}

fn session_is_half_authed(session: &Session) -> bool {
    session.get::<bool>("half_authed").unwrap_or(false)
}

pub(crate) fn bearer_token_from_parts(parts: &Parts) -> Option<String> {
    parts
        .headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|header| header.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(ToOwned::to_owned)
}

#[derive(Debug, Clone)]
pub enum AuthMethod {
    Session,
    PersonalToken {
        token_id: Uuid,
        token_name: String,
        /// トークンを結び付けたテナント（昇順、1 件以上）。所属の証明ではなく、触れる範囲の上限
        tenant_ids: Vec<Uuid>,
        allowed_project_ids: Option<Vec<Uuid>>,
        scopes: entity::scopes::ScopeList,
        expires_at: Option<chrono::DateTime<chrono::FixedOffset>>,
    },
    /// Koyori Desktop の Bearer。スコープ・テナント束縛はセッションと同等で、
    /// セッション専用の口（`require_session`）だけは通さない。
    DeviceToken {
        token_id: Uuid,
    },
}

/// 認証済みユーザー（セッション・PAT・Device Token）
pub struct AuthUser {
    pub user_id: Uuid,
    pub username: String,
    pub method: AuthMethod,
    /// 認証時に読んだ利用者行の値。認可で users を読み直さないために持つ（TASK-642）
    pub is_bot: bool,
    pub totp_enabled: bool,
}

impl AuthUser {
    /// タスクに記録する作成の経路。`via_mcp` は要求に `McpAudience` があるか
    pub(crate) fn task_created_via(&self, via_mcp: bool) -> TaskCreatedVia {
        if via_mcp {
            return TaskCreatedVia::Mcp;
        }
        match self.method {
            AuthMethod::Session | AuthMethod::DeviceToken { .. } => TaskCreatedVia::User,
            AuthMethod::PersonalToken { .. } => TaskCreatedVia::Api,
        }
    }

    /// PAT 管理 API などセッション専用エンドポイント向け。
    pub fn require_session(&self) -> Result<(), AppError> {
        match self.method {
            AuthMethod::Session => Ok(()),
            AuthMethod::PersonalToken { .. } | AuthMethod::DeviceToken { .. } => {
                Err(AppError::Forbidden)
            }
        }
    }

    /// 盗まれたセッションだけでは通さない操作向け。セッション専用にしたうえで、直近の本人確認を求める。
    /// 本人確認の印はセッションにしか無いので、PAT と Device Token は通さない。
    pub fn require_recent_session(
        &self,
        state: &AppState,
        session: &Session,
    ) -> Result<(), AppError> {
        self.require_session()?;
        // 失敗は `AuthError::ReauthRequired` の 1 種類だけ
        require_recent_auth(session, self.user_id, state.settings.reauth_window_secs)
            .map_err(|_| AppError::ForbiddenDetail("reauth-required".into()))
    }

    /// 端末管理（`/v1/users/me/devices`）向け。セッションと Device Token を通し、
    /// テナントに束縛された PAT は通さない（通知 API はスコープと視界の絞り込みで守る）。
    pub fn require_session_or_device_token(&self) -> Result<(), AppError> {
        match self.method {
            AuthMethod::Session | AuthMethod::DeviceToken { .. } => Ok(()),
            AuthMethod::PersonalToken { .. } => Err(AppError::Forbidden),
        }
    }

    /// 操作スコープチェック。セッションと Device Token は常に通過。
    pub fn require_scope(&self, scope: Scope) -> Result<(), AppError> {
        match &self.method {
            AuthMethod::Session | AuthMethod::DeviceToken { .. } => Ok(()),
            AuthMethod::PersonalToken { scopes, .. } => {
                if scopes.has_scope(scope) {
                    Ok(())
                } else {
                    Err(AppError::Forbidden)
                }
            }
        }
    }

    /// テナントオーナー専用操作向け。PAT 境界チェック + オーナー確認を一括実施し、
    /// テナントモデルを返す（呼び出し側で再取得不要）。
    /// `ensure_tenant_access` + オーナー判定の二重チェックの代替として使用する。
    /// テナントが 2FA を強制していれば、オーナー本人も 2FA を満たす必要がある。
    pub async fn ensure_tenant_owner(
        &self,
        state: &AppState,
        tenant_id: Uuid,
    ) -> Result<tenants::Model, AppError> {
        // PAT は結び付けたテナント以外への操作を禁止
        if let AuthMethod::PersonalToken {
            tenant_ids,
            allowed_project_ids,
            ..
        } = &self.method
        {
            if !tenant_ids.contains(&tenant_id) {
                return Err(AppError::Forbidden);
            }
            // プロジェクト制限付き PAT はテナント全体操作不可
            if allowed_project_ids.is_some() {
                return Err(AppError::Forbidden);
            }
        }
        let tenant = service::tenants::find(&state.db, tenant_id).await?;
        let role = service::access::tenant_role(&state.db, tenant_id, self.user_id).await?;
        if !role.is_some_and(|role| role.is_owner()) {
            return Err(AppError::Forbidden);
        }
        sentry_context::set_tenant(tenant_id);
        ensure_tenant_2fa(state, &tenant, self).await?;
        Ok(tenant)
    }

    /// 所属判定（`ensure_tenant_access`）を通らずに通す口（ファイル本文の配信など）向け:
    /// テナントが 2FA を強制していれば、本人が 2FA を満たすかだけを確かめる。
    pub async fn ensure_tenant_2fa(
        &self,
        state: &AppState,
        tenant_id: Uuid,
    ) -> Result<(), AppError> {
        let tenant = service::tenants::find(&state.db, tenant_id).await?;
        ensure_tenant_2fa(state, &tenant, self).await
    }

    /// テナント / プロジェクト境界チェック。
    pub async fn ensure_tenant_access(
        &self,
        state: &AppState,
        tenant_id: Uuid,
        project_id: Option<Uuid>,
    ) -> Result<(), AppError> {
        self.ensure_token_binding(tenant_id, project_id)?;

        // PAT のバインドは「どのテナントを触れるか」の制限であって、所属の証明ではない。
        // テナントから外した利用者のトークンが読み取りを保持しないよう、
        // 所属判定はセッションと同じ経路に通す。
        tenant_access(
            state,
            self.user_id,
            self.is_bot,
            self.totp_enabled,
            tenant_id,
            project_id,
        )
        .await
    }

    pub(crate) fn access_subject(&self) -> AccessSubject {
        AccessSubject {
            user_id: self.user_id,
            is_bot: self.is_bot,
            totp_enabled: self.totp_enabled,
        }
    }

    /// PAT の束縛（`tenant_ids` / `allowed_project_ids`）だけを突き合わせる。所属判定はしない。
    /// セッションと Device Token は束縛を持たないので常に通る。
    pub fn ensure_token_binding(
        &self,
        tenant_id: Uuid,
        project_id: Option<Uuid>,
    ) -> Result<(), AppError> {
        if let AuthMethod::PersonalToken {
            tenant_ids,
            allowed_project_ids,
            ..
        } = &self.method
        {
            if !tenant_ids.contains(&tenant_id) {
                return Err(AppError::Forbidden);
            }
            match project_id {
                Some(project_id) => {
                    if let Some(allowed) = allowed_project_ids
                        && !allowed.contains(&project_id)
                    {
                        return Err(AppError::Forbidden);
                    }
                }
                // プロジェクト制限付き PAT はテナント全体操作（project_id=None）を禁止
                None if allowed_project_ids.is_some() => return Err(AppError::Forbidden),
                None => {}
            }
        }
        Ok(())
    }

    /// テナント一覧系の 2 口（プロジェクト一覧・My Tasks）専用: 通常の所属判定に加えて
    /// project-only の客分も通す。
    ///
    /// 戻り値は客分なら `Some(明示 member の project id 集合)` — 呼び出し側はこれに
    /// 絞って返す。owner / tenant member なら `None` — 従来どおりの規則で返す。
    /// PAT の束縛・scope の層は `ensure_tenant_access` と同じ
    /// （別テナントへの口・project 制限付き PAT のテナント全体操作は従来どおり 403）。
    /// 客分の判別は所属欠落の 403（tenant-membership-missing）だけを拾い、
    /// それ以外の失敗はそのまま返す。
    pub async fn ensure_tenant_access_or_guest_scope(
        &self,
        state: &AppState,
        tenant_id: Uuid,
    ) -> Result<Option<HashSet<Uuid>>, AppError> {
        match self.ensure_tenant_access(state, tenant_id, None).await {
            Ok(()) => Ok(None),
            Err(AppError::ForbiddenDetail(detail)) if detail == "tenant-membership-missing" => {
                let ids = explicit_member_project_ids(&state.db, tenant_id, self.user_id).await?;
                if ids.is_empty() {
                    return Err(AppError::ForbiddenDetail(detail));
                }
                self.ensure_tenant_2fa(state, tenant_id).await?;
                sentry_context::set_tenant(tenant_id);
                Ok(Some(ids))
            }
            Err(e) => Err(e),
        }
    }
}

/// テナントに入れるか（＋プロジェクト指定時はその中に入れるか）。
/// 利用者 ID しか持たない入口（連携・PAT 発行）向けの互換口。利用者行を 1 回読んで
/// [`tenant_access`] へ渡す。リクエスト元の認可は `AuthUser::ensure_tenant_access` を使う。
pub(crate) async fn has_tenant_access(
    state: &AppState,
    user_id: Uuid,
    tenant_id: Uuid,
    project_id: Option<Uuid>,
) -> Result<(), AppError> {
    let (is_bot, totp_enabled) = service::account::find_user(&state.db, user_id)
        .await?
        .map_or((false, false), |user| (user.is_bot(), user.totp_enabled));
    tenant_access(state, user_id, is_bot, totp_enabled, tenant_id, project_id).await
}

/// 所属と 2FA の判定は `service::access::authorize_tenant` の 1 箇所にある。
/// ここは通ったときに Sentry へテナントを載せるだけ。
/// 一覧系 2 口（プロジェクト一覧・My Tasks）の客分への絞り込み開放は
/// `ensure_tenant_access_or_guest_scope` が別途担う。
async fn tenant_access(
    state: &AppState,
    user_id: Uuid,
    is_bot: bool,
    totp_enabled: bool,
    tenant_id: Uuid,
    project_id: Option<Uuid>,
) -> Result<(), AppError> {
    let subject = AccessSubject {
        user_id,
        is_bot,
        totp_enabled,
    };
    authorize_tenant(&state.db, subject, tenant_id, project_id).await?;
    sentry_context::set_tenant(tenant_id);
    Ok(())
}

/// テナントが 2FA を強制していれば、利用者が 2FA を満たすかを確かめる
/// （docs/dev/features/auth/2fa.md の「リクエストごとの判定」）。強制していないテナントでは DB を引かない。
///
/// BOT は強制の対象から外す。BOT は TOTP もパスキーも持てず（migration の制約と、登録が人の
/// セッション限りであるため）、セッションにも入れない。2FA は人の対話のサインインを守る物で、
/// BOT は PAT でしか入らない。BOT の PAT を発行できるのは 2FA を満たした人の Admin だけ
/// （`handlers::bots`）なので、強制の意図は発行の所で保たれる。人の PAT は従来どおり止める。
async fn ensure_tenant_2fa(
    state: &AppState,
    tenant: &tenants::Model,
    auth: &AuthUser,
) -> Result<(), AppError> {
    if !tenant.require_2fa || auth.is_bot {
        return Ok(());
    }
    if !user_satisfies_2fa_with(&state.db, auth.user_id, auth.totp_enabled).await? {
        return Err(AppError::ForbiddenDetail("2fa-setup-required".into()));
    }
    Ok(())
}

/// プロジェクト配下の口の入口。認証 → パス → PAT の束縛 → 所属と 2FA の順に通し、
/// 通ったときだけ検査済みの `service::access::ProjectAccess` を持って返る。
/// 認証は 1 要求に 1 回なので、これを取るハンドラーは `AuthUser` を別に取らず `auth` を使う。
/// 認可は本文の解釈と scope の検査より先になる。
pub struct ProjectAccess {
    pub auth: AuthUser,
    access: service::access::ProjectAccess,
}

impl Deref for ProjectAccess {
    type Target = service::access::ProjectAccess;

    fn deref(&self) -> &Self::Target {
        &self.access
    }
}

/// 構造体の `Path` は取らないパラメーターを読み飛ばすので、3 つ目以降がある口でも使える
#[derive(serde::Deserialize)]
struct ProjectPath {
    tenant_id: TenantId,
    project_id: ProjectId,
}

impl FromRequestParts<AppState> for ProjectAccess {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let auth = AuthUser::from_request_parts(parts, state)
            .await
            .map_err(IntoResponse::into_response)?;
        let Path(ProjectPath {
            tenant_id,
            project_id,
        }) = Path::<ProjectPath>::from_request_parts(parts, state)
            .await
            .map_err(IntoResponse::into_response)?;
        // 束縛の外なら DB を読まずに 403
        auth.ensure_token_binding(tenant_id.into(), Some(project_id.into()))
            .map_err(IntoResponse::into_response)?;
        let access = service::access::ProjectAccess::authorize(
            &state.db,
            auth.access_subject(),
            tenant_id,
            project_id,
        )
        .await
        .map_err(IntoResponse::into_response)?;
        sentry_context::set_tenant(tenant_id.into());
        Ok(Self { auth, access })
    }
}

/// 公開読み取りの口で、資格情報の失敗を区別して保持する。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadFailure {
    /// Authorization ヘッダーが重複・不正な形式・空の Bearer。
    MalformedAuthorization,
    /// Bearer トークンを検証できなかった（無効・期限切れ・束縛先なし・BOT の束縛不整合）。
    Bearer,
    /// セッションの利用者が存在しない・失効した。
    Session,
    /// 検証済みの半認証セッション（2FA 未完了）。
    HalfSession,
}

/// 公開対象の GET 用の資格情報。匿名相当と認証失敗を区別し、認証失敗で匿名に落とさない。
pub enum ReadCredentials {
    Authenticated(AuthUser),
    Anonymous { client_key: String },
    Failed(ReadFailure),
}

impl ReadCredentials {
    /// 表示用 ID を引く前に、認証失敗（401）と scope（403）だけを見る。
    /// 匿名はここで回数制限を数える（逆引きの 404 も上限に数えるため）。
    pub async fn check_read_preconditions(
        &self,
        state: &AppState,
        scopes: &[Scope],
    ) -> Result<(), AppError> {
        match self {
            Self::Authenticated(auth) => {
                for scope in scopes {
                    auth.require_scope(*scope)?;
                }
                Ok(())
            }
            Self::Failed(_) => Err(AppError::Unauthorized),
            Self::Anonymous { client_key } => {
                service::public_access::try_acquire_public_read(&state.redis_client, client_key)
                    .await
            }
        }
    }

    /// [`Self::check_read_preconditions`] で数え済みの要求向け: 匿名の回数制限を重ねて数えない。
    pub async fn authorize_read_scopes_prechecked(
        &self,
        state: &AppState,
        tenant_id: Uuid,
        project_id: Uuid,
        scopes: &[Scope],
        kind: service::access::ReadKind,
    ) -> Result<service::access::ProjectRead, AppError> {
        self.authorize_read_scopes_inner(state, tenant_id, project_id, scopes, kind, false)
            .await
    }

    /// 認証済みなら scope と束縛を確かめ、service の読み取り認可へ渡す。
    /// 匿名は回数制限を数えてから認可する。認証失敗は 401（匿名へ再送しない）。
    pub async fn authorize_read_scopes(
        &self,
        state: &AppState,
        tenant_id: Uuid,
        project_id: Uuid,
        scopes: &[Scope],
        kind: service::access::ReadKind,
    ) -> Result<service::access::ProjectRead, AppError> {
        self.authorize_read_scopes_inner(state, tenant_id, project_id, scopes, kind, true)
            .await
    }

    async fn authorize_read_scopes_inner(
        &self,
        state: &AppState,
        tenant_id: Uuid,
        project_id: Uuid,
        scopes: &[Scope],
        kind: service::access::ReadKind,
        count_anonymous: bool,
    ) -> Result<service::access::ProjectRead, AppError> {
        match self {
            Self::Authenticated(auth) => {
                for scope in scopes {
                    auth.require_scope(*scope)?;
                }
                auth.ensure_token_binding(tenant_id, Some(project_id))?;
                let read = service::access::authorize_project_read(
                    &state.db,
                    Some(auth.access_subject()),
                    tenant_id,
                    project_id,
                    kind,
                )
                .await?;
                sentry_context::set_tenant(tenant_id);
                Ok(read)
            }
            Self::Anonymous { client_key } => {
                if count_anonymous {
                    service::public_access::try_acquire_public_read(
                        &state.redis_client,
                        client_key,
                    )
                    .await?;
                }
                let read = service::access::authorize_project_read(
                    &state.db, None, tenant_id, project_id, kind,
                )
                .await?;
                sentry_context::set_tenant(tenant_id);
                Ok(read)
            }
            Self::Failed(_) => Err(AppError::Unauthorized),
        }
    }

    pub async fn authorize_read(
        &self,
        state: &AppState,
        tenant_id: Uuid,
        project_id: Uuid,
        scope: Scope,
        kind: service::access::ReadKind,
    ) -> Result<service::access::ProjectRead, AppError> {
        self.authorize_read_scopes(state, tenant_id, project_id, &[scope], kind)
            .await
    }
}

impl FromRequestParts<AppState> for ReadCredentials {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let client_key = ClientIp::from_request_parts(parts, state)
            .await
            .unwrap_or_else(|never| match never {})
            .rate_limit_key();
        let headers: Vec<_> = parts.headers.get_all(AUTHORIZATION).iter().collect();
        if headers.len() > 1 {
            return Ok(Self::Failed(ReadFailure::MalformedAuthorization));
        }
        if let Some(value) = headers.first() {
            let Ok(raw) = value.to_str() else {
                return Ok(Self::Failed(ReadFailure::MalformedAuthorization));
            };
            let Some(token) = raw.strip_prefix("Bearer ").map(str::trim) else {
                return Ok(Self::Failed(ReadFailure::MalformedAuthorization));
            };
            if token.is_empty() {
                return Ok(Self::Failed(ReadFailure::MalformedAuthorization));
            }
            let token = token.to_owned();
            let result = if token.starts_with(DEVICE_TOKEN_PREFIX) {
                device_token_user(state, &token).await
            } else if token.starts_with(ACCESS_TOKEN_PREFIX) {
                if parts.extensions.get::<McpAudience>().is_none() {
                    Err(AuthError::Unauthorized)
                } else {
                    match authenticate_access_token(&state.db, &state.settings, &token).await {
                        Ok(record) => personal_token_user(state, record).await,
                        Err(err) => Err(err),
                    }
                }
            } else {
                match authenticate_personal_token(
                    &state.db,
                    &state.settings.personal_token_secret,
                    &token,
                )
                .await
                {
                    Ok(record) => personal_token_user(state, record).await,
                    Err(err) => Err(err),
                }
            };
            return match result {
                Ok(auth) => {
                    sentry_context::set_user(auth.user_id);
                    if let AuthMethod::PersonalToken { tenant_ids, .. } = &auth.method
                        && let [tenant_id] = tenant_ids.as_slice()
                    {
                        sentry_context::set_tenant(*tenant_id);
                    }
                    Ok(Self::Authenticated(auth))
                }
                Err(AuthError::Suspended) => Err(AuthError::Suspended.into_response()),
                Err(AuthError::Internal(e)) => Err(AuthError::Internal(e).into_response()),
                // BOT の PAT 束縛不整合は AuthUser と同じく 403 のまま返す
                Err(AuthError::Forbidden) => Err(AuthError::Forbidden.into_response()),
                Err(_) => Ok(Self::Failed(ReadFailure::Bearer)),
            };
        }
        let session = match Session::from_request_parts(parts, state).await {
            Ok(session) => session,
            Err(_) => {
                return Err(
                    AuthError::Internal(anyhow::anyhow!("session layer missing")).into_response(),
                );
            }
        };
        let Some(user_id) = session.get::<Uuid>("user_id") else {
            return Ok(Self::Anonymous { client_key });
        };
        let issued_at_ms = session.get::<i64>("issued_at_ms").unwrap_or(0);
        let user = match service::account::find_user(&state.db, user_id).await {
            Ok(Some(user)) => user,
            Ok(None) => {
                return Ok(Self::Failed(if session_is_half_authed(&session) {
                    ReadFailure::HalfSession
                } else {
                    ReadFailure::Session
                }));
            }
            Err(err) => return Err(AuthError::Internal(err.into()).into_response()),
        };
        if user.is_bot() || user.is_suspended {
            return Err(AuthError::Suspended.into_response());
        }
        if let Some(revoked_at) = user.sessions_revoked_at
            && issued_at_ms < revoked_at.timestamp_millis()
        {
            return Ok(Self::Failed(if session_is_half_authed(&session) {
                ReadFailure::HalfSession
            } else {
                ReadFailure::Session
            }));
        }
        if session_is_half_authed(&session) {
            // 検証済みの半認証（利用者あり・停止なし・失効なし）は匿名相当として扱う。
            // 検証に失敗した半認証は上の分岐で Failed(HalfSession) になる。
            sentry_context::set_user(user.id);
            return Ok(Self::Anonymous { client_key });
        }
        sentry_context::set_user(user.id);
        Ok(Self::Authenticated(AuthUser {
            user_id: user.id,
            username: user.username,
            method: AuthMethod::Session,
            is_bot: false,
            totp_enabled: user.totp_enabled,
        }))
    }
}

/// 認証任意（未認証は `None`）。コンテンツ配信などで使用。
pub struct OptionalAuthUser(pub Option<AuthUser>);

impl FromRequestParts<AppState> for OptionalAuthUser {
    type Rejection = AuthError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        match AuthUser::from_request_parts(parts, state).await {
            Ok(auth) => Ok(OptionalAuthUser(Some(auth))),
            // 半認証セッションは未認証扱い（Drive 等の Optional エンドポイントで 403 にしない）
            Err(AuthError::Unauthorized) | Err(AuthError::Forbidden) => Ok(OptionalAuthUser(None)),
            Err(e) => Err(e),
        }
    }
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = AuthError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let auth = authenticate(parts, state).await?;
        sentry_context::set_user(auth.user_id);
        // 束縛が 1 件の PAT だけは、ここで載せられる。複数のときと他の認証方式は、
        // アクセスを確かめる時点（`has_tenant_access` など）で要求のテナントを載せる
        if let AuthMethod::PersonalToken { tenant_ids, .. } = &auth.method
            && let [tenant_id] = tenant_ids.as_slice()
        {
            sentry_context::set_tenant(*tenant_id);
        }
        Ok(auth)
    }
}

async fn authenticate(parts: &mut Parts, state: &AppState) -> Result<AuthUser, AuthError> {
    if let Some(token) = bearer_token_from_parts(parts)
        && token.starts_with(DEVICE_TOKEN_PREFIX)
    {
        device_token_user(state, &token).await
    } else if let Some(token) = bearer_token_from_parts(parts)
        && token.starts_with(ACCESS_TOKEN_PREFIX)
    {
        // OAuth のアクセストークンは MCP の入口宛てに発行する。目印の無い要求
        // （外から来た `/v1/*`）では通さない
        if parts.extensions.get::<McpAudience>().is_none() {
            return Err(AuthError::Unauthorized);
        }
        let record = authenticate_access_token(&state.db, &state.settings, &token).await?;
        personal_token_user(state, record).await
    } else if let Some(token) = bearer_token_from_parts(parts) {
        let record =
            authenticate_personal_token(&state.db, &state.settings.personal_token_secret, &token)
                .await?;
        personal_token_user(state, record).await
    } else {
        let session = session_from_parts(parts, state).await?;
        if session_is_half_authed(&session) {
            return Err(AuthError::Forbidden);
        }
        let user = user_from_session(&session, state).await?;
        if !user.can_log_in() {
            return Err(AuthError::Suspended);
        }
        Ok(AuthUser {
            user_id: user.id,
            username: user.username,
            method: AuthMethod::Session,
            is_bot: false,
            totp_enabled: user.totp_enabled,
        })
    }
}

/// PAT の行か OAuth の許可の行（どちらも `personal_tokens`）から、認証済みの利用者を組み立てる。
/// 束縛・停止・BOT の検査と使用の記録は、両方で同じである。
async fn personal_token_user(
    state: &AppState,
    record: service::auth::PersonalTokenRecord,
) -> Result<AuthUser, AuthError> {
    // テナントの削除や一括失効で束縛が尽きたトークンは、行が残っていても使えない
    let tenant_ids = personal_token_tenant_ids(&state.db, record.id).await?;
    if tenant_ids.is_empty() {
        return Err(AuthError::Unauthorized);
    }
    let user = service::account::find_user(&state.db, record.user_id)
        .await?
        .ok_or(AuthError::Unauthorized)?;
    if user.is_suspended {
        return Err(AuthError::Suspended);
    }
    // BOT のトークンは、BOT の所属テナント 1 件だけに結び付く
    if user.is_bot() && user.bot_tenant_id.map(|id| vec![id]).as_ref() != Some(&tenant_ids) {
        return Err(AuthError::Forbidden);
    }
    let is_bot = user.is_bot();
    // 制限の有無は列で決める。行が 0 件（束縛先のプロジェクトが全部消えた）でも制限なしにしない
    let bound = if record.project_restricted {
        service::auth::personal_token_project_ids(&state.db, record.id).await?
    } else {
        Vec::new()
    };
    let allowed_project_ids = record.allowed_project_ids(bound);
    // すべての拒否を通った認証成功だけを使用として記録する（認可の 403 は使用に含む）
    service::auth::record_personal_token_use(&state.db, &record).await?;
    Ok(AuthUser {
        user_id: record.user_id,
        username: user.username,
        method: AuthMethod::PersonalToken {
            token_id: record.id,
            token_name: record.name,
            tenant_ids,
            allowed_project_ids,
            scopes: record.scopes,
            expires_at: record.expires_at,
        },
        is_bot,
        totp_enabled: user.totp_enabled,
    })
}

async fn device_token_user(state: &AppState, token: &str) -> Result<AuthUser, AuthError> {
    let record =
        authenticate_device_token(&state.db, &state.settings.personal_token_secret, token).await?;
    let user = service::account::find_user(&state.db, record.user_id)
        .await?
        .ok_or(AuthError::Unauthorized)?;
    if !user.can_log_in() {
        return Err(AuthError::Suspended);
    }
    // 交換中に全失効された場合も、コードの承認時刻を基準に端末を落とす。
    if let Some(revoked_at) = user.sessions_revoked_at
        && record.created_at <= revoked_at
    {
        return Err(AuthError::Unauthorized);
    }
    service::desktop_auth::record_device_token_use(&state.db, &record).await?;
    Ok(AuthUser {
        user_id: user.id,
        username: user.username,
        method: AuthMethod::DeviceToken {
            token_id: record.id,
        },
        is_bot: false,
        totp_enabled: user.totp_enabled,
    })
}

/// 半認証セッション専用（`POST /v1/auth/2fa/verify`）
pub struct HalfAuthedUser {
    pub user_id: Uuid,
}

impl FromRequestParts<AppState> for HalfAuthedUser {
    type Rejection = AuthError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if bearer_token_from_parts(parts).is_some() {
            return Err(AuthError::Forbidden);
        }
        let session = session_from_parts(parts, state).await?;
        if !session_is_half_authed(&session) {
            return Err(AuthError::Forbidden);
        }
        let user_id = session
            .get::<Uuid>("user_id")
            .ok_or(AuthError::Unauthorized)?;
        let issued_at_ms = session.get::<i64>("issued_at_ms").unwrap_or(0);
        let user = service::account::find_user(&state.db, user_id)
            .await?
            .ok_or(AuthError::Unauthorized)?;
        // Suspend before session-revocation so admin suspend still returns 403 on 2FA verify.
        if !user.can_log_in() {
            return Err(AuthError::Suspended);
        }
        if let Some(revoked_at) = user.sessions_revoked_at
            && issued_at_ms < revoked_at.timestamp_millis()
        {
            return Err(AuthError::Unauthorized);
        }
        sentry_context::set_user(user.id);
        Ok(HalfAuthedUser { user_id: user.id })
    }
}

/// ログイン済みセッション（半認証・完全認証どちらも可）。2FA セットアップ用。
pub struct LoggedInUser {
    pub user_id: Uuid,
}

impl FromRequestParts<AppState> for LoggedInUser {
    type Rejection = AuthError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if bearer_token_from_parts(parts).is_some() {
            return Err(AuthError::Forbidden);
        }
        let session = session_from_parts(parts, state).await?;
        let user = user_from_session(&session, state).await?;
        if !user.can_log_in() {
            return Err(AuthError::Suspended);
        }
        sentry_context::set_user(user.id);
        Ok(LoggedInUser { user_id: user.id })
    }
}

/// 管理者専用エクストラクタ（セッション認証のみ）
pub struct AdminUser {
    pub user_id: Uuid,
}

impl FromRequestParts<AppState> for AdminUser {
    type Rejection = AuthError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        // Bearer（PAT・Device Token）ではこのエンドポイント群を認証できない。無効なトークンは
        // AuthUser が 401 を返し、有効なものは認証方式の不一致として 403 にする
        // （Desktop は Device Token への 401 を失効とみなしてログアウトするため）。
        if bearer_token_from_parts(parts).is_some() {
            AuthUser::from_request_parts(parts, state).await?;
            return Err(AuthError::Forbidden);
        }
        let session = session_from_parts(parts, state).await?;
        if session_is_half_authed(&session) {
            return Err(AuthError::Forbidden);
        }
        let user = user_from_session(&session, state).await?;
        if !user.can_log_in() {
            return Err(AuthError::Suspended);
        }
        if !user.is_admin {
            return Err(AuthError::Forbidden);
        }
        sentry_context::set_user(user.id);
        Ok(AdminUser { user_id: user.id })
    }
}

/// 認証済みユーザーの DB レコード（ハンドラで毎回取得する必要なし）
pub struct CurrentUser(pub users::Model);

impl Deref for CurrentUser {
    type Target = users::Model;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl FromRequestParts<AppState> for CurrentUser {
    type Rejection = AuthError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        // Bearer（PAT・Device Token）ではこのエンドポイント群を認証できない。無効なトークンは
        // AuthUser が 401 を返し、有効なものは認証方式の不一致として 403 にする
        // （Desktop は Device Token への 401 を失効とみなしてログアウトするため）。
        if bearer_token_from_parts(parts).is_some() {
            AuthUser::from_request_parts(parts, state).await?;
            return Err(AuthError::Forbidden);
        }
        let session = session_from_parts(parts, state).await?;
        if session_is_half_authed(&session) {
            return Err(AuthError::Forbidden);
        }
        let user = user_from_session(&session, state).await?;
        if !user.can_log_in() {
            return Err(AuthError::Suspended);
        }
        sentry_context::set_user(user.id);
        Ok(CurrentUser(user))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(method: AuthMethod) -> AuthUser {
        AuthUser {
            user_id: Uuid::nil(),
            username: "u".into(),
            method,
            is_bot: false,
            totp_enabled: false,
        }
    }

    fn pat() -> AuthMethod {
        AuthMethod::PersonalToken {
            token_id: Uuid::nil(),
            token_name: "t".into(),
            tenant_ids: vec![Uuid::nil()],
            allowed_project_ids: None,
            scopes: entity::scopes::ScopeList(vec![Scope::Api]),
            expires_at: None,
        }
    }

    /// 人の操作は `user`、PAT は `api`。MCP の目印があれば方式によらず `mcp`
    #[test]
    fn task_created_via_follows_auth_method_and_mcp_mark() {
        let device = || AuthMethod::DeviceToken {
            token_id: Uuid::nil(),
        };
        assert_eq!(
            user(AuthMethod::Session).task_created_via(false),
            TaskCreatedVia::User
        );
        assert_eq!(user(device()).task_created_via(false), TaskCreatedVia::User);
        assert_eq!(user(pat()).task_created_via(false), TaskCreatedVia::Api);
        assert_eq!(user(pat()).task_created_via(true), TaskCreatedVia::Mcp);
        assert_eq!(
            user(AuthMethod::Session).task_created_via(true),
            TaskCreatedVia::Mcp
        );
    }
}
