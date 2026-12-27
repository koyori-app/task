use axum::{
    Json,
    extract::{Multipart, State, multipart::MultipartError},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use axum_session::Session;
use axum_session_redispool::SessionRedisPool;
use axum_valid::Valid;

use crate::extractors::{AuthUser, CurrentUser, LoggedInUser};
use crate::openapi::{
    CredentialErrors, InvalidInputError, RegisterErrors, ResendVerificationErrors,
    SessionAuthErrors, UnauthorizedErrors, VerifyEmailErrors,
};
use crate::{
    AppState,
    client_ip::ClientIp,
    error::{AppError, ServerError},
    handlers::admin_audit::audit_origin,
};
use job::AlreadyRegisteredEmailJob;
use job::VerificationEmailJob;
use job::already_registered_email;
use job::verification_email;
use payload::auth::*;
use payload::auth_2fa::Login2faResponse;
use payload::users::{UpdateProfileRequest, UserResponse};
use service::account::{self, ProfileChanges};
use service::auth::{AuthError, create_password_hash_async, verify_password_async};
use service::avatar::{
    AVATAR_MAX_BYTES, avatar_url as avatar_public_url, delete_avatar_object, detect_image_format,
    new_avatar_key,
};
use service::email::normalize_email;
use service::email_verification;
use service::login_session::{clear_login_session, establish_login_session};
use service::password_attempts;
use service::reauth::mark_reauthed;
use service::storage::StorageError;

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/login",
    tag = "Auth",
    summary = "ログイン",
    request_body = LoginRequest,
    responses(
        (status = 204, description = "ログインに成功しました（本文なし）"),
        (status = 200, description = "2FA が必要", body = Login2faResponse),
        CredentialErrors,
        InvalidInputError,
    )
)]
pub async fn login(
    session: Session<SessionRedisPool>,
    State(state): State<AppState>,
    client_ip: ClientIp,
    Valid(Json(payload)): Valid<Json<LoginRequest>>,
) -> Result<impl IntoResponse, AuthError> {
    let LoginRequest { email, password } = payload;
    let email = normalize_email(&email);
    if entity::users::is_bot_email(&email) {
        return Err(AuthError::Forbidden);
    }
    // 利用者の検索より前に予約し、429 がメールの登録の有無で変わらないようにする
    let client = client_ip.rate_limit_key();
    password_attempts::reserve_login_attempt(&state.redis_client, &email, &client).await?;

    let user = account::find_user_by_email(&state.db, &email).await?;

    let password_hash = user.as_ref().and_then(|u| u.password_hash.clone());
    if !verify_password_async(password, password_hash).await? {
        return Err(AuthError::InvalidCredentials);
    }

    let user = user.ok_or(AuthError::InvalidCredentials)?;
    password_attempts::clear_login_attempts(&state.redis_client, &email, &client).await?;

    if !user.email_verified {
        return Err(AuthError::EmailNotVerified);
    }

    if let Some(response) = establish_login_session(&session, &state.db, &user).await? {
        return Ok((StatusCode::OK, Json(response)).into_response());
    }
    // パスワードで本人と確かめたので、パスキーの追加と削除の再認証を満たす
    mark_reauthed(&session, user.id);

    Ok(StatusCode::NO_CONTENT.into_response())
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/register",
    tag = "Auth",
    summary = "新規登録",
    request_body = RegisterRequest,
    responses(
        (
            status = 201,
            description = "リクエストを受け付けました。続けて送信されたメールをご確認ください（メールアドレスが既に登録済みの場合も、列挙対策のため同一レスポンスを返します）。",
            body = String
        ),
        RegisterErrors,
        InvalidInputError,
    )
)]
pub async fn register(
    State(state): State<AppState>,
    Valid(Json(payload)): Valid<Json<RegisterRequest>>,
) -> Result<(StatusCode, Json<String>), AuthError> {
    let RegisterRequest {
        username,
        email,
        password,
    } = payload;
    let email = normalize_email(&email);
    if entity::users::is_bot_email(&email) {
        return Err(AuthError::Forbidden);
    }

    account::ensure_registration_open(&state.db).await?;

    // #26: 既知アドレスへのメールフラッディング対策。存在オラクルにならないよう、
    // 新規/既存の分岐より前で一律にレート制限を掛ける（枠なしは常に 429）。
    if !email_verification::try_acquire_register_slot(&state.redis_client, &email)
        .await
        .map_err(|e| AuthError::Internal(anyhow::anyhow!("redis register cooldown: {e}")))?
    {
        return Err(AuthError::TooManyRequests);
    }

    let password_hash = create_password_hash_async(password).await?;

    let insert_result =
        account::insert_user(&state.db, username, email.clone(), password_hash).await;

    // #26: メールアドレス列挙対策。既存メールでも未使用時と同一の 201 レスポンスを返す。
    // 既存メール宛には確認メールの代わりに「登録済みです」通知メールを送る。
    // 送信キュー投入失敗時も分岐によらず同じ AuthError（同一レスポンス）にする。
    match insert_result {
        Ok(user_id) => {
            verification_email::enqueue(
                state.verification_email_storage.as_ref(),
                VerificationEmailJob::new(user_id, email.clone()),
            )
            .await
            .map_err(AuthError::VerificationEmailEnqueueFailed)?;
        }
        Err(AuthError::DuplicateEmail) => {
            already_registered_email::enqueue(
                state.already_registered_email_storage.as_ref(),
                AlreadyRegisteredEmailJob::new(email.clone()),
            )
            .await
            .map_err(AuthError::VerificationEmailEnqueueFailed)?;
        }
        Err(e) => return Err(e),
    }

    Ok((StatusCode::CREATED, Json("Register successful".to_string())))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/verify-email",
    tag = "Auth",
    summary = "メールアドレスの確認",
    request_body = VerifyEmailRequest,
    responses(
        (
            status = 200,
            description = "メールアドレスの確認が完了しました",
            body = String
        ),
        (status = 400, description = "認証用リンクが無効か、または有効期限切れです（token が空のときも）", body = ServerError),
        VerifyEmailErrors,
    )
)]
pub async fn verify_email(
    State(state): State<AppState>,
    Valid(Json(payload)): Valid<Json<VerifyEmailRequest>>,
) -> Result<Json<String>, AuthError> {
    let user_id = email_verification::consume_token(&state.redis_client, &payload.token)
        .await
        .map_err(|e| AuthError::Internal(anyhow::anyhow!("redis consume verification token: {e}")))?
        .ok_or(AuthError::InvalidVerificationToken)?;

    if !account::mark_email_verified(&state.db, user_id).await? {
        return Ok(Json("Email already verified".to_string()));
    }

    Ok(Json("Email verified".to_string()))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/resend-verification-email",
    tag = "Auth",
    summary = "認証メールの再送",
    request_body = ResendVerificationRequest,
    responses(
        (
            status = 200,
            description = "リクエストを受け付けました。登録の有無や確認済みかに関わらず同一の応答を返します（列挙対策）",
            body = String
        ),
        ResendVerificationErrors,
        InvalidInputError,
    )
)]
pub async fn resend_verification_email(
    State(state): State<AppState>,
    Valid(Json(payload)): Valid<Json<ResendVerificationRequest>>,
) -> Result<Json<String>, AuthError> {
    let email = normalize_email(&payload.email);

    if !email_verification::try_acquire_resend_slot(&state.redis_client, &email)
        .await
        .map_err(|e| AuthError::Internal(anyhow::anyhow!("redis resend cooldown: {e}")))?
    {
        return Err(AuthError::TooManyRequests);
    }

    // 列挙対策: 未登録・確認済み・BOT・停止中でも同じ 200 と同じ文言を返す。
    // 確認メールを送るのは、稼働中で未確認の利用者だけにする
    if let Some(user) = account::find_user_by_email(&state.db, &email).await?
        && !user.is_bot()
        && !user.is_suspended
        && !user.email_verified
    {
        verification_email::enqueue(
            state.verification_email_storage.as_ref(),
            VerificationEmailJob::new(user.id, email.clone()),
        )
        .await
        .map_err(AuthError::VerificationEmailEnqueueFailed)?;
    }

    Ok(Json(format!(
        "確認メールを再送しました（同一メールアドレスへの再送は{}秒に1回までです）。",
        email_verification::RESEND_COOLDOWN_SECS
    )))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/me",
    tag = "Auth",
    summary = "ログイン中ユーザー情報",
    description = "セッションと Device Token で呼べる（Desktop のアカウント表示）。PAT は 403。",
    responses(
        (status = 200, description = "現在のアカウント情報", body = UserResponse),
        SessionAuthErrors,
    )
)]
pub async fn me(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<UserResponse>, AuthError> {
    auth.require_session_or_device_token()
        .map_err(|_| AuthError::Forbidden)?;
    let user = account::find_user(&state.db, auth.user_id)
        .await?
        .ok_or(AuthError::Unauthorized)?;
    Ok(Json(user.into()))
}

#[axum::debug_handler]
#[utoipa::path(
    patch,
    path = "/me",
    tag = "Auth",
    summary = "自分のプロフィール更新",
    request_body = UpdateProfileRequest,
    responses(
        (status = 200, description = "更新後のアカウント情報", body = UserResponse),
        InvalidInputError,
        SessionAuthErrors,
    )
)]
pub async fn update_me(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    client_ip: ClientIp,
    Valid(Json(payload)): Valid<Json<UpdateProfileRequest>>,
) -> Result<Json<UserResponse>, AuthError> {
    let UpdateProfileRequest {
        username,
        bio,
        avatar_url,
        clear_avatar_url,
        developer_mode,
        review_auto_approve,
        review_auto_request_changes,
    } = payload;

    let (updated, orphaned_key) = account::update_profile(
        &state.db,
        user.0.id,
        ProfileChanges {
            username,
            bio,
            avatar_url,
            clear_avatar_url,
            developer_mode,
            review_auto_approve,
            review_auto_request_changes,
        },
        audit_origin(&headers, &client_ip),
    )
    .await?;

    if let Some(key) = orphaned_key {
        delete_avatar_object(state.storage.as_ref(), &key).await;
    }

    Ok(Json(updated.into()))
}

