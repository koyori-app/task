use axum::{Json, extract::State, http::StatusCode};
use axum_session_redispool::SessionRedisPool;
use axum_valid::Valid;
use tracing::warn;

use crate::AppState;
use crate::extractors::CurrentUser;
use crate::openapi::{
    PasswordChangeErrors, PasswordResetCompleteErrors, PasswordResetRequestErrors,
    PasswordResetVerifyErrors, ServerError,
};
use job::{PasswordResetEmailJob, password_reset_email};
use payload::password_reset::*;
use service::auth::{AuthError, create_password_hash_async, verify_password_async};
use service::email::normalize_email;
use service::{account, password_attempts, password_reset, password_reset_log};

type AuthSession = axum_session::Session<SessionRedisPool>;

#[utoipa::path(
    post,
    path = "/password-reset/request",
    tag = "Auth",
    request_body = PasswordResetRequestBody,
    responses((status = 200, body = MessageResponse, description = "受け付けました"), PasswordResetRequestErrors)
)]
pub async fn password_reset_request(
    State(state): State<AppState>,
    Valid(Json(payload)): Valid<Json<PasswordResetRequestBody>>,
) -> Result<Json<MessageResponse>, AuthError> {
    let email = normalize_email(&payload.email);
    if !password_reset::try_acquire_rate_limit(&state.redis_client, &email)
        .await
        .map_err(AuthError::Internal)?
    {
        return Err(AuthError::TooManyRequests);
    }
    if let Some(user) = account::find_user_by_email(&state.db, &email).await? {
        if user.is_bot() || user.is_suspended {
            return Ok(Json(MessageResponse {
                message: "入力されたメールアドレスにリセットリンクを送信しました（登録済みの場合）"
                    .into(),
            }));
        }
        if let Err(e) = password_reset_email::enqueue(
            state.password_reset_email_storage.as_ref(),
            PasswordResetEmailJob::new(user.id, email),
        )
        .await
        {
            warn!(user_id = %user.id, error = ?e, "password reset email enqueue failed");
        } else {
            password_reset_log::email_queued(user.id);
        }
    }
    Ok(Json(MessageResponse {
        message: "入力されたメールアドレスにリセットリンクを送信しました（登録済みの場合）".into(),
    }))
}

#[utoipa::path(
    post,
    path = "/password-reset/verify",
    tag = "Auth",
    request_body = PasswordResetVerifyBody,
    responses((status = 200, description = "トークンは有効"), PasswordResetVerifyErrors, crate::openapi::InvalidInputError)
)]
pub async fn password_reset_verify(
    State(state): State<AppState>,
    Valid(Json(payload)): Valid<Json<PasswordResetVerifyBody>>,
) -> Result<StatusCode, AuthError> {
    let user_id = password_reset::lookup_token_user_id(&state.redis_client, &payload.token)
        .await
        .map_err(AuthError::Internal)?
        .ok_or(AuthError::PasswordResetTokenNotFound)?;
    password_reset::ensure_reset_target(&state.db, user_id).await?;
    Ok(StatusCode::OK)
}

#[utoipa::path(
    post,
    path = "/password-reset/complete",
    tag = "Auth",
    request_body = PasswordResetCompleteBody,
    responses((status = 200, body = MessageResponse, description = "パスワードを再設定しました"), (status = 400, description = "トークンが無効か期限切れです（ServerError）。入力の検証の失敗は検証エラーのテキスト", content((String = "text/plain"), (ServerError = "application/json"))), PasswordResetCompleteErrors)
)]
pub async fn password_reset_complete(
    State(state): State<AppState>,
    Valid(Json(payload)): Valid<Json<PasswordResetCompleteBody>>,
) -> Result<Json<MessageResponse>, AuthError> {
    // lookup（消費しない）で無効なトークンをハッシュの前に弾く。消費は users の行ロックを
    // 持ったままコミットの直前に行う。同時リクエストは行ロックで直列になり、消費できた 1 件だけが
    // コミットする。消費より前の失敗ではトークンが残るので、同じトークンで再試行できる。
    let user_id = password_reset::lookup_token_user_id(&state.redis_client, &payload.token)
        .await
        .map_err(AuthError::Internal)?
        .ok_or(AuthError::InvalidPasswordResetToken)?;
    let password_hash = create_password_hash_async(payload.new_password.clone()).await?;

    let detached = password_reset::complete_reset(
        &state.db,
        &state.redis_client,
        &state.oauth_settings,
        &payload.token,
        user_id,
        password_hash,
    )
    .await?;
    if detached > 0 {
        tracing::info!(user_id = %user_id, detached, "password reset detached oauth connections");
    }

    password_reset_log::reset_completed(user_id);
    Ok(Json(MessageResponse {
        message: "パスワードをリセットしました。再度ログインしてください。".into(),
    }))
}

#[utoipa::path(
    post,
    path = "/password/change",
    tag = "Auth",
    request_body = PasswordChangeBody,
    responses((status = 200, body = MessageResponse, description = "パスワードを変更しました"), (status = 400, description = "現在のパスワードが違うか、パスワードが未設定です（ServerError）。入力の検証の失敗は検証エラーのテキスト", content((String = "text/plain"), (ServerError = "application/json"))), PasswordChangeErrors)
)]
pub async fn password_change(
    session: AuthSession,
    State(state): State<AppState>,
    user: CurrentUser,
    Valid(Json(payload)): Valid<Json<PasswordChangeBody>>,
) -> Result<Json<MessageResponse>, AuthError> {
    let current_hash = user
        .password_hash
        .clone()
        .ok_or(AuthError::PasswordNotSet)?;
    password_attempts::reserve_password_check(&state.redis_client, user.id).await?;
    if !verify_password_async(payload.current_password, Some(current_hash)).await? {
        return Err(AuthError::InvalidCurrentPassword);
    }
    password_attempts::clear_password_checks(&state.redis_client, user.id).await?;
    let user_id = user.id;
    let password_hash = create_password_hash_async(payload.new_password).await?;
    password_reset::change_password(&state.db, user.0, password_hash).await?;
    session.remove("user_id");
    session.remove("issued_at_ms");
    password_reset_log::password_changed(user_id);
    Ok(Json(MessageResponse {
        message: "パスワードを変更しました。再度ログインしてください。".into(),
    }))
}
