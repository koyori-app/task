use axum::{
    Json,
    extract::{Multipart, State, multipart::MultipartError},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use axum_session::Session;
use axum_session_redispool::SessionRedisPool;
use axum_valid::Valid;
use sea_orm::prelude::Uuid;
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use sea_orm::{ColumnTrait, QueryFilter};

use crate::extractors::{AuthUser, CurrentUser, LoggedInUser};
use crate::openapi::{
    CredentialErrors, RegisterErrors, ResendVerificationErrors, SessionAuthErrors,
    UnauthorizedErrors, VerifyEmailErrors,
};
use crate::{
    AppState,
    client_ip::ClientIp,
    error::{AppError, ServerError},
    handlers::admin_audit::record_audit,
};
use entity::{system_settings, users};
use job::AlreadyRegisteredEmailJob;
use job::VerificationEmailJob;
use job::already_registered_email;
use job::verification_email;
use payload::auth::*;
use payload::auth_2fa::Login2faResponse;
use payload::users::{UpdateProfileRequest, UserResponse};
use service::auth::{AuthError, create_password_hash_async, verify_password_async};
use service::avatar::{
    AVATAR_MAX_BYTES, avatar_url as avatar_public_url, delete_avatar_object, detect_image_format,
    lock_user, new_avatar_key,
};
use service::db::{is_postgres_unique_violation, with_transaction};
use service::email::normalize_email;
use service::email_verification;
use service::login_session::establish_login_session;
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

    let user = users::Entity::find()
        .filter(users::Column::Email.eq(&email))
        .one(&state.db)
        .await?;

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
    mark_reauthed(&session);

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

    service::system_settings::ensure_system_settings_row(&state.db).await?;

    let settings = system_settings::Entity::find()
        .filter(system_settings::Column::Singleton.eq(true))
        .one(&state.db)
        .await?
        .ok_or(AuthError::Internal(anyhow::anyhow!(
            "system_settings singleton row missing after ensure"
        )))?;

    if !settings.user_registration_enabled {
        return Err(AuthError::Forbidden);
    }

    // #26: 既知アドレスへのメールフラッディング対策。存在オラクルにならないよう、
    // 新規/既存の分岐より前で一律にレート制限を掛ける（枠なしは常に 429）。
    if !email_verification::try_acquire_register_slot(&state.redis_client, &email)
        .await
        .map_err(|e| AuthError::Internal(anyhow::anyhow!("redis register cooldown: {e}")))?
    {
        return Err(AuthError::TooManyRequests);
    }

    let password_hash = create_password_hash_async(password).await?;

    let user = users::ActiveModel {
        account_kind: Set(entity::users::AccountKind::Human),
        bot_tenant_id: Set(None),
        id: Set(Uuid::new_v4()),
        username: Set(username),
        bio: Set(Some(String::new())),
        avatar_url: Set(None),
        avatar_storage_key: Set(None),
        email: Set(email.clone()),
        email_verified: Set(false),
        password_hash: Set(Some(password_hash)),
        is_admin: Set(false),
        is_suspended: Set(false),
        sessions_revoked_at: Set(None),
        totp_enabled: Set(false),
        developer_mode: Set(false),
    };

    let insert_result = with_transaction::<Uuid, AuthError, _>(&state.db, |txn| {
        Box::pin(async move {
            let res = users::Entity::insert(user.clone())
                .exec(txn)
                .await
                .map_err(|e| {
                    if is_postgres_unique_violation(&e) {
                        AuthError::DuplicateEmail
                    } else {
                        AuthError::Internal(anyhow::anyhow!("insert user: {e}"))
                    }
                })?;

            Ok(res.last_insert_id)
        })
    })
    .await;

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

    let user = users::Entity::find_by_id(user_id)
        .one(&state.db)
        .await?
        .ok_or_else(|| {
            AuthError::Internal(anyhow::anyhow!(
                "email verification token referenced missing user"
            ))
        })?;

    if user.is_bot() {
        return Err(AuthError::Forbidden);
    }
    if user.email_verified {
        return Ok(Json("Email already verified".to_string()));
    }

    let mut active: users::ActiveModel = user.into();
    active.email_verified = Set(true);
    active.update(&state.db).await?;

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
        (status = 200, description = "認証メールを送信しました", body = String),
        ResendVerificationErrors,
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

    let user = users::Entity::find()
        .filter(users::Column::Email.eq(email.clone()))
        .one(&state.db)
        .await?
        .ok_or(AuthError::UserNotFound)?;

    if user.is_bot() {
        return Err(AuthError::Forbidden);
    }
    if user.email_verified {
        return Err(AuthError::EmailAlreadyVerified);
    }

    verification_email::enqueue(
        state.verification_email_storage.as_ref(),
        VerificationEmailJob::new(user.id, email.clone()),
    )
    .await
    .map_err(AuthError::VerificationEmailEnqueueFailed)?;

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
    let user = users::Entity::find_by_id(auth.user_id)
        .one(&state.db)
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
        (status = 400, description = "入力内容が制約を満たしていません", body = ServerError),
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
    } = payload;

    let user_id = user.0.id;

    // 更新と監査ログを同一トランザクションに載せ、片方だけ残る状態を作らない。
    let (updated, orphaned_key) = with_transaction::<_, AuthError, _>(&state.db, move |txn| {
        Box::pin(async move {
            // 同時のアップロードの確定を待ってから読み、その結果との差を書く
            let current = lock_user(txn, user_id)
                .await?
                .ok_or(AuthError::UserNotFound)?;
            let before_username = current.username.clone();
            let mut active: users::ActiveModel = current.clone().into();
            let mut changed_fields = Vec::new();

            if let Some(username) = username
                && username != current.username
            {
                active.username = Set(username);
                changed_fields.push("username");
            }
            if let Some(bio) = bio
                && current.bio.as_deref() != Some(bio.as_str())
            {
                active.bio = Set(Some(bio));
                changed_fields.push("bio");
            }
            if clear_avatar_url && current.avatar_url.is_some() {
                active.avatar_url = Set(None);
                changed_fields.push("avatar_url");
            } else if let Some(avatar_url) = avatar_url
                && current.avatar_url.as_deref() != Some(avatar_url.as_str())
            {
                active.avatar_url = Set(Some(avatar_url));
                changed_fields.push("avatar_url");
            }
            if let Some(value) = developer_mode
                && value != current.developer_mode
            {
                active.developer_mode = Set(value);
                changed_fields.push("developer_mode");
            }

            // 指定の有無ではなく現在値との差を見て、同じ値の UPDATE と空の監査ログを残さない。
            if changed_fields.is_empty() {
                return Ok((current, None));
            }

            // 消去・外部 URL への置き換えで使われなくなるアップロード済み画像。コミット後に消す
            let orphaned_key = if changed_fields.contains(&"avatar_url") {
                current.avatar_storage_key.clone()
            } else {
                None
            };
            if orphaned_key.is_some() {
                active.avatar_storage_key = Set(None);
            }

            let updated = active.update(txn).await?;
            record_audit(
                txn,
                user_id,
                "user.profile.update",
                "user",
                &user_id.to_string(),
                None,
                Some(serde_json::json!({
                    "changed_fields": changed_fields,
                    "username": {
                        "before": before_username,
                        "after": updated.username.clone(),
                    },
                })),
                &headers,
                &client_ip,
            )
            .await?;
            Ok((updated, orphaned_key))
        })
    })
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

    let result = with_transaction::<_, AppError, _>(&state.db, move |txn| {
        Box::pin(async move {
            // 同時の書き込みの確定を待ってから読み、その時点のキーを古いキーとして消す
            let current = lock_user(txn, user_id).await?.ok_or(AppError::NotFound)?;
            let old_key = current.avatar_storage_key.clone();
            let mut active: users::ActiveModel = current.into();
            active.avatar_url = Set(Some(new_url));
            active.avatar_storage_key = Set(Some(new_key));
            let updated = active.update(txn).await?;
            // update_me と同じ形にして、監査ログの読み手が経路で分岐しなくて済むようにする
            record_audit(
                txn,
                user_id,
                "user.profile.update",
                "user",
                &user_id.to_string(),
                None,
                Some(serde_json::json!({
                    "changed_fields": ["avatar_url"],
                    "username": {
                        "before": updated.username.clone(),
                        "after": updated.username.clone(),
                    },
                })),
                &headers,
                &client_ip,
            )
            .await?;
            Ok((updated, old_key))
        })
    })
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
    session.remove("user_id");
    session.remove("half_authed");
    Ok(StatusCode::NO_CONTENT)
}
