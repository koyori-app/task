use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use axum_session::Session;
use axum_session_redispool::SessionRedisPool;
use axum_valid::Valid;
use sea_orm::prelude::Uuid;

use crate::AppState;
use crate::auth_helpers::require_tenant_admin;
use crate::client_ip::ClientIp;
use crate::error::AppError;
use crate::extractors::{AuthMethod, AuthUser, has_tenant_access};
use crate::handlers::admin_audit::audit_origin;
use crate::openapi::{BadInputErrors, CrudErrors, PersonalTokenAuthErrors, SessionAuthErrors};
use entity::scopes::ScopeList;
use payload::personal_tokens::*;
use service::auth;
use service::auth::AuthError;
use service::personal_tokens;

/// 利用者が、選んだテナントにトークンを結び付けられるかを確かめ、重複を落とした一覧を返す
/// （順序は保つ）。PAT の発行と、MCP の OAuth の同意・コードの交換が同じ規則で使う。
///
/// 条件は、選んだ各テナントに所属していること（オーナー・Admin・Member・Viewer）と、
/// テナントの 2FA の強制だけである。ロールで scope は絞らない。届く範囲は、要求のたびに
/// scope・束縛・本人の今のロールで決まる
/// （docs/dev/design/personal-access-tokens-authz.md の発行の認可）。
/// 1 件でも通らなければ全体を拒否する。
pub(crate) async fn ensure_can_bind_tenants(
    state: &AppState,
    user_id: Uuid,
    tenant_ids: &[Uuid],
) -> Result<Vec<Uuid>, AppError> {
    let mut seen = std::collections::HashSet::new();
    let tenant_ids: Vec<Uuid> = tenant_ids
        .iter()
        .copied()
        .filter(|id| seen.insert(*id))
        .collect();
    for &tenant_id in &tenant_ids {
        has_tenant_access(state, user_id, tenant_id, None).await?;
    }
    Ok(tenant_ids)
}

