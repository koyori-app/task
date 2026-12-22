use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use axum_session::Session;
use axum_session_redispool::SessionRedisPool;
use axum_valid::Valid;
use chrono::Utc;
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::Uuid;
use serde::Serialize;
use webauthn_rs::prelude::{
    CredentialID, DiscoverableKey, Passkey, PublicKeyCredential, RegisterPublicKeyCredential,
    WebauthnError,
};

use crate::AppState;
use crate::client_ip::ClientIp;
use crate::error::ServerError;
use crate::extractors::CurrentUser;
use crate::openapi::{BadInputErrors, InvalidInputError, SessionAuthErrors};
use entity::passkeys as passkey_entity;
use payload::passkeys::*;
use service::auth::AuthError;
use service::email::normalize_email;
use service::login_session::establish_full_session;
use service::passkey_challenges;
use service::passkeys::{
    MAX_PASSKEYS_PER_USER, client_data_is_same_origin, count_user_passkeys, credential_id_len_ok,
    find_by_credential_id, insert_passkey_under_user_lock, load_passkey_login_user,
    load_user_passkeys, model_to_passkey, passkey_to_model_fields, passkeys_for_email_auth,
    update_passkey_after_authentication,
};
use service::reauth::{mark_reauthed, require_recent_auth};

type AppSession = Session<SessionRedisPool>;

fn to_list_item(model: passkey_entity::Model) -> PasskeyListItem {
    PasskeyListItem {
        id: model.id,
        name: model.name,
        last_used_at: model.last_used_at.map(|t| t.to_rfc3339()),
        created_at: model.created_at.to_rfc3339(),
    }
}

fn exclude_credentials(passkeys: &[Passkey]) -> Option<Vec<CredentialID>> {
    if passkeys.is_empty() {
        None
    } else {
        Some(passkeys.iter().map(|p| p.cred_id().clone()).collect())
    }
}

