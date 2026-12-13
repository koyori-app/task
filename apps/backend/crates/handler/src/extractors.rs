use std::ops::Deref;

use axum::{
    extract::FromRequestParts,
    http::{header::AUTHORIZATION, request::Parts},
};
use axum_session_redispool::SessionRedisPool;
use sea_orm::{
    EntityTrait,
    prelude::{DateTimeWithTimeZone, Uuid},
};

use entity::{scopes::Scope, tenants, users};

use std::collections::HashSet;

use crate::auth_helpers::explicit_member_project_ids;
use crate::middlewares::sentry_context;
use crate::{AppState, error::AppError};
use service::access::{TenantAccessSnapshot, tenant_access_snapshot};
use service::auth::{
    AuthError, DEVICE_TOKEN_PREFIX, authenticate_device_token, authenticate_personal_token,
    personal_token_tenant_ids,
};
use service::login_session::user_satisfies_2fa_with;
use service::oauth_server::ACCESS_TOKEN_PREFIX;
use service::oauth_server::grant::authenticate_access_token;

type Session = axum_session::Session<SessionRedisPool>;

/// MCP の入口宛ての要求に付ける目印。`/mcp` の入口と、ツールの内向きの呼び出しだけが
/// 要求の extension に載せる。extension は外から偽装できないので、OAuth のアクセストークン
/// （MCP の入口宛てに発行したもの）を REST API へ直接は使えない。
#[derive(Clone, Copy)]
pub(crate) struct McpAudience;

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

    let user = users::Entity::find_by_id(user_id)
        .one(&state.db)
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
        expires_at: Option<DateTimeWithTimeZone>,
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
    /// PAT 管理 API などセッション専用エンドポイント向け。
    pub fn require_session(&self) -> Result<(), AppError> {
        match self.method {
            AuthMethod::Session => Ok(()),
            AuthMethod::PersonalToken { .. } | AuthMethod::DeviceToken { .. } => {
                Err(AppError::Forbidden)
            }
        }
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
        let tenant = self
            .ensure_tenant_owner_skipping_2fa(state, tenant_id)
            .await?;
        ensure_tenant_2fa(state, &tenant, self).await?;
        Ok(tenant)
    }

    /// `ensure_tenant_owner` から 2FA 強制の判定だけを除いたもの。
    /// 2FA の無いオーナーが強制を無効化できるようにする救済経路（`set_tenant_require_2fa`）専用。
    pub async fn ensure_tenant_owner_skipping_2fa(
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
        let tenant = tenants::Entity::find_by_id(tenant_id)
            .one(&state.db)
            .await?
            .ok_or(AppError::NotFound)?;
        let role = service::access::tenant_role(&state.db, tenant_id, self.user_id).await?;
        if !role.is_some_and(|role| role.is_owner()) {
            return Err(AppError::Forbidden);
        }
        sentry_context::set_tenant(tenant_id);
        Ok(tenant)
    }

    /// 所属判定（`ensure_tenant_access`）を通らずに通す口（ファイル本文の配信など）向け:
    /// テナントが 2FA を強制していれば、本人が 2FA を満たすかだけを確かめる。
    pub async fn ensure_tenant_2fa(
        &self,
        state: &AppState,
        tenant_id: Uuid,
    ) -> Result<(), AppError> {
        let tenant = tenants::Entity::find_by_id(tenant_id)
            .one(&state.db)
            .await?
            .ok_or(AppError::NotFound)?;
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
    let (is_bot, totp_enabled) = users::Entity::find_by_id(user_id)
        .one(&state.db)
        .await?
        .map_or((false, false), |user| (user.is_bot(), user.totp_enabled));
    tenant_access(state, user_id, is_bot, totp_enabled, tenant_id, project_id).await
}