#[axum::debug_handler(state = AppState)]
#[utoipa::path(
    get,
    path = "/me",
    tag = "Personal Tokens",
    summary = "使用中のパーソナルアクセストークンを表示",
    security(("bearerAuth" = [])),
    responses(
        (
            status = 200,
            description = "Bearer 認証に使ったトークンと持ち主の識別情報",
            body = PersonalTokenIdentityResponse
        ),
        PersonalTokenAuthErrors,
    )
)]
pub async fn get_current_personal_token(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<PersonalTokenIdentityResponse>, AuthError> {
    let user = service::account::find_user(&state.db, auth.user_id)
        .await?
        .ok_or(AuthError::Unauthorized)?;
    personal_token_identity(auth, user.account_kind).await
}

async fn personal_token_identity(
    auth: AuthUser,
    account_kind: entity::users::AccountKind,
) -> Result<Json<PersonalTokenIdentityResponse>, AuthError> {
    let AuthMethod::PersonalToken {
        token_id,
        token_name,
        tenant_ids,
        allowed_project_ids,
        scopes,
        expires_at,
    } = auth.method
    else {
        return Err(AuthError::Unauthorized);
    };

    Ok(Json(PersonalTokenIdentityResponse {
        id: token_id,
        name: token_name,
        user_id: auth.user_id,
        username: auth.username,
        account_kind: account_kind.into(),
        // 旧 CLI 向け。複数のときに返すと、旧 CLI がその 1 つへ黙って書き込む
        tenant_id: match tenant_ids.as_slice() {
            [only] => Some(*only),
            _ => None,
        },
        tenant_ids,
        scopes: scopes.0.into_iter().map(Into::into).collect(),
        allowed_project_ids,
        expires_at: expires_at.map(|value| value.with_timezone(&chrono::Utc)),
    }))
}

#[cfg(test)]
mod identity_tests {
    use chrono::{Duration, Utc};
    use entity::scopes::{Scope, ScopeList};

    use super::*;

    fn personal_token_auth_in(
        tenant_ids: Vec<Uuid>,
        scopes: ScopeList,
        project_ids: Option<Vec<Uuid>>,
    ) -> AuthUser {
        AuthUser {
            user_id: Uuid::new_v4(),
            username: "automation".into(),
            method: AuthMethod::PersonalToken {
                token_id: Uuid::new_v4(),
                token_name: "review-bot".into(),
                tenant_ids,
                allowed_project_ids: project_ids,
                scopes,
                expires_at: Some((Utc::now() + Duration::days(30)).into()),
            },
            is_bot: false,
            totp_enabled: false,
        }
    }

    fn personal_token_auth(scopes: ScopeList, project_ids: Option<Vec<Uuid>>) -> AuthUser {
        personal_token_auth_in(vec![Uuid::new_v4()], scopes, project_ids)
    }

    #[tokio::test]
    async fn identity_requires_no_scope_and_reports_current_bounds() {
        let projects = vec![Uuid::new_v4()];
        let auth = personal_token_auth(ScopeList(vec![]), Some(projects.clone()));

        let Json(identity) = personal_token_identity(auth, entity::users::AccountKind::Human)
            .await
            .expect("PAT identity");

        assert_eq!(identity.name, "review-bot");
        assert_eq!(identity.username, "automation");
        assert!(identity.scopes.is_empty());
        assert_eq!(identity.allowed_project_ids, Some(projects));
        assert!(identity.expires_at.is_some());
    }

    #[tokio::test]
    async fn identity_reports_the_bound_tenant() {
        let tenant_id = Uuid::new_v4();
        let auth = personal_token_auth_in(vec![tenant_id], ScopeList(vec![]), None);

        let Json(identity) = personal_token_identity(auth, entity::users::AccountKind::Human)
            .await
            .expect("PAT identity");

        // 鍵だけ渡された者が行き先を知れるように、結び付いたテナントを返す
        assert_eq!(identity.tenant_ids, vec![tenant_id]);
        assert_eq!(identity.tenant_id, Some(tenant_id));
    }

    #[tokio::test]
    async fn identity_omits_the_legacy_tenant_id_for_several_tenants() {
        let tenants = vec![Uuid::new_v4(), Uuid::new_v4()];
        let auth = personal_token_auth_in(tenants.clone(), ScopeList(vec![]), None);

        let Json(identity) = personal_token_identity(auth, entity::users::AccountKind::Human)
            .await
            .expect("PAT identity");

        assert_eq!(identity.tenant_ids, tenants);
        assert_eq!(identity.tenant_id, None);
    }

    #[tokio::test]
    async fn identity_accepts_a_narrow_scope() {
        let auth = personal_token_auth(ScopeList(vec![Scope::ReadTask]), None);

        let Json(identity) = personal_token_identity(auth, entity::users::AccountKind::Human)
            .await
            .expect("PAT identity");

        assert_eq!(identity.scopes, vec![Scope::ReadTask]);
        assert_eq!(identity.allowed_project_ids, None);
    }

    #[tokio::test]
    async fn identity_rejects_a_session() {
        let auth = AuthUser {
            user_id: Uuid::new_v4(),
            username: "session-user".into(),
            method: AuthMethod::Session,
            is_bot: false,
            totp_enabled: false,
        };

        let error = personal_token_identity(auth, entity::users::AccountKind::Human)
            .await
            .expect_err("session must not use PAT identity");

        assert!(matches!(error, AuthError::Unauthorized));
    }
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    tag = "Personal Tokens",
    summary = "自分のパーソナルアクセストークンの一覧",
    responses(
        (
            status = 200,
            description = "取り消し済みを除く、自分が発行したトークンの一覧",
            body = Vec<PersonalTokenResponse>
        ),
        SessionAuthErrors,
    )
)]
pub async fn list_personal_tokens(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<Vec<PersonalTokenResponse>>, AppError> {
    auth.require_session()?;

    let resp = personal_tokens::list_active(&state.db, auth.user_id)
        .await?
        .into_iter()
        .map(|(token, tenant_ids, project_ids)| {
            PersonalTokenResponse::from_parts(token, tenant_ids, project_ids)
        })
        .collect();
    Ok(Json(resp))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/",
    tag = "Personal Tokens",
    summary = "パーソナルアクセストークンを発行",
    request_body = CreatePersonalTokenRequest,
    responses(
        (
            status = 201,
            description = "発行したトークンの情報（平文トークンはこの応答でのみ返却）",
            body = CreatePersonalTokenResponse
        ),
        SessionAuthErrors,
        // プロジェクトの指定（`project_ids: []` など）を service が JSON の 400 で拒む
        BadInputErrors,
    )
)]
pub async fn create_personal_token(
    State(state): State<AppState>,
    auth: AuthUser,
    Valid(Json(payload)): Valid<Json<CreatePersonalTokenRequest>>,
) -> Result<(StatusCode, Json<CreatePersonalTokenResponse>), AppError> {
    auth.require_session()?;
    let tenant_ids = ensure_can_bind_tenants(&state, auth.user_id, &payload.tenant_ids).await?;

    let secret = &state.settings.personal_token_secret;
    let (token_value, token_hash) =
        auth::generate_personal_token(secret).map_err(|e| AppError::Internal(e.into()))?;

    let (model, project_ids) = personal_tokens::create(
        &state.db,
        auth.user_id,
        payload.name,
        &token_value,
        token_hash,
        payload.expires_at,
        ScopeList(payload.scopes),
        &tenant_ids,
        payload.project_ids.as_deref(),
    )
    .await?;

    let mut tenant_ids = tenant_ids;
    tenant_ids.sort_unstable();
    let resp = CreatePersonalTokenResponse::new(token_value, model, tenant_ids, project_ids);
    Ok((StatusCode::CREATED, Json(resp)))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{id}",
    tag = "Personal Tokens",
    summary = "指定したトークンを参照",
    params(("id" = Uuid, Path, description = "トークンの識別子")),
    responses(
        (
            status = 200,
            description = "トークンの状態",
            body = PersonalTokenResponse
        ),
        CrudErrors,
    )
)]
pub async fn get_personal_token(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<PersonalTokenResponse>, AppError> {
    auth.require_session()?;
    let (token, tenant_ids, project_ids) =
        personal_tokens::get(&state.db, id, auth.user_id).await?;
    let resp = PersonalTokenResponse::from_parts(token, tenant_ids, project_ids);
    Ok(Json(resp))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}",
    tag = "Personal Tokens",
    summary = "指定したトークンを取り消し",
    params(("id" = Uuid, Path, description = "トークンの識別子")),
    responses(
        (status = 204, description = "取り消しました"),
        CrudErrors,
    )
)]
pub async fn revoke_personal_token(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    auth.require_session()?;
    personal_tokens::revoke(&state.db, id, auth.user_id).await?;

    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/revoke-all",
    tag = "Personal Tokens",
    summary = "テナントの束縛をすべてのトークンから外す（束縛が無くなったトークンは取り消す）",
    description = "オーナーとテナント Admin だけができる。直近の本人確認（再認証）が要る。無ければ 403（`reauth-required`）。強制下で 2FA を満たさなければ、オーナーも 403（`2fa-setup-required`）。",
    request_body = RevokeAllPersonalTokensRequest,
    responses(
        (status = 204, description = "取り消しました"),
        CrudErrors,
    )
)]
pub async fn revoke_all_personal_tokens(
    session: Session<SessionRedisPool>,
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    client_ip: ClientIp,
    Valid(Json(payload)): Valid<Json<RevokeAllPersonalTokensRequest>>,
) -> Result<StatusCode, AppError> {
    auth.require_recent_session(&state, &session)?;
    let tenant_id = payload.confirm_tenant_id;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;
    require_tenant_admin(&state.db, tenant_id, auth.user_id).await?;

    service::bots::revoke_all_tenant_tokens(
        &state.db,
        tenant_id,
        auth.user_id,
        audit_origin(&headers, &client_ip),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
