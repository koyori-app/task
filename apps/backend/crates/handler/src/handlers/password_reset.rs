use axum::{Json, extract::State, http::StatusCode};
use axum_session_redispool::SessionRedisPool;
use axum_valid::Valid;
use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, Condition, EntityTrait, QueryFilter,
    TransactionTrait,
};
use tracing::warn;

use crate::AppState;
use crate::extractors::CurrentUser;
use crate::openapi::{
    PasswordChangeErrors, PasswordResetCompleteErrors, PasswordResetRequestErrors,
    PasswordResetVerifyErrors,
};
use entity::{oauth_connections, users};
use job::{PasswordResetEmailJob, password_reset_email};
use payload::password_reset::*;
use service::auth::{AuthError, create_password_hash_async, verify_password_async};
use service::email::normalize_email;
use service::{password_attempts, password_reset, password_reset_log};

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
    if let Some(user) = users::Entity::find()
        .filter(users::Column::Email.eq(&email))
        .one(&state.db)
        .await?
    {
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
    responses((status = 200, description = "トークンは有効"), PasswordResetVerifyErrors)
)]
pub async fn password_reset_verify(
    State(state): State<AppState>,
    Valid(Json(payload)): Valid<Json<PasswordResetVerifyBody>>,
) -> Result<StatusCode, AuthError> {
    let user_id = password_reset::lookup_token_user_id(&state.redis_client, &payload.token)
        .await
        .map_err(AuthError::Internal)?
        .ok_or(AuthError::PasswordResetTokenNotFound)?;
    let user = users::Entity::find_by_id(user_id)
        .one(&state.db)
        .await?
        .ok_or(AuthError::PasswordResetTokenNotFound)?;
    if user.is_bot() {
        return Err(AuthError::PasswordResetTokenNotFound);
    }
    Ok(StatusCode::OK)
}

#[utoipa::path(
    post,
    path = "/password-reset/complete",
    tag = "Auth",
    request_body = PasswordResetCompleteBody,
    responses((status = 200, body = MessageResponse, description = "パスワードを再設定しました"), PasswordResetCompleteErrors)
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

    let txn = state
        .db
        .begin()
        .await
        .map_err(|e| AuthError::Internal(e.into()))?;
    let user = users::Entity::find_by_id(user_id)
        .one(&txn)
        .await?
        .ok_or_else(|| AuthError::Internal(anyhow::anyhow!("user missing for token")))?;

    if user.is_bot() {
        return Err(AuthError::Forbidden);
    }
    let email_verified = user.email_verified;
    let mut active: users::ActiveModel = user.into();
    active.password_hash = Set(Some(password_hash));
    active.sessions_revoked_at = Set(Some(Utc::now().into()));
    active.update(&txn).await?;
    service::auth::revoke_user_personal_tokens(&txn, user_id).await?;
    // reset の mail を受けた者が、この利用者の持ち主である。出所の確かでない OAuth の連携は外す:
    // email の確認がまだの利用者の連携は全て、確認済みの利用者でも許可の一覧に無い instance の
    // gitlab_selfhosted の連携。外した連携は、ログインした後に結び直せる
    let detached = oauth_connections::Entity::delete_many()
        .filter(oauth_connections::Column::UserId.eq(user_id))
        .filter(unconfirmed_connections(&state, email_verified))
        .exec(&txn)
        .await?
        .rows_affected;

    // 消費できなければ txn を drop してロールバックする。消費の後にコミットが失敗すると、
    // パスワードは変わらずトークンだけが失効する（利用者はリセットメールを取り直す）。
    let consumed_id = password_reset::consume_token(&state.redis_client, &payload.token)
        .await
        .map_err(AuthError::Internal)?
        .ok_or(AuthError::InvalidPasswordResetToken)?;
    if consumed_id != user_id {
        return Err(AuthError::Internal(anyhow::anyhow!(
            "token user_id mismatch"
        )));
    }
    txn.commit()
        .await
        .map_err(|e| AuthError::Internal(e.into()))?;
    if detached > 0 {
        tracing::info!(user_id = %user_id, detached, "password reset detached oauth connections");
    }

    password_reset_log::reset_completed(user_id);
    Ok(Json(MessageResponse {
        message: "パスワードをリセットしました。再度ログインしてください。".into(),
    }))
}

/// password reset で外す OAuth の連携の条件。
fn unconfirmed_connections(state: &AppState, email_verified: bool) -> Condition {
    if !email_verified {
        return Condition::all();
    }
    let settings = &state.oauth_settings;
    let outside = |provider: &str, allowed: Vec<String>| {
        Condition::all()
            .add(oauth_connections::Column::Provider.eq(provider))
            .add(
                Condition::any()
                    .add(oauth_connections::Column::InstanceUrl.is_null())
                    .add(oauth_connections::Column::InstanceUrl.is_not_in(allowed)),
            )
    };
    Condition::any()
        .add(outside(
            "gitlab_selfhosted",
            settings
                .gitlab_selfhosted_instances
                .iter()
                .map(|instance| instance.url.clone())
                .collect(),
        ))
        .add(outside(
            "forgejo",
            settings
                .forgejo_instances
                .iter()
                .map(|instance| instance.url.clone())
                .collect(),
        ))
}

#[utoipa::path(
    post,
    path = "/password/change",
    tag = "Auth",
    request_body = PasswordChangeBody,
    responses((status = 200, body = MessageResponse, description = "パスワードを変更しました"), PasswordChangeErrors)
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
    let mut active: users::ActiveModel = user.0.into();
    active.password_hash = Set(Some(password_hash));
    active.sessions_revoked_at = Set(Some(Utc::now().into()));

    let txn = state
        .db
        .begin()
        .await
        .map_err(|e| AuthError::Internal(e.into()))?;
    active.update(&txn).await?;
    service::auth::revoke_user_personal_tokens(&txn, user_id).await?;
    txn.commit()
        .await
        .map_err(|e| AuthError::Internal(e.into()))?;
    session.remove("user_id");
    session.remove("issued_at_ms");
    password_reset_log::password_changed(user_id);
    Ok(Json(MessageResponse {
        message: "パスワードを変更しました。再度ログインしてください。".into(),
    }))
}