/// セッションと PAT の双方が通る唯一の所属判定。所属と 2FA は
/// `tenant_access_snapshot` の 1 往復で取り、判定の順序はここで保つ。
///
/// project にだけ参加しテナントに参加しない客分（project-only guest）は、
/// 名指しされたプロジェクトの中だけ通る。名指しの無いテナント全体の口は従来どおり 403
/// （docs/dev/design/tenant-project-authz.md の「継承と明示」）。
/// 一覧系 2 口（プロジェクト一覧・My Tasks）の客分への絞り込み開放は
/// `ensure_tenant_access_or_guest_scope` が別途担う。
///
/// 所属があっても、テナントが 2FA を強制していて利用者が 2FA を満たさなければ 403
/// （`2fa-setup-required`）。強制前に得たセッション・PAT・Device Token もここで止める。
async fn tenant_access(
    state: &AppState,
    user_id: Uuid,
    is_bot: bool,
    totp_enabled: bool,
    tenant_id: Uuid,
    project_id: Option<Uuid>,
) -> Result<(), AppError> {
    let snapshot = tenant_access_snapshot(&state.db, user_id, tenant_id, project_id, totp_enabled)
        .await?
        .ok_or(AppError::NotFound)?;
    // 2FA は所属が決まった後に見る（無関係な利用者へテナントの強制設定を漏らさない）
    check_tenant_membership(&snapshot, user_id, project_id)?;
    if snapshot.require_2fa && !is_bot && !snapshot.satisfies_2fa {
        return Err(AppError::ForbiddenDetail("2fa-setup-required".into()));
    }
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

/// 所属判定（オーナー・テナントメンバー・客分）。順序と 403 / 404 の境界は従来と同じ。
fn check_tenant_membership(
    snapshot: &TenantAccessSnapshot,
    user_id: Uuid,
    project_id: Option<Uuid>,
) -> Result<(), AppError> {
    // 指定プロジェクトが要求のテナントに無ければ 404
    let project_in_tenant = || {
        snapshot
            .project
            .as_ref()
            .filter(|project| project.in_tenant)
            .ok_or(AppError::NotFound)
    };
    if snapshot.is_owner {
        if project_id.is_some() {
            project_in_tenant()?;
        }
        return Ok(());
    }

    // テナントに入れるのはメンバーだけ。プロジェクト単位の絞り込みはその内側で行う。
    // この 403 だけ理由を名指しする: メンバー行が無い状態は、データ側の
    // 不整合 (tenant_members の欠落) でも起きるため、一般の 403
    // (プロジェクト非公開・スコープ不足) と見分けられないと「PAT が全 API で 403」の
    // 原因へ利用者が辿り着けない。権限は一切広げない — status は 403 のまま、body の
    // message だけを tenant-membership-missing にする
    if !snapshot.is_tenant_member {
        // project-only の客分: テナントに行が無くても、名指しされたプロジェクトの
        // `project_members` に明示指定があればそのプロジェクトの中だけ通す。
        // 「メンバー未指定＝テナント全体に開放」の規則はテナントメンバー限りなので
        // 公開規則ではなく明示指定だけを見る。個人プロジェクト（Inbox）の自動生成行は
        // 客分の口にならない（`is_shared_project_explicit_member` の doc）。
        // 存在探りを許さないため、明示指定の確認をプロジェクト実在確認より先に行う
        // （無関係な利用者への応答は従来どおり 403 のまま変わらない）
        if project_id.is_some()
            && snapshot
                .project
                .as_ref()
                .is_some_and(|project| project.is_shared_explicit_member())
        {
            project_in_tenant()?;
            return Ok(());
        }
        return Err(AppError::ForbiddenDetail(
            "tenant-membership-missing".into(),
        ));
    }

    if project_id.is_none() {
        return Ok(());
    }
    if project_in_tenant()?.tenant_member_can_enter(user_id) {
        Ok(())
    } else {
        Err(AppError::Forbidden)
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
        if user.is_bot() || user.is_suspended {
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
    let user = users::Entity::find_by_id(record.user_id)
        .one(&state.db)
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
    let allowed_project_ids = match record.allowed_project_ids.as_ref() {
        None => None,
        Some(v) => entity::personal_tokens::parse_allowed_project_ids(v).map_err(|e| {
            AuthError::Internal(anyhow::anyhow!("allowed_project_ids parse error: {e}"))
        })?,
    };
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
    let user = users::Entity::find_by_id(record.user_id)
        .one(&state.db)
        .await?
        .ok_or(AuthError::Unauthorized)?;
    if user.is_bot() || user.is_suspended {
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
        let user = users::Entity::find_by_id(user_id)
            .one(&state.db)
            .await?
            .ok_or(AuthError::Unauthorized)?;
        // Suspend before session-revocation so admin suspend still returns 403 on 2FA verify.
        if user.is_bot() || user.is_suspended {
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
        if user.is_bot() || user.is_suspended {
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
        if user.is_bot() || user.is_suspended {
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
        if user.is_bot() || user.is_suspended {
            return Err(AuthError::Suspended);
        }
        sentry_context::set_user(user.id);
        Ok(CurrentUser(user))
    }
}