/// multipart の本文上限。`file` 以外の枠（境界・ヘッダ）の分だけ画像上限より広げ、
/// 画像そのものの 2 MiB 判定はハンドラーで行う。
pub const AVATAR_BODY_LIMIT: usize = AVATAR_MAX_BYTES + 64 * 1024;

fn multipart_error(err: MultipartError) -> AppError {
    if err.status() == StatusCode::PAYLOAD_TOO_LARGE {
        AppError::ContentTooLarge
    } else {
        AppError::BadRequest
    }
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/me/avatar",
    tag = "Auth",
    summary = "自分のアバター画像アップロード",
    description = "multipart の `file` フィールドで PNG / JPEG / GIF / WebP（2 MiB 以下）を送る。\
                   形式は先頭バイトで判定する。成功すると avatar_url が自サーバーの配信 URL になる。",
    request_body(content_type = "multipart/form-data"),
    responses(
        (status = 200, description = "更新後のアカウント情報", body = UserResponse),
        (status = 400, description = "file が無いか、対応していない画像形式です", body = ServerError),
        (status = 413, description = "画像が 2 MiB を超えています", body = ServerError),
        SessionAuthErrors,
    )
)]
pub async fn upload_avatar(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    client_ip: ClientIp,
    mut multipart: Multipart,
) -> Result<Json<UserResponse>, AppError> {
    let mut file = None;
    while let Some(field) = multipart.next_field().await.map_err(multipart_error)? {
        if field.name() == Some("file") {
            file = Some(field.bytes().await.map_err(multipart_error)?);
            break;
        }
    }
    let bytes = file.ok_or(AppError::BadRequest)?;
    if bytes.len() > AVATAR_MAX_BYTES {
        return Err(AppError::ContentTooLarge);
    }
    let (ext, mime) = detect_image_format(&bytes)
        .ok_or_else(|| AppError::BadRequestDetail("unsupported-avatar-format".into()))?;

    let key = new_avatar_key(ext);
    let len = bytes.len() as u64;
    state
        .storage
        .upload(
            &key,
            Box::pin(futures::stream::iter([Ok::<_, StorageError>(bytes)])),
            Some(len),
            mime,
        )
        .await
        .map_err(|e| AppError::Internal(e.into()))?;

    let user_id = user.0.id;
    let new_url = avatar_public_url(&state.oauth_settings.app_base_url, &key);
    let new_key = key.clone();

    let result = account::set_avatar(
        &state.db,
        user_id,
        new_url,
        new_key,
        audit_origin(&headers, &client_ip),
    )
    .await;
    let (updated, old_key) = match result {
        Ok(done) => done,
        Err(e) => {
            delete_avatar_object(state.storage.as_ref(), &key).await;
            return Err(e);
        }
    };

    if let Some(old_key) = old_key {
        delete_avatar_object(state.storage.as_ref(), &old_key).await;
    }

    Ok(Json(updated.into()))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/logout",
    tag = "Auth",
    summary = "ログアウト",
    responses(
        (status = 204, description = "ログアウトしました（本文なし）"),
        UnauthorizedErrors,
    )
)]
pub async fn logout(
    session: Session<SessionRedisPool>,
    State(_): State<AppState>,
    // 半認証のまま離れるセッションも終えられるように、半認証も受ける
    _user: LoggedInUser,
) -> Result<StatusCode, AuthError> {
    clear_login_session(&session);
    Ok(StatusCode::NO_CONTENT)
}