fn challenge_response(
    rcr: impl Serialize,
    challenge_id: Uuid,
) -> Result<Json<serde_json::Value>, AuthError> {
    let mut value =
        serde_json::to_value(&rcr).map_err(|e| AuthError::Internal(anyhow::anyhow!(e)))?;
    if let Some(obj) = value.as_object_mut() {
        obj.insert(
            "challenge_id".to_string(),
            serde_json::Value::String(challenge_id.to_string()),
        );
    }
    Ok(Json(value))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/passkeys/registration/start",
    tag = "Auth",
    summary = "パスキー登録チャレンジ発行",
    description = "直近の本人確認（再認証）が要る。無ければ 403（`reauth-required`）。",
    responses(
        (status = 200, description = "PublicKeyCredentialCreationOptions (WebAuthn JSON)"),
        (status = 409, description = "別の登録が進行中（`passkey-registration-in-progress`）か、パスキーが上限の数に達している（`passkey-limit-exceeded`）", body = ServerError),
        SessionAuthErrors,
    )
)]
pub async fn registration_start(
    session: AppSession,
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<serde_json::Value>, AuthError> {
    user.0
        .email_verified
        .then_some(())
        .ok_or(AuthError::Forbidden)?;
    // セッション cookie だけで鍵を足せると、cookie を盗んだ者が居座れる。直近の本人確認を求める
    require_recent_auth(&session, user.id, state.settings.reauth_window_secs)?;

    let lock_acquired = passkey_challenges::acquire_registration_lock(&state.redis_client, user.id)
        .await
        .map_err(AuthError::Internal)?;
    if !lock_acquired {
        return Err(AuthError::RegistrationInProgress);
    }

    let count = match count_user_passkeys(&state.db, user.id).await {
        Ok(count) => count,
        Err(e) => {
            let _ =
                passkey_challenges::release_registration_lock(&state.redis_client, user.id).await;
            return Err(e.into());
        }
    };
    if count >= MAX_PASSKEYS_PER_USER {
        let _ = passkey_challenges::release_registration_lock(&state.redis_client, user.id).await;
        return Err(AuthError::PasskeyLimitExceeded);
    }

    let existing = match load_user_passkeys(&state.db, user.id).await {
        Ok(passkeys) => passkeys,
        Err(e) => {
            let _ =
                passkey_challenges::release_registration_lock(&state.redis_client, user.id).await;
            return Err(AuthError::Internal(e));
        }
    };
    let exclude = exclude_credentials(&existing);

    let (ccr, reg_state) = match state.webauthn.start_passkey_registration(
        user.id,
        &user.email,
        &user.username,
        exclude,
    ) {
        Ok(v) => v,
        Err(e) => {
            let _ =
                passkey_challenges::release_registration_lock(&state.redis_client, user.id).await;
            return Err(e.into());
        }
    };

    if let Err(e) =
        passkey_challenges::store_registration(&state.redis_client, user.id, &reg_state).await
    {
        let _ = passkey_challenges::release_registration_lock(&state.redis_client, user.id).await;
        return Err(AuthError::Internal(e));
    }

    Ok(Json(
        serde_json::to_value(&ccr).map_err(|e| AuthError::Internal(anyhow::anyhow!(e)))?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/passkeys/registration/finish",
    tag = "Auth",
    summary = "パスキー登録完了",
    request_body = PasskeyRegistrationFinishRequest,
    responses(
        (status = 201, description = "登録完了"),
        (status = 409, description = "パスキーが上限の数に達している（`passkey-limit-exceeded`）", body = ServerError),
        SessionAuthErrors,
        BadInputErrors,
    )
)]
pub async fn registration_finish(
    session: AppSession,
    State(state): State<AppState>,
    user: CurrentUser,
    Valid(Json(payload)): Valid<Json<PasskeyRegistrationFinishRequest>>,
) -> Result<StatusCode, AuthError> {
    user.0
        .email_verified
        .then_some(())
        .ok_or(AuthError::Forbidden)?;
    // start の後に有効期間が過ぎたら断る。次の start をすぐ始められるよう、ロックは放す
    if let Err(e) = require_recent_auth(&session, user.id, state.settings.reauth_window_secs) {
        let _ = passkey_challenges::release_registration_lock(&state.redis_client, user.id).await;
        return Err(e);
    }

    if !passkey_challenges::registration_lock_held(&state.redis_client, user.id)
        .await
        .map_err(AuthError::Internal)?
    {
        return Err(AuthError::BadRequest);
    }

    let release_lock = || async {
        let _ = passkey_challenges::release_registration_lock(&state.redis_client, user.id).await;
    };

    // 応答の形と clientData の検めは、challenge を取り出す前に行う。ここで断る間は challenge とロックを
    // 残し、client が start を呼び直さずに、正しい応答を送り直せるようにする（認証の finish と同じ順）。
    let credential: RegisterPublicKeyCredential =
        serde_json::from_value(payload.credential).map_err(|_| AuthError::BadRequest)?;
    if !client_data_is_same_origin(&credential.response.client_data_json) {
        return Err(WebauthnError::CredentialCrossOrigin.into());
    }

    let reg_state = match passkey_challenges::take_registration(&state.redis_client, user.id).await
    {
        Ok(Some(s)) => s,
        Ok(None) => {
            release_lock().await;
            return Err(AuthError::BadRequest);
        }
        Err(e) => {
            release_lock().await;
            return Err(AuthError::Internal(e));
        }
    };
    let passkey = match state
        .webauthn
        .finish_passkey_registration(&credential, &reg_state)
    {
        Ok(p) => p,
        Err(e) => {
            release_lock().await;
            return Err(e.into());
        }
    };

    let (credential_id, public_key, aaguid, sign_count) = match passkey_to_model_fields(&passkey) {
        Ok(f) => f,
        Err(e) => {
            release_lock().await;
            return Err(AuthError::Internal(e));
        }
    };
    // 仕様（WebAuthn Level 3 §7.1 の 25）は、1023 byte を超える credential ID を断るよう求める
    if !credential_id_len_ok(&credential_id) {
        release_lock().await;
        return Err(AuthError::BadRequest);
    }
    let now = Utc::now();

    let insert_result = insert_passkey_under_user_lock(
        &state.db,
        user.id,
        passkey_entity::ActiveModel {
            id: Set(Uuid::new_v4()),
            user_id: Set(user.id),
            credential_id: Set(credential_id),
            public_key: Set(public_key),
            aaguid: Set(aaguid),
            sign_count: Set(sign_count),
            name: Set(payload.name),
            last_used_at: Set(None),
            created_at: Set(now.into()),
        },
    )
    .await;

    release_lock().await;

    match insert_result {
        Ok(()) => Ok(StatusCode::CREATED),
        Err(e) => Err(e),
    }
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/passkeys/authentication/start",
    tag = "Auth",
    summary = "パスキー認証チャレンジ発行",
    request_body = PasskeyAuthenticationStartRequest,
    responses(
        (status = 200, description = "PublicKeyCredentialRequestOptions (WebAuthn JSON) + challenge_id"),
        (status = 429, description = "試行が多すぎます。時間をおいて再度お試しください", body = ServerError),
        SessionAuthErrors,
        InvalidInputError,
    )
)]
pub async fn authentication_start(
    State(state): State<AppState>,
    client_ip: ClientIp,
    Valid(Json(payload)): Valid<Json<PasskeyAuthenticationStartRequest>>,
) -> Result<Json<serde_json::Value>, AuthError> {
    // 認証なしで呼べ、毎回 DB 検索と Redis へのチャレンジ保存を行う。利用者の検索より前に
    // 接続元ごとの枠を取って、登録の有無で応答が変わらないようにする
    if !passkey_challenges::try_acquire_authentication_start(
        &state.redis_client,
        &client_ip.rate_limit_key(),
    )
    .await
    .map_err(AuthError::Internal)?
    {
        return Err(AuthError::TooManyRequests);
    }

    let challenge_id = Uuid::new_v4();

    if let Some(email) = payload.email.as_deref() {
        let email = normalize_email(email);
        let passkey_list = passkeys_for_email_auth(&state.db, &email).await?;

        // パスキーが存在する場合のみ allowCredentials 付きチャレンジを返す。
        // 空リストで start_passkey_authentication すると空の allowCredentials が返り、
        // 攻撃者がパスキー未登録アカウントを識別できるため、その場合は discoverable に fallback する。
        if !passkey_list.is_empty() {
            let (rcr, auth_state) = state.webauthn.start_passkey_authentication(&passkey_list)?;

            passkey_challenges::store_authentication(
                &state.redis_client,
                challenge_id,
                &auth_state,
            )
            .await
            .map_err(AuthError::Internal)?;

            return challenge_response(rcr, challenge_id);
        }
    }

    let (rcr, auth_state) = state.webauthn.start_discoverable_authentication()?;

    passkey_challenges::store_discoverable_authentication(
        &state.redis_client,
        challenge_id,
        &auth_state,
    )
    .await
    .map_err(AuthError::Internal)?;

    challenge_response(rcr, challenge_id)
}

pub(crate) async fn finish_passkey_authentication(
    state: &AppState,
    credential: &PublicKeyCredential,
    auth_state: webauthn_rs::prelude::PasskeyAuthentication,
    passkey_id: Uuid,
) -> Result<(), AuthError> {
    let auth_result = match state
        .webauthn
        .finish_passkey_authentication(credential, &auth_state)
    {
        Ok(result) => result,
        // webauthn-rs は開始時点の保存値でカウンターを判定し、同値・逆行と 0 への巻き戻りを
        // 同じエラーで返すため、応答のカウンターから区別して契約どおりに返す
        Err(WebauthnError::CredentialPossibleCompromise) => {
            let counter = authenticator_sign_count(credential).ok_or(AuthError::BadRequest)?;
            return Err(if counter > 0 {
                AuthError::InvalidCredentials
            } else {
                AuthError::PossibleCredentialClone
            });
        }
        Err(e) => return Err(e.into()),
    };

    update_passkey_after_authentication(&state.db, passkey_id, &auth_result).await
}

/// authenticatorData の signCount（先頭 32 バイトの rpIdHash と 1 バイトの flags の後ろ）。
fn authenticator_sign_count(credential: &PublicKeyCredential) -> Option<u32> {
    let data: &[u8] = &credential.response.authenticator_data;
    let bytes: [u8; 4] = data.get(33..37)?.try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/passkeys/authentication/finish",
    tag = "Auth",
    summary = "パスキー認証完了・セッション発行",
    request_body = PasskeyAuthenticationFinishRequest,
    responses(
        (status = 204, description = "認証成功（2FA スキップ）"),
        SessionAuthErrors,
    )
)]
pub async fn authentication_finish(
    session: AppSession,
    State(state): State<AppState>,
    Json(payload): Json<PasskeyAuthenticationFinishRequest>,
) -> Result<StatusCode, AuthError> {
    let credential: PublicKeyCredential =
        serde_json::from_value(payload.credential).map_err(|_| AuthError::BadRequest)?;

    // webauthn-rs 0.5.5 は認証で crossOrigin を見ない。frame の中から呼ばれた応答は断る
    if !client_data_is_same_origin(&credential.response.client_data_json) {
        return Err(WebauthnError::CredentialCrossOrigin.into());
    }

    if let Some(auth_state) = passkey_challenges::take_discoverable_authentication(
        &state.redis_client,
        payload.challenge_id,
    )
    .await
    .map_err(AuthError::Internal)?
    {
        let (user_id, cred_id) = state
            .webauthn
            .identify_discoverable_authentication(&credential)
            .map_err(|_| AuthError::InvalidCredentials)?;

        let stored = find_by_credential_id(&state.db, cred_id)
            .await?
            .filter(|row| row.user_id == user_id)
            .ok_or(AuthError::InvalidCredentials)?;

        let passkey = model_to_passkey(&stored).map_err(AuthError::Internal)?;
        let auth_result = state.webauthn.finish_discoverable_authentication(
            &credential,
            auth_state,
            &[DiscoverableKey::from(&passkey)],
        )?;

        update_passkey_after_authentication(&state.db, stored.id, &auth_result).await?;

        // 署名とカウンターを確かめてから利用者の状態を見る（不正な署名で停止の有無を漏らさない）
        let user = load_passkey_login_user(&state.db, stored.user_id).await?;

        establish_full_session(&session, user.id);
        mark_reauthed(&session, user.id);
        return Ok(StatusCode::NO_CONTENT);
    }

    let auth_state =
        passkey_challenges::take_authentication(&state.redis_client, payload.challenge_id)
            .await
            .map_err(AuthError::Internal)?
            .ok_or(AuthError::BadRequest)?;

    let cred_id = credential.get_credential_id();
    let stored = find_by_credential_id(&state.db, cred_id)
        .await?
        .ok_or(AuthError::InvalidCredentials)?;

    finish_passkey_authentication(&state, &credential, auth_state, stored.id).await?;

    // 署名とカウンターを確かめてから利用者の状態を見る（不正な署名で停止の有無を漏らさない）
    let user = load_passkey_login_user(&state.db, stored.user_id).await?;

    establish_full_session(&session, user.id);
    mark_reauthed(&session, user.id);
    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/passkeys",
    tag = "Auth",
    summary = "登録済みパスキー一覧",
    responses(
        (status = 200, description = "パスキー一覧", body = PasskeyListResponse),
        SessionAuthErrors,
    )
)]
pub async fn list_passkeys(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<PasskeyListResponse>, AuthError> {
    let rows = service::passkeys::list_user_passkeys(&state.db, user.id).await?;

    Ok(Json(PasskeyListResponse {
        passkeys: rows.into_iter().map(to_list_item).collect(),
    }))
}

#[axum::debug_handler]
#[utoipa::path(
    patch,
    path = "/passkeys/{id}",
    params(("id" = Uuid, Path, description = "パスキーID")),
    tag = "Auth",
    summary = "パスキー名変更",
    request_body = PasskeyRenameRequest,
    responses(
        (status = 204, description = "更新完了"),
        SessionAuthErrors,
        InvalidInputError,
    )
)]
pub async fn rename_passkey(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Valid(Json(payload)): Valid<Json<PasskeyRenameRequest>>,
) -> Result<StatusCode, AuthError> {
    service::passkeys::rename_passkey(&state.db, user.id, id, payload.name).await?;

    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/passkeys/{id}",
    params(("id" = Uuid, Path, description = "パスキーID")),
    tag = "Auth",
    summary = "パスキー削除",
    description = "直近の本人確認（再認証）が要る。無ければ 403（`reauth-required`）。",
    responses(
        (status = 204, description = "削除完了"),
        SessionAuthErrors,
    )
)]
pub async fn delete_passkey(
    session: AppSession,
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, AuthError> {
    // 正規の鍵を消して締め出す手口を防ぐ。直近の本人確認を求める
    require_recent_auth(&session, user.id, state.settings.reauth_window_secs)?;
    service::passkeys::delete_passkey(&state.db, user.id, id).await?;

    Ok(StatusCode::NO_CONTENT)
}
