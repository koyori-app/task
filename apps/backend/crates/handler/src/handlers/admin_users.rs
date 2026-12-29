//! 管理者専用 — ユーザー管理 API（`/v1/admin/users`）

use crate::AppState;
use crate::client_ip::ClientIp;
use crate::error::{AppError, ServerError};
use crate::extractors::AdminUser;
use crate::handlers::admin_audit::record_audit;
use crate::openapi::{BadInputErrors, CrudErrors, InvalidInputError};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use axum_valid::Valid;
use payload::admin_users::*;
use payload::users::UserResponse;
use service::auth::generate_email_verification_token;
use service::email::normalize_email;
use service::password_reset;
use service::password_reset_email_delivery;
use uuid::Uuid;

// 本体は service にある。統合テストがこのパスで使う
pub use service::admin_users::ensure_not_last_admin;

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    tag = "Admin Users",
    summary = "全ユーザー一覧",
    responses(
        (status = 200, description = "ユーザー一覧", body = [UserResponse]),
        CrudErrors,
    )
)]
pub async fn list_users(
    State(state): State<AppState>,
    _admin: AdminUser,
) -> Result<Json<Vec<UserResponse>>, AppError> {
    let list = service::admin_users::list_users(&state.db).await?;
    Ok(Json(list.into_iter().map(Into::into).collect()))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/",
    tag = "Admin Users",
    summary = "ユーザー作成（管理者）",
    request_body = AdminCreateUserRequest,
    responses(
        (status = 201, description = "作成されたユーザー", body = UserResponse),
        (status = 409, description = "メールアドレスがすでに使われている", body = ServerError),
        CrudErrors,
        BadInputErrors,
    )
)]
pub async fn create_user(
    State(state): State<AppState>,
    admin: AdminUser,
    headers: HeaderMap,
    client_ip: ClientIp,
    Valid(Json(payload)): Valid<Json<AdminCreateUserRequest>>,
) -> Result<(StatusCode, Json<UserResponse>), AppError> {
    let model = service::admin_users::create_user(&state.db, payload).await?;

    record_audit(
        &state.db,
        admin.user_id,
        "user.create",
        "user",
        &model.id.to_string(),
        None,
        Some(serde_json::json!({
            "email": model.email,
            "is_admin": model.is_admin,
        })),
        &headers,
        &client_ip,
    )
    .await?;

    Ok((StatusCode::CREATED, Json(model.into())))
}

