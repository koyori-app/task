use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use axum_session::Session;
use axum_session_redispool::SessionRedisPool;
use axum_valid::Valid;
use sea_orm::prelude::Uuid;

use crate::{
    AppState,
    auth_helpers::{require_tenant_admin, require_tenant_owner_id},
    client_ip::ClientIp,
    error::AppError,
    error::ServerError,
    extractors::{AuthUser, HalfAuthedUser, LoggedInUser},
    handlers::admin_audit::audit_origin,
    openapi::{BadInputErrors, CrudErrors, SessionAuthErrors},
};
use payload::auth_2fa::*;
use payload::tenants::TenantResponse;
use service::auth::AuthError;
use service::reauth::mark_reauthed;
use service::two_factor;

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/2fa/totp/setup",
    tag = "Auth",
    summary = "TOTP 2FA セットアップ開始",
    responses(
        (status = 200, description = "QR コード用データ", body = TotpSetupResponse),
        (status = 409, description = "2FA がすでに有効（`2fa-already-enabled`）", body = ServerError),
        SessionAuthErrors,
    )
)]
pub async fn totp_setup(
    State(state): State<AppState>,
    user: LoggedInUser,
) -> Result<Json<TotpSetupResponse>, AuthError> {
    let response = two_factor::start_totp_setup(&state.db, &state.settings, user.user_id).await?;
    Ok(Json(response))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/2fa/totp/verify-setup",
    tag = "Auth",
    summary = "TOTP 初回コード検証・有効化",
    request_body = TotpCodeRequest,
    responses(
        (status = 200, description = "リカバリーコード（初回のみ）", body = VerifySetupResponse),
        (status = 409, description = "2FA がすでに有効（`2fa-already-enabled`）", body = ServerError),
        SessionAuthErrors,
        BadInputErrors,
    )
)]
pub async fn totp_verify_setup(
    session: Session<SessionRedisPool>,
    State(state): State<AppState>,
    user: LoggedInUser,
    Valid(Json(payload)): Valid<Json<TotpCodeRequest>>,
) -> Result<Json<VerifySetupResponse>, AuthError> {
    let codes = two_factor::complete_totp_setup(
        &state.db,
        &state.redis_client,
        &state.settings,
        user.user_id,
        &payload.code,
    )
    .await?;
    session.set("half_authed", false);
    session.renew();

    Ok(Json(VerifySetupResponse {
        recovery_codes: codes,
    }))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/2fa/verify",
    tag = "Auth",
    summary = "ログイン後の TOTP / リカバリーコード検証",
    request_body = Verify2faRequest,
    responses(
        (status = 204, description = "完全認証に昇格"),
        SessionAuthErrors,
        BadInputErrors,
    )
)]
pub async fn verify_2fa(
    session: Session<SessionRedisPool>,
    State(state): State<AppState>,
    user: HalfAuthedUser,
    Valid(Json(payload)): Valid<Json<Verify2faRequest>>,
) -> Result<StatusCode, AuthError> {
    if payload.code.is_none() && payload.recovery_code.is_none() {
        return Err(AuthError::InvalidTwoFactorCode);
    }
    two_factor::verify_totp_or_recovery(
        &state.db,
        &state.redis_client,
        &state.settings,
        user.user_id,
        payload.code.as_deref(),
        payload.recovery_code.as_deref(),
    )
    .await?;
    session.set("half_authed", false);
    session.renew();
    // TOTP かリカバリーコードで本人と確かめた。登録の完了（totp_verify_setup）では立てない
    mark_reauthed(&session, user.user_id);
    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/2fa/totp",
    tag = "Auth",
    summary = "TOTP 2FA 無効化",
    request_body = Verify2faRequest,
    responses(
        (status = 204, description = "無効化完了"),
        SessionAuthErrors,
        BadInputErrors,
    )
)]
pub async fn delete_totp(
    State(state): State<AppState>,
    auth: AuthUser,
    Valid(Json(payload)): Valid<Json<Verify2faRequest>>,
) -> Result<StatusCode, AuthError> {
    auth.require_session().map_err(|_| AuthError::Forbidden)?;
    two_factor::disable_totp(
        &state.db,
        &state.redis_client,
        &state.settings,
        auth.user_id,
        payload.code.as_deref(),
        payload.recovery_code.as_deref(),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/2fa/recovery-codes/regenerate",
    tag = "Auth",
    summary = "リカバリーコード再生成",
    request_body = TotpCodeRequest,
    responses(
        (status = 200, description = "新しいリカバリーコード", body = VerifySetupResponse),
        SessionAuthErrors,
        BadInputErrors,
    )
)]
pub async fn regenerate_recovery_codes(
    State(state): State<AppState>,
    auth: AuthUser,
    Valid(Json(payload)): Valid<Json<TotpCodeRequest>>,
) -> Result<Json<VerifySetupResponse>, AuthError> {
    auth.require_session().map_err(|_| AuthError::Forbidden)?;
    let codes = two_factor::regenerate_recovery_codes(
        &state.db,
        &state.redis_client,
        &state.settings,
        auth.user_id,
        &payload.code,
    )
    .await?;
    Ok(Json(VerifySetupResponse {
        recovery_codes: codes,
    }))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{tenant_id}/require-2fa",
    params(("tenant_id" = Uuid, Path, description = "テナントID")),
    tag = "Tenants",
    summary = "テナント 2FA 強制ポリシー変更",
    description = "オーナーとテナント Admin だけができる。直近の本人確認（再認証）が要る。無ければ 403（`reauth-required`）。強制下で 2FA を満たさなければ、オーナーも 403（`2fa-setup-required`）。有効にするときは、強制の有無によらず本人の 2FA が要る。",
    request_body = Require2faPolicyRequest,
    responses(
        (status = 200, description = "更新後のテナント", body = TenantResponse),
        (status = 404, description = "テナントが見つかりません", body = ServerError),
        CrudErrors,
    )
)]
pub async fn set_tenant_require_2fa(
    session: Session<SessionRedisPool>,
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    client_ip: ClientIp,
    Path(tenant_id): Path<Uuid>,
    Valid(Json(payload)): Valid<Json<Require2faPolicyRequest>>,
) -> Result<Json<TenantResponse>, AppError> {
    auth.require_recent_session(&state, &session)?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;
    require_tenant_admin(&state.db, tenant_id, auth.user_id).await?;

    let updated = two_factor::set_tenant_require_2fa(
        &state.db,
        tenant_id,
        auth.user_id,
        payload.enabled,
        audit_origin(&headers, &client_ip),
    )
    .await?;
    // 操作したのが Admin でも、応答の `owner_id` はオーナーの ID
    let owner_id = require_tenant_owner_id(&state.db, tenant_id).await?;
    Ok(Json(TenantResponse::from_parts(updated, owner_id)))
}
