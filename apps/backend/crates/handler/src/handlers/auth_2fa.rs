use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use axum_session::Session;
use axum_session_redispool::SessionRedisPool;
use axum_valid::Valid;
use sea_orm::prelude::Uuid;

use crate::{
    AppState,
    error::AppError,
    error::ServerError,
    extractors::{AuthUser, HalfAuthedUser, LoggedInUser},
    openapi::{CrudErrors, SessionAuthErrors},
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
        SessionAuthErrors,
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
    mark_reauthed(&session);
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
    tag = "Tenants",
    summary = "テナント 2FA 強制ポリシー変更",
    request_body = Require2faPolicyRequest,
    responses(
        (status = 200, description = "更新後のテナント", body = TenantResponse),
        (status = 404, description = "テナントが見つかりません", body = ServerError),
        CrudErrors,
    )
)]
pub async fn set_tenant_require_2fa(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(tenant_id): Path<Uuid>,
    Valid(Json(payload)): Valid<Json<Require2faPolicyRequest>>,
) -> Result<Json<TenantResponse>, AppError> {
    auth.require_session()?;
    // 無効化は 2FA の無いオーナーの救済経路なので、オーナー専用の口の 2FA 判定を省く
    let tenant = auth
        .ensure_tenant_owner_skipping_2fa(&state, tenant_id)
        .await?;
    let updated =
        two_factor::set_tenant_require_2fa(&state.db, tenant, auth.user_id, payload.enabled)
            .await?;
    Ok(Json(TenantResponse::from_parts(updated, auth.user_id)))
}