#[axum::debug_handler]
#[utoipa::path(
    patch,
    path = "/{id}",
    tag = "Admin Users",
    params(("id" = Uuid, Path, description = "対象ユーザーの ID")),
    summary = "ユーザー更新（is_admin / is_suspended）",
    request_body = AdminUpdateUserRequest,
    responses(
        (status = 200, description = "更新後のユーザー", body = UserResponse),
        CrudErrors,
    )
)]
pub async fn update_user(
    State(state): State<AppState>,
    admin: AdminUser,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    client_ip: ClientIp,
    Valid(Json(payload)): Valid<Json<AdminUpdateUserRequest>>,
) -> Result<Json<UserResponse>, AppError> {
    let service::admin_users::UpdatedUser {
        model,
        before_admin,
        before_suspended,
    } = service::admin_users::update_user(
        &state.db,
        admin.user_id,
        id,
        payload.is_admin,
        payload.is_suspended,
    )
    .await?;

    if let Some(is_admin) = payload.is_admin
        && is_admin != before_admin
    {
        let action = if is_admin {
            "user.admin.grant"
        } else {
            "user.admin.revoke"
        };
        record_audit(
            &state.db,
            admin.user_id,
            action,
            "user",
            &id.to_string(),
            None,
            Some(serde_json::json!({ "before": before_admin, "after": is_admin })),
            &headers,
            &client_ip,
        )
        .await?;
    }

    if let Some(is_suspended) = payload.is_suspended
        && is_suspended != before_suspended
    {
        let action = if is_suspended {
            "user.suspend"
        } else {
            "user.unsuspend"
        };
        record_audit(
            &state.db,
            admin.user_id,
            action,
            "user",
            &id.to_string(),
            None,
            Some(serde_json::json!({ "before": before_suspended, "after": is_suspended })),
            &headers,
            &client_ip,
        )
        .await?;
    }

    Ok(Json(model.into()))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}",
    tag = "Admin Users",
    params(("id" = Uuid, Path, description = "対象ユーザーの ID")),
    summary = "ユーザー強制削除",
    responses(
        (status = 204, description = "削除完了"),
        CrudErrors,
    )
)]
pub async fn delete_user(
    State(state): State<AppState>,
    admin: AdminUser,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    client_ip: ClientIp,
) -> Result<StatusCode, AppError> {
    let user = service::admin_users::delete_user(&state.db, admin.user_id, id).await?;

    record_audit(
        &state.db,
        admin.user_id,
        "user.delete",
        "user",
        &id.to_string(),
        None,
        Some(serde_json::json!({ "email": user.email })),
        &headers,
        &client_ip,
    )
    .await?;
    // 削除は確定済み。画像を消せなければ 500 を返し、強制削除をやり直せば削除待ちのキーを消し直す
    service::admin_users::purge_deleted_avatars(&state.db, state.storage.as_ref(), id).await?;

    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{id}/auth-methods",
    tag = "Admin Users",
    params(("id" = Uuid, Path, description = "対象ユーザーの ID")),
    summary = "対象ユーザーの認証方法（パスキー・OAuth 連携）",
    responses(
        (status = 200, description = "秘密値を含まない認証方法の一覧", body = AdminAuthMethodsResponse),
        CrudErrors,
    )
)]
pub async fn get_auth_methods(
    State(state): State<AppState>,
    _admin: AdminUser,
    Path(id): Path<Uuid>,
) -> Result<Json<AdminAuthMethodsResponse>, AppError> {
    let (passkeys, oauth) = service::admin_users::auth_methods(&state.db, id).await?;
    let passkeys = passkeys
        .into_iter()
        .map(|p| AdminPasskeyItem {
            id: p.id,
            name: p.name,
            created_at: p.created_at.to_rfc3339(),
            last_used_at: p.last_used_at.map(|t| t.to_rfc3339()),
        })
        .collect();
    let oauth = oauth
        .into_iter()
        .map(|c| AdminOAuthItem {
            provider: c.provider,
            provider_login: c.provider_login,
            provider_email: c.provider_email,
            instance_url: c.instance_url,
            created_at: c.created_at.to_rfc3339(),
        })
        .collect();
    Ok(Json(AdminAuthMethodsResponse { passkeys, oauth }))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/password-reset",
    tag = "Admin Users",
    params(("id" = Uuid, Path, description = "対象ユーザーの ID")),
    summary = "パスワードリセットリンク生成・送信",
    request_body = AdminPasswordResetRequest,
    responses(
        (status = 200, description = "リセットメール送信", body = AdminPasswordResetResponse),
        (status = 409, description = "同じ宛先へリセットメールを続けて送ろうとした", body = ServerError),
        CrudErrors,
        InvalidInputError,
    )
)]
pub async fn password_reset(
    State(state): State<AppState>,
    admin: AdminUser,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    client_ip: ClientIp,
    Valid(Json(payload)): Valid<Json<AdminPasswordResetRequest>>,
) -> Result<Json<AdminPasswordResetResponse>, AppError> {
    let user = service::admin_users::find_human_user(&state.db, id).await?;

    let send_to = payload
        .send_to
        .as_ref()
        .map(|e| normalize_email(e))
        .unwrap_or_else(|| user.email.clone());

    if !password_reset::try_acquire_rate_limit(&state.redis_client, &send_to)
        .await
        .map_err(AppError::Internal)?
    {
        return Err(AppError::Conflict);
    }

    let token = generate_email_verification_token();
    password_reset::store_token(&state.redis_client, id, &token)
        .await
        .map_err(AppError::Internal)?;

    password_reset_email_delivery::send_password_reset_email(
        &state.smtp_client,
        &send_to,
        &state.settings,
        &token,
    )
    .await
    .map_err(AppError::Internal)?;

    record_audit(
        &state.db,
        admin.user_id,
        "user.password_reset",
        "user",
        &id.to_string(),
        None,
        Some(serde_json::json!({ "reset_email": send_to })),
        &headers,
        &client_ip,
    )
    .await?;

    Ok(Json(AdminPasswordResetResponse {
        message: "パスワードリセットメールを送信しました".into(),
    }))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/reset-2fa",
    tag = "Admin Users",
    params(("id" = Uuid, Path, description = "対象ユーザーの ID")),
    summary = "2FA 強制リセット",
    responses(
        (status = 204, description = "2FA リセット完了"),
        CrudErrors,
    )
)]
pub async fn reset_2fa(
    State(state): State<AppState>,
    admin: AdminUser,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    client_ip: ClientIp,
) -> Result<StatusCode, AppError> {
    service::admin_users::reset_2fa(&state.db, id).await?;

    record_audit(
        &state.db,
        admin.user_id,
        "user.2fa.reset",
        "user",
        &id.to_string(),
        None,
        None,
        &headers,
        &client_ip,
    )
    .await?;

    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}/passkeys/{passkey_id}",
    // passkeys::delete_passkey と関数名が同じなため operationId を明示して重複を避ける
    operation_id = "delete_admin_user_passkey",
    tag = "Admin Users",
    params(("id" = Uuid, Path, description = "対象ユーザーの ID"), ("passkey_id" = Uuid, Path, description = "パスキーの ID")),
    summary = "パスキー強制削除",
    responses(
        (status = 204, description = "削除完了"),
        CrudErrors,
    )
)]
pub async fn delete_passkey(
    State(state): State<AppState>,
    admin: AdminUser,
    Path((id, passkey_id)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    client_ip: ClientIp,
) -> Result<StatusCode, AppError> {
    service::admin_users::delete_passkey(&state.db, id, passkey_id).await?;

    record_audit(
        &state.db,
        admin.user_id,
        "user.passkey.delete",
        "user",
        &id.to_string(),
        None,
        Some(serde_json::json!({ "passkey_id": passkey_id })),
        &headers,
        &client_ip,
    )
    .await?;

    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}/oauth/{provider}",
    tag = "Admin Users",
    params(("id" = Uuid, Path, description = "対象ユーザーの ID"), ("provider" = String, Path, description = "OAuth プロバイダー名")),
    summary = "OAuth 連携強制解除",
    responses(
        (status = 204, description = "解除完了"),
        CrudErrors,
    )
)]
pub async fn delete_oauth(
    State(state): State<AppState>,
    admin: AdminUser,
    Path((id, provider)): Path<(Uuid, String)>,
    headers: HeaderMap,
    client_ip: ClientIp,
) -> Result<StatusCode, AppError> {
    service::admin_users::delete_oauth(&state.db, id, &provider).await?;

    record_audit(
        &state.db,
        admin.user_id,
        "user.oauth.disconnect",
        "user",
        &id.to_string(),
        None,
        Some(serde_json::json!({ "provider": provider })),
        &headers,
        &client_ip,
    )
    .await?;

    Ok(StatusCode::NO_CONTENT)
}
