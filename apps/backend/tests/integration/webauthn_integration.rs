use crate::common::{TestApp, insert_passkey_user};
use axum::http::StatusCode;
use backend::utils::auth::AuthError;
use backend::utils::passkey_challenges;
use backend::utils::passkeys::{
    MAX_PASSKEYS_PER_USER, count_user_passkeys, insert_passkey_under_user_lock,
};
use chrono::Utc;
use entity::{oauth_connections, passkeys, users};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter,
    TransactionTrait,
};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use url::Url;
use uuid::Uuid;
use webauthn_authenticator_rs::prelude::WebauthnAuthenticator;
use webauthn_authenticator_rs::softtoken::SoftToken;
use webauthn_rs::prelude::{CreationChallengeResponse, RequestChallengeResponse};

pub(super) fn webauthn_origin(app_url: &str) -> Url {
    let parsed = Url::parse(app_url.trim()).expect("app url");
    let origin = format!(
        "{}://{}{}",
        parsed.scheme(),
        parsed.host_str().expect("host"),
        parsed.port().map(|p| format!(":{p}")).unwrap_or_default()
    );
    Url::parse(&origin).expect("origin url")
}

pub(super) async fn soft_register_finish<T: webauthn_authenticator_rs::AuthenticatorBackend>(
    app: &TestApp,
    wa: &mut WebauthnAuthenticator<T>,
    name: &str,
) {
    let start = app
        .post_json_with_session(
            "/v1/auth/passkeys/registration/start",
            serde_json::json!({}),
        )
        .await;
    assert_eq!(start.status(), StatusCode::OK, "registration start");
    let start_body = start.text().await.expect("start body");
    let ccr: CreationChallengeResponse = serde_json::from_str(&start_body).unwrap_or_else(|e| {
        panic!("parse ccr failed: {e}\nbody: {start_body}");
    });
    assert!(
        !ccr.public_key.pub_key_cred_params.is_empty(),
        "pub_key_cred_params empty in challenge"
    );

    let origin = webauthn_origin(&app.state.settings.email_verification_app_url);
    let reg_cred = wa
        .do_registration(origin, ccr)
        .expect("softtoken registration");

    let finish = app
        .post_json_with_session(
            "/v1/auth/passkeys/registration/finish",
            serde_json::json!({
                "name": name,
                "credential": reg_cred,
            }),
        )
        .await;
    assert_eq!(
        finish.status(),
        StatusCode::CREATED,
        "registration finish: {}",
        finish.text().await.unwrap_or_default()
    );
}

fn dummy_passkey_model(index: u8) -> backend::utils::passkeys::NewPasskey {
    backend::utils::passkeys::NewPasskey {
        credential_id: vec![index; 32],
        public_key: vec![1, 2, 3, index],
        aaguid: None,
        sign_count: 0,
        name: format!("dummy-{index}"),
    }
}

#[tokio::test]
async fn webauthn_integration_suite() {
    // 登録ロック中の重複 start → 409
    {
        let mut app = TestApp::new().await;
        let user = app
            .insert_passkey_user(true, Some("TestPassword123!"))
            .await;
        app.login_session(&user.email, &user.password).await;

        let first = app
            .post_json_with_session(
                "/v1/auth/passkeys/registration/start",
                serde_json::json!({}),
            )
            .await;
        assert_eq!(first.status(), StatusCode::OK);

        let second = app
            .post_json_with_session(
                "/v1/auth/passkeys/registration/start",
                serde_json::json!({}),
            )
            .await;
        assert_eq!(second.status(), StatusCode::CONFLICT);
        let body = second.text().await.expect("body");
        assert!(body.contains("passkey-registration-in-progress"));

        app.cleanup_user(user.id).await;
    }

    // LastAuthMethod: 最後の認証手段削除 → 403
    {
        let mut app = TestApp::new().await;
        let user = app
            .insert_passkey_user(true, Some("TestPassword123!"))
            .await;
        app.login_session(&user.email, &user.password).await;
        insert_passkey_under_user_lock(&app.state.db, user.id, dummy_passkey_model(1))
            .await
            .expect("seed passkey");

        let model = users::Entity::find_by_id(user.id)
            .one(&app.state.db)
            .await
            .expect("load")
            .expect("user");
        let mut active: users::ActiveModel = model.into();
        active.password_hash = Set(None);
        active.update(&app.state.db).await.expect("clear password");

        let passkey = passkeys::Entity::find()
            .filter(passkeys::Column::UserId.eq(user.id))
            .one(&app.state.db)
            .await
            .expect("find")
            .expect("passkey");

        let delete = app
            .delete_with_session(&format!("/v1/auth/passkeys/{}", passkey.id))
            .await;
        assert_eq!(delete.status(), StatusCode::FORBIDDEN);
        let body = delete.text().await.expect("body");
        assert!(body.contains("last-auth-method"));

        app.cleanup_user(user.id).await;
    }

    // 連携専用の連携はログイン手段に数えない: それだけ残る削除は 403、
    // ログイン用の連携があれば 204（対照）
    for link_only in ["github_app", "discord"] {
        let mut app = TestApp::new().await;
        let user = app
            .insert_passkey_user(true, Some("TestPassword123!"))
            .await;
        app.login_session(&user.email, &user.password).await;
        insert_passkey_under_user_lock(&app.state.db, user.id, dummy_passkey_model(1))
            .await
            .expect("seed passkey");

        let model = users::Entity::find_by_id(user.id)
            .one(&app.state.db)
            .await
            .expect("load")
            .expect("user");
        let mut active: users::ActiveModel = model.into();
        active.password_hash = Set(None);
        active.update(&app.state.db).await.expect("clear password");

        let insert_connection = |provider: &str| oauth_connections::ActiveModel {
            id: Set(Uuid::new_v4()),
            user_id: Set(user.id),
            provider: Set(provider.into()),
            provider_user_id: Set(Uuid::new_v4().to_string()),
            created_at: Set(Utc::now().into()),
            updated_at: Set(Utc::now().into()),
            ..Default::default()
        };
        insert_connection(link_only)
            .insert(&app.state.db)
            .await
            .expect("insert link-only connection");

        let passkey = passkeys::Entity::find()
            .filter(passkeys::Column::UserId.eq(user.id))
            .one(&app.state.db)
            .await
            .expect("find")
            .expect("passkey");
        let path = format!("/v1/auth/passkeys/{}", passkey.id);

        let blocked = app.delete_with_session(&path).await;
        assert_eq!(blocked.status(), StatusCode::FORBIDDEN);
        let body = blocked.text().await.expect("body");
        assert!(body.contains("last-auth-method"), "{body}");

        insert_connection("github")
            .insert(&app.state.db)
            .await
            .expect("insert github connection");
        let deleted = app.delete_with_session(&path).await;
        assert_eq!(deleted.status(), StatusCode::NO_CONTENT);

        app.cleanup_user(user.id).await;
    }

    // 正常な登録フロー（start → finish）→ 201 は soft_register_finish が見ている

    // 正常な認証フロー（start → finish）→ 204
    {
        let mut app = TestApp::new().await;
        let user = app
            .insert_passkey_user(true, Some("TestPassword123!"))
            .await;
        app.login_session(&user.email, &user.password).await;

        let (soft, _) = SoftToken::new(true).expect("softtoken");
        let mut wa = WebauthnAuthenticator::new(soft);
        soft_register_finish(&app, &mut wa, "login-key").await;

        app.reset_session_client();

        let auth_start = app
            .post_json_with_session(
                "/v1/auth/passkeys/authentication/start",
                serde_json::json!({ "email": user.email }),
            )
            .await;
        assert_eq!(auth_start.status(), StatusCode::OK);
        let auth_json: serde_json::Value = auth_start.json().await.expect("auth json");
        let challenge_id = auth_json["challenge_id"]
            .as_str()
            .expect("challenge_id")
            .to_string();
        let mut options = auth_json.clone();
        options
            .as_object_mut()
            .expect("object")
            .remove("challenge_id");
        let rcr: RequestChallengeResponse = serde_json::from_value(options).expect("parse rcr");

        let origin = webauthn_origin(&app.state.settings.email_verification_app_url);
        let auth_cred = wa
            .do_authentication(origin, rcr)
            .expect("softtoken authentication");

        let finish = app
            .post_json_with_session(
                "/v1/auth/passkeys/authentication/finish",
                serde_json::json!({
                    "challenge_id": challenge_id,
                    "credential": auth_cred,
                }),
            )
            .await;
        assert_eq!(
            finish.status(),
            StatusCode::NO_CONTENT,
            "auth finish: {}",
            finish.text().await.unwrap_or_default()
        );

        app.cleanup_user(user.id).await;
    }

    // 存在しない challenge_id → 400
    {
        let mut app = TestApp::new().await;
        let user = app
            .insert_passkey_user(true, Some("TestPassword123!"))
            .await;
        app.login_session(&user.email, &user.password).await;

        let (soft, _) = SoftToken::new(true).expect("softtoken");
        let mut wa = WebauthnAuthenticator::new(soft);
        soft_register_finish(&app, &mut wa, "invalid-challenge-key").await;

        app.reset_session_client();

        let auth_start = app
            .post_json_with_session(
                "/v1/auth/passkeys/authentication/start",
                serde_json::json!({ "email": user.email }),
            )
            .await;
        assert_eq!(auth_start.status(), StatusCode::OK);
        let auth_json: serde_json::Value = auth_start.json().await.expect("auth json");
        let mut options = auth_json.clone();
        options
            .as_object_mut()
            .expect("object")
            .remove("challenge_id");
        let rcr: RequestChallengeResponse = serde_json::from_value(options).expect("parse rcr");

        let origin = webauthn_origin(&app.state.settings.email_verification_app_url);
        let auth_cred = wa
            .do_authentication(origin, rcr)
            .expect("softtoken authentication");

        let bogus_challenge_id = Uuid::new_v4();

        let finish = app
            .post_json_with_session(
                "/v1/auth/passkeys/authentication/finish",
                serde_json::json!({
                    "challenge_id": bogus_challenge_id,
                    "credential": auth_cred,
                }),
            )
            .await;
        assert_eq!(
            finish.status(),
            StatusCode::BAD_REQUEST,
            "invalid challenge_id: {}",
            finish.text().await.unwrap_or_default()
        );

        app.cleanup_user(user.id).await;
    }

    // 登録上限: 並行 INSERT で 21 件目を防ぐ
    {
        let app = TestApp::new().await;
        let user = insert_passkey_user(&app.state.db, true, Some("TestPassword123!")).await;
        for i in 0..19u8 {
            insert_passkey_under_user_lock(&app.state.db, user.id, dummy_passkey_model(i))
                .await
                .expect("seed passkey");
        }
        assert_eq!(
            count_user_passkeys(&app.state.db, user.id)
                .await
                .expect("count"),
            19
        );

        let db = app.state.db.clone();
        let uid = user.id;
        let (r1, r2) = tokio::join!(
            insert_passkey_under_user_lock(&db, uid, dummy_passkey_model(100)),
            insert_passkey_under_user_lock(&db, uid, dummy_passkey_model(101)),
        );

        let results = [r1, r2];
        let ok_count = results.iter().filter(|r| r.is_ok()).count();
        let limit_count = results
            .iter()
            .filter(|r| matches!(r, Err(AuthError::PasskeyLimitExceeded)))
            .count();
        assert_eq!(ok_count, 1, "exactly one insert should succeed");
        assert_eq!(limit_count, 1, "second insert should hit limit");

        let final_count = count_user_passkeys(&app.state.db, user.id)
            .await
            .expect("final count");
        assert_eq!(final_count, MAX_PASSKEYS_PER_USER);

        app.cleanup_user(user.id).await;
    }
}

// ---- clientDataJSON の crossOrigin・topOrigin と、credential ID の長さを、handler の経路で縛る ----
//
// 単体試験（service/src/passkeys.rs）は判定の関数だけを縛る。ここでは、登録と認証の finish が
// 実際にその関数を呼び、400 を返す並びになっていることを縛る（配線が外れても気づけるように）。

pub(super) fn b64url_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = match chunk.len() {
            3 => u32::from(chunk[0]) << 16 | u32::from(chunk[1]) << 8 | u32::from(chunk[2]),
            2 => u32::from(chunk[0]) << 16 | u32::from(chunk[1]) << 8,
            _ => u32::from(chunk[0]) << 16,
        };
        for i in 0..=chunk.len() {
            out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

fn b64url_decode(text: &str) -> Vec<u8> {
    let value = |c: u8| -> u32 {
        match c {
            b'A'..=b'Z' => u32::from(c - b'A'),
            b'a'..=b'z' => u32::from(c - b'a') + 26,
            b'0'..=b'9' => u32::from(c - b'0') + 52,
            b'-' => 62,
            b'_' => 63,
            _ => panic!("not base64url: {c}"),
        }
    };
    let mut out = Vec::new();
    for chunk in text.as_bytes().chunks(4) {
        let mut n = 0u32;
        for (i, c) in chunk.iter().enumerate() {
            n |= value(*c) << (18 - 6 * i);
        }
        out.push((n >> 16) as u8);
        if chunk.len() > 2 {
            out.push((n >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(n as u8);
        }
    }
    out
}

/// 応答の `clientDataJSON` に項目を足す（署名は壊れるが、検めの順序を見るのが目的）。
fn with_client_data_field(
    credential: &serde_json::Value,
    key: &str,
    value: serde_json::Value,
) -> serde_json::Value {
    let mut tampered = credential.clone();
    let encoded = tampered["response"]["clientDataJSON"]
        .as_str()
        .expect("clientDataJSON")
        .to_string();
    let mut client_data: serde_json::Value =
        serde_json::from_slice(&b64url_decode(&encoded)).expect("clientData json");
    client_data[key] = value;
    tampered["response"]["clientDataJSON"] = serde_json::Value::String(b64url_encode(
        &serde_json::to_vec(&client_data).expect("clientData bytes"),
    ));
    tampered
}

/// 認証器を使わずに、attestation `none` の登録応答を組む。署名が要らぬので、credential ID の長さや
/// clientData の項目を自由に変えられる。公開鍵は P-256 の生成元（曲線上の有効な点）。
fn crafted_registration(
    creation_options: &serde_json::Value,
    rp_id: &str,
    origin: &str,
    credential_id: &[u8],
    client_data_extra: Option<(&str, serde_json::Value)>,
) -> serde_json::Value {
    use sha2::{Digest, Sha256};

    let x =
        hex::decode("6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296").expect("x");
    let y =
        hex::decode("4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5").expect("y");
    let mut cose_key = vec![0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20];
    cose_key.extend_from_slice(&x);
    cose_key.extend_from_slice(&[0x22, 0x58, 0x20]);
    cose_key.extend_from_slice(&y);

    let mut auth_data = Sha256::digest(rp_id.as_bytes()).to_vec();
    auth_data.push(0x45); // UP | UV | AT
    auth_data.extend_from_slice(&[0, 0, 0, 0]); // counter
    auth_data.extend_from_slice(&[0u8; 16]); // aaguid
    auth_data.extend_from_slice(&(credential_id.len() as u16).to_be_bytes());
    auth_data.extend_from_slice(credential_id);
    auth_data.extend_from_slice(&cose_key);

    // {"fmt": "none", "attStmt": {}, "authData": h'...'}
    let mut attestation = vec![0xa3, 0x63];
    attestation.extend_from_slice(b"fmt");
    attestation.push(0x64);
    attestation.extend_from_slice(b"none");
    attestation.push(0x67);
    attestation.extend_from_slice(b"attStmt");
    attestation.push(0xa0);
    attestation.push(0x68);
    attestation.extend_from_slice(b"authData");
    attestation.push(0x59);
    attestation.extend_from_slice(&(auth_data.len() as u16).to_be_bytes());
    attestation.extend_from_slice(&auth_data);

    let mut client_data = serde_json::json!({
        "type": "webauthn.create",
        "challenge": creation_options["publicKey"]["challenge"],
        "origin": origin,
        "crossOrigin": false,
    });
    if let Some((key, value)) = client_data_extra {
        client_data[key] = value;
    }
    serde_json::json!({
        "id": b64url_encode(credential_id),
        "rawId": b64url_encode(credential_id),
        "type": "public-key",
        "extensions": {},
        "response": {
            "attestationObject": b64url_encode(&attestation),
            "clientDataJSON": b64url_encode(&serde_json::to_vec(&client_data).expect("bytes")),
        },
    })
}

/// 断られた finish が残したロックを放す（試験の続きで、新しく start できるように）。
async fn release_registration_lock(app: &TestApp, user_id: Uuid) {
    passkey_challenges::release_registration_lock(&app.state.redis_client, user_id)
        .await
        .expect("release lock");
}

/// 登録の start → 組んだ応答の finish。応答の状態と本文を返す。
async fn crafted_register(
    app: &TestApp,
    credential_id: &[u8],
    client_data_extra: Option<(&str, serde_json::Value)>,
) -> (StatusCode, String) {
    let start = app
        .post_json_with_session(
            "/v1/auth/passkeys/registration/start",
            serde_json::json!({}),
        )
        .await;
    assert_eq!(start.status(), StatusCode::OK, "registration start");
    let options: serde_json::Value = start.json().await.expect("start json");
    let rp_id = options["publicKey"]["rp"]["id"].as_str().expect("rp id");
    let origin = webauthn_origin(&app.state.settings.email_verification_app_url).to_string();
    let origin = origin.trim_end_matches('/');
    let credential =
        crafted_registration(&options, rp_id, origin, credential_id, client_data_extra);
    let finish = app
        .post_json_with_session(
            "/v1/auth/passkeys/registration/finish",
            serde_json::json!({ "name": "crafted", "credential": credential }),
        )
        .await;
    let status = finish.status();
    (status, finish.text().await.unwrap_or_default())
}

#[tokio::test]
async fn registration_finish_rejects_cross_origin_marks_and_long_credential_ids() {
    let mut app = TestApp::new().await;
    let user = app
        .insert_passkey_user(true, Some("TestPassword123!"))
        .await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let count = || async {
        count_user_passkeys(&app.state.db, user.id)
            .await
            .expect("count passkeys")
    };

    // 対照: 組んだ応答の形が正しければ通る（以下の 400 が、形の誤りでないことの裏づけ）
    let (status, body) = crafted_register(&app, &[7u8; 32], None).await;
    assert_eq!(status, StatusCode::CREATED, "control: {body}");
    // 仕様の上限ちょうど（1023 byte）は通る
    let (status, body) = crafted_register(&app, &[8u8; 1023], None).await;
    assert_eq!(status, StatusCode::CREATED, "1023 bytes: {body}");
    assert_eq!(count().await, 2);

    // 1024 byte は 400 で、保存されぬ
    let (status, body) = crafted_register(&app, &[9u8; 1024], None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "1024 bytes: {body}");
    assert_eq!(count().await, 2, "an oversized credential ID is not stored");

    // topOrigin（別の frame から呼ばれた印）は、webauthn-rs が登録では見ぬので、handler が断る
    let (status, body) = crafted_register(
        &app,
        &[10u8; 32],
        Some(("topOrigin", serde_json::json!("http://evil.example"))),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "topOrigin: {body}");
    assert!(body.contains("webauthn-error"), "{body}");
    assert_eq!(count().await, 2);
    // 断った finish は challenge とロックを残す（次の試験で縛る）ので、続きのために放す
    release_registration_lock(&app, user.id).await;

    // crossOrigin: true も断る
    let (status, body) = crafted_register(
        &app,
        &[11u8; 32],
        Some(("crossOrigin", serde_json::json!(true))),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "crossOrigin: {body}");
    assert_eq!(count().await, 2);
    release_registration_lock(&app, user.id).await;

    // 断った後も、正しい形はまた通る（状態を壊しておらぬ）
    let (status, body) = crafted_register(&app, &[12u8; 32], None).await;
    assert_eq!(status, StatusCode::CREATED, "after the rejections: {body}");
    assert_eq!(count().await, 3);

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn authentication_finish_rejects_cross_origin_marks_before_consuming_the_challenge() {
    let mut app = TestApp::new().await;
    let user = app
        .insert_passkey_user(true, Some("TestPassword123!"))
        .await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let (soft, _) = SoftToken::new(true).expect("softtoken");
    let mut wa = WebauthnAuthenticator::new(soft);
    soft_register_finish(&app, &mut wa, "key").await;
    app.reset_session_client();

    let start = app
        .post_json_with_session(
            "/v1/auth/passkeys/authentication/start",
            serde_json::json!({ "email": user.email }),
        )
        .await;
    assert_eq!(start.status(), StatusCode::OK);
    let json: serde_json::Value = start.json().await.expect("auth json");
    let challenge_id = json["challenge_id"]
        .as_str()
        .expect("challenge_id")
        .to_string();
    let mut options = json.clone();
    options
        .as_object_mut()
        .expect("object")
        .remove("challenge_id");
    let rcr: RequestChallengeResponse = serde_json::from_value(options).expect("parse rcr");
    let origin = webauthn_origin(&app.state.settings.email_verification_app_url);
    let genuine = serde_json::to_value(
        wa.do_authentication(origin, rcr)
            .expect("softtoken authentication"),
    )
    .expect("credential json");

    // crossOrigin: true と topOrigin を足した応答は 400。署名も壊れるが、handler が先に断るので、
    // challenge の状態は消えぬ（webauthn-rs まで進んでから失敗すると、状態が先に消える）
    for (title, tampered) in [
        (
            "crossOrigin",
            with_client_data_field(&genuine, "crossOrigin", serde_json::json!(true)),
        ),
        (
            "topOrigin",
            with_client_data_field(
                &genuine,
                "topOrigin",
                serde_json::json!("http://evil.example"),
            ),
        ),
    ] {
        let res = app
            .post_json_with_session(
                "/v1/auth/passkeys/authentication/finish",
                serde_json::json!({ "challenge_id": challenge_id, "credential": tampered }),
            )
            .await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{title}");
        let body = res.text().await.unwrap_or_default();
        assert!(body.contains("webauthn-error"), "{title}: {body}");
    }

    // 同じ challenge_id で、正しい応答が通る（状態が残っておった）。session もここで張られる
    let finish = app
        .post_json_with_session(
            "/v1/auth/passkeys/authentication/finish",
            serde_json::json!({ "challenge_id": challenge_id, "credential": genuine }),
        )
        .await;
    assert_eq!(
        finish.status(),
        StatusCode::NO_CONTENT,
        "genuine assertion after the rejected ones: {}",
        finish.text().await.unwrap_or_default()
    );

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn registration_finish_rejects_cross_origin_marks_before_consuming_the_challenge() {
    let mut app = TestApp::new().await;
    let user = app
        .insert_passkey_user(true, Some("TestPassword123!"))
        .await;
    app.login_session_no_content(&user.email, &user.password)
        .await;

    let start = app
        .post_json_with_session(
            "/v1/auth/passkeys/registration/start",
            serde_json::json!({}),
        )
        .await;
    assert_eq!(start.status(), StatusCode::OK, "registration start");
    let options: serde_json::Value = start.json().await.expect("start json");
    let rp_id = options["publicKey"]["rp"]["id"].as_str().expect("rp id");
    let origin = webauthn_origin(&app.state.settings.email_verification_app_url).to_string();
    let origin = origin.trim_end_matches('/');
    let finish = |credential: serde_json::Value| {
        app.post_json_with_session(
            "/v1/auth/passkeys/registration/finish",
            serde_json::json!({ "name": "crafted", "credential": credential }),
        )
    };

    // crossOrigin と topOrigin の応答は 400。handler が challenge を取り出す前に断るので、
    // challenge もロックも残る（webauthn-rs まで進んでから失敗すると、どちらも先に消える）
    for (title, extra) in [
        ("crossOrigin", ("crossOrigin", serde_json::json!(true))),
        (
            "topOrigin",
            ("topOrigin", serde_json::json!("http://evil.example")),
        ),
    ] {
        let credential = crafted_registration(&options, rp_id, origin, &[21u8; 32], Some(extra));
        let res = finish(credential).await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{title}");
        let body = res.text().await.unwrap_or_default();
        assert!(body.contains("webauthn-error"), "{title}: {body}");
    }
    assert!(
        passkey_challenges::registration_lock_held(&app.state.redis_client, user.id)
            .await
            .expect("lock state"),
        "the registration lock stays after a rejected response"
    );

    // start を呼び直さず、同じ challenge に対する正しい応答が通る
    let genuine = crafted_registration(&options, rp_id, origin, &[21u8; 32], None);
    let res = finish(genuine).await;
    assert_eq!(
        res.status(),
        StatusCode::CREATED,
        "genuine response after the rejected ones: {}",
        res.text().await.unwrap_or_default()
    );
    assert_eq!(
        count_user_passkeys(&app.state.db, user.id)
            .await
            .expect("count passkeys"),
        1
    );

    app.cleanup_user(user.id).await;
}

fn with_invalid_signature(credential: &serde_json::Value) -> serde_json::Value {
    let mut tampered = credential.clone();
    tampered["response"]["signature"] = serde_json::Value::String(b64url_encode(b"invalid"));
    tampered
}

/// 登録で作った認証器の中身を複製できるようにする（WebauthnAuthenticator は中身を取り出せない）。
#[derive(Clone)]
struct SharedSoftToken(Arc<Mutex<SoftToken>>);

impl webauthn_authenticator_rs::AuthenticatorBackend for SharedSoftToken {
    fn perform_register(
        &mut self,
        origin: Url,
        options: webauthn_rs_proto::PublicKeyCredentialCreationOptions,
        timeout_ms: u32,
    ) -> Result<
        webauthn_rs_proto::RegisterPublicKeyCredential,
        webauthn_authenticator_rs::prelude::WebauthnCError,
    > {
        self.0
            .lock()
            .expect("lock")
            .perform_register(origin, options, timeout_ms)
    }

    fn perform_auth(
        &mut self,
        origin: Url,
        options: webauthn_rs_proto::PublicKeyCredentialRequestOptions,
        timeout_ms: u32,
    ) -> Result<
        webauthn_rs_proto::PublicKeyCredential,
        webauthn_authenticator_rs::prelude::WebauthnCError,
    > {
        self.0
            .lock()
            .expect("lock")
            .perform_auth(origin, options, timeout_ms)
    }
}

async fn start_authentication(
    app: &TestApp,
    body: serde_json::Value,
) -> (String, RequestChallengeResponse) {
    // 回数制限の枠を試験ごとに分けるよう、毎回別の接続元として送る
    let start = app
        .client()
        .post(format!(
            "{}/v1/auth/passkeys/authentication/start",
            app.base_url
        ))
        .header("x-forwarded-for", crate::common::random_test_ip())
        .json(&body)
        .send()
        .await
        .expect("start request");
    assert_eq!(start.status(), StatusCode::OK, "authentication start");
    let mut json: serde_json::Value = start.json().await.expect("auth json");
    let challenge_id = json
        .as_object_mut()
        .expect("object")
        .remove("challenge_id")
        .expect("challenge_id")
        .as_str()
        .expect("challenge_id str")
        .to_string();
    let rcr: RequestChallengeResponse = serde_json::from_value(json).expect("parse rcr");
    (challenge_id, rcr)
}

// TASK-841: 署名を確かめる前に停止中かを判定すると、credential ID を知るだけで停止の有無が分かる。
#[tokio::test]
async fn invalid_signature_does_not_reveal_suspension() {
    let mut app = TestApp::new().await;
    let user = app
        .insert_passkey_user(true, Some("TestPassword123!"))
        .await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let (soft, _) = SoftToken::new(true).expect("softtoken");
    let mut wa = WebauthnAuthenticator::new(soft);
    soft_register_finish(&app, &mut wa, "key").await;

    let mut active: users::ActiveModel = users::Entity::find_by_id(user.id)
        .one(&app.state.db)
        .await
        .expect("load user")
        .expect("user")
        .into();
    active.is_suspended = Set(true);
    active.update(&app.state.db).await.expect("suspend");

    let stored_passkey = passkeys::Entity::find()
        .filter(passkeys::Column::UserId.eq(user.id))
        .one(&app.state.db)
        .await
        .expect("load passkey")
        .expect("passkey");
    let origin = webauthn_origin(&app.state.settings.email_verification_app_url);
    // SoftToken は discoverable credential を作れないので、discoverable のチャレンジには
    // 登録済みの credential を allowCredentials に足して署名し、userHandle を補う
    let discoverable_credential = |rcr: &mut RequestChallengeResponse, cred_id: &[u8]| {
        rcr.public_key.allow_credentials = vec![webauthn_rs_proto::AllowCredentials {
            type_: "public-key".to_string(),
            id: cred_id.to_vec().into(),
            transports: None,
        }];
    };
    let with_user_handle = |mut credential: serde_json::Value, user_id: Uuid| {
        credential["response"]["userHandle"] =
            serde_json::Value::String(b64url_encode(user_id.as_bytes()));
        credential
    };
    for discoverable in [false, true] {
        app.reset_session_client();
        let body = if discoverable {
            serde_json::json!({})
        } else {
            serde_json::json!({ "email": user.email })
        };
        let (challenge_id, mut rcr) = start_authentication(&app, body).await;
        if discoverable {
            discoverable_credential(&mut rcr, &stored_passkey.credential_id);
        }
        let mut genuine = serde_json::to_value(
            wa.do_authentication(origin.clone(), rcr)
                .expect("softtoken authentication"),
        )
        .expect("credential json");
        if discoverable {
            genuine = with_user_handle(genuine, user.id);
        }

        let bad = app
            .post_json_with_session(
                "/v1/auth/passkeys/authentication/finish",
                serde_json::json!({
                    "challenge_id": challenge_id,
                    "credential": with_invalid_signature(&genuine),
                }),
            )
            .await;
        assert_eq!(
            bad.status(),
            StatusCode::BAD_REQUEST,
            "discoverable={discoverable}: bad signature must not reveal suspension"
        );
        let body = bad.text().await.unwrap_or_default();
        assert!(body.contains("webauthn-error"), "{body}");

        // 対照: 正しい署名なら停止中として 403 になり、セッションは発行されない
        // （challenge は不正な応答で消費済みなので、新しい challenge で署名し直す）
        let (challenge_id, mut rcr) = start_authentication(
            &app,
            if discoverable {
                serde_json::json!({})
            } else {
                serde_json::json!({ "email": user.email })
            },
        )
        .await;
        if discoverable {
            discoverable_credential(&mut rcr, &stored_passkey.credential_id);
        }
        let mut genuine = serde_json::to_value(
            wa.do_authentication(origin.clone(), rcr)
                .expect("softtoken authentication"),
        )
        .expect("credential json");
        if discoverable {
            genuine = with_user_handle(genuine, user.id);
        }
        let good = app
            .post_json_with_session(
                "/v1/auth/passkeys/authentication/finish",
                serde_json::json!({
                    "challenge_id": challenge_id,
                    "credential": genuine,
                }),
            )
            .await;
        assert_eq!(
            good.status(),
            StatusCode::FORBIDDEN,
            "discoverable={discoverable}"
        );
        let body = good.text().await.unwrap_or_default();
        assert!(body.contains("account-suspended"), "{body}");
    }

    app.cleanup_user(user.id).await;
}

// TASK-842: 同じ credential の同時認証で sign_count の検査と更新が分かれず、1 本だけ通る。
#[tokio::test]
async fn concurrent_authentication_with_same_counter_accepts_only_one() {
    let mut app = TestApp::new().await;
    let user = app
        .insert_passkey_user(true, Some("TestPassword123!"))
        .await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let (soft, _) = SoftToken::new(true).expect("softtoken");
    let shared = SharedSoftToken(Arc::new(Mutex::new(soft)));
    let mut wa = WebauthnAuthenticator::new(shared.clone());
    soft_register_finish(&app, &mut wa, "key").await;

    let snapshot = shared
        .0
        .lock()
        .expect("lock")
        .to_cbor()
        .expect("serialize softtoken");
    let clone_token = || -> SoftToken { SoftToken::from_cbor(&snapshot).expect("clone softtoken") };
    let mut wa1 = WebauthnAuthenticator::new(clone_token());
    let mut wa2 = WebauthnAuthenticator::new(clone_token());
    app.reset_session_client();

    let origin = webauthn_origin(&app.state.settings.email_verification_app_url);
    let (challenge1, rcr1) =
        start_authentication(&app, serde_json::json!({ "email": user.email })).await;
    let (challenge2, rcr2) =
        start_authentication(&app, serde_json::json!({ "email": user.email })).await;
    let cred1 = serde_json::to_value(wa1.do_authentication(origin.clone(), rcr1).expect("auth1"))
        .expect("cred1 json");
    let cred2 = serde_json::to_value(wa2.do_authentication(origin, rcr2).expect("auth2"))
        .expect("cred2 json");

    // 両方の要求が署名の検証まで進んで更新で待つよう、UPDATE を表ロックで止める
    let txn = app.state.db.begin().await.expect("begin lock txn");
    txn.execute_unprepared("LOCK TABLE passkeys IN SHARE MODE")
        .await
        .expect("lock table");

    let base = app.base_url.clone();
    let client1 = app.client().clone();
    let client2 = app.client().clone();
    let body1 = serde_json::json!({ "challenge_id": challenge1, "credential": cred1 });
    let body2 = serde_json::json!({ "challenge_id": challenge2, "credential": cred2 });
    let url = format!("{base}/v1/auth/passkeys/authentication/finish");
    let url1 = url.clone();
    let url2 = url;
    let t1 = tokio::spawn(async move {
        client1
            .post(url1)
            .json(&body1)
            .send()
            .await
            .expect("req1")
            .status()
    });
    let t2 = tokio::spawn(async move {
        client2
            .post(url2)
            .json(&body2)
            .send()
            .await
            .expect("req2")
            .status()
    });
    tokio::time::sleep(Duration::from_millis(800)).await;
    txn.rollback().await.expect("release lock");

    let s1 = t1.await.expect("join1");
    let s2 = t2.await.expect("join2");
    let successes = [s1, s2]
        .iter()
        .filter(|s| **s == StatusCode::NO_CONTENT)
        .count();
    let rejected = [s1, s2]
        .iter()
        .filter(|s| **s == StatusCode::UNAUTHORIZED)
        .count();
    assert_eq!(
        successes, 1,
        "exactly one concurrent authentication succeeds: {s1} {s2}"
    );
    assert_eq!(
        rejected, 1,
        "the other is rejected as invalid credentials: {s1} {s2}"
    );

    let stored = passkeys::Entity::find()
        .filter(passkeys::Column::UserId.eq(user.id))
        .one(&app.state.db)
        .await
        .expect("load passkey")
        .expect("passkey");
    assert_eq!(stored.sign_count, 1, "sign_count is not rolled back");

    // 正規の認証器で次へ進めて sign_count = 2 にする
    app.reset_session_client();
    let (challenge3, rcr3) =
        start_authentication(&app, serde_json::json!({ "email": user.email })).await;
    let cred3 = serde_json::to_value(
        wa1.do_authentication(
            webauthn_origin(&app.state.settings.email_verification_app_url),
            rcr3,
        )
        .expect("next auth"),
    )
    .expect("cred3 json");
    let res = app
        .post_json_with_session(
            "/v1/auth/passkeys/authentication/finish",
            serde_json::json!({ "challenge_id": challenge3, "credential": cred3 }),
        )
        .await;
    assert_eq!(
        res.status(),
        StatusCode::NO_CONTENT,
        "next counter succeeds: {}",
        res.text().await.unwrap_or_default()
    );
    let stored = passkeys::Entity::find()
        .filter(passkeys::Column::UserId.eq(user.id))
        .one(&app.state.db)
        .await
        .expect("load passkey")
        .expect("passkey");
    assert_eq!(stored.sign_count, 2);

    // 古いカウンター (1) の署名は 401 invalid-credentials で拒否され、sign_count も巻き戻らない
    app.reset_session_client();
    let (challenge4, rcr4) =
        start_authentication(&app, serde_json::json!({ "email": user.email })).await;
    let mut stale = WebauthnAuthenticator::new(clone_token());
    let cred4 = serde_json::to_value(
        stale
            .do_authentication(
                webauthn_origin(&app.state.settings.email_verification_app_url),
                rcr4,
            )
            .expect("stale auth"),
    )
    .expect("cred4 json");
    let res = app
        .post_json_with_session(
            "/v1/auth/passkeys/authentication/finish",
            serde_json::json!({ "challenge_id": challenge4, "credential": cred4 }),
        )
        .await;
    let status = res.status();
    let body = res.text().await.unwrap_or_default();
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "stale counter must be rejected: {status} {body}"
    );
    assert!(body.contains("invalid-credentials"), "{body}");
    let stored = passkeys::Entity::find()
        .filter(passkeys::Column::UserId.eq(user.id))
        .one(&app.state.db)
        .await
        .expect("load passkey")
        .expect("passkey");
    assert_eq!(stored.sign_count, 2, "sign_count is not rolled back");

    app.cleanup_user(user.id).await;
}

// TASK-843: authentication/start は接続元ごとに回数制限される。
#[tokio::test]
async fn authentication_start_is_rate_limited_per_client() {
    let app = TestApp::new().await;
    let user = app
        .insert_passkey_user(true, Some("TestPassword123!"))
        .await;
    let url = format!("{}/v1/auth/passkeys/authentication/start", app.base_url);
    let ip = crate::common::random_test_ip();
    let limit = passkey_challenges::AUTH_START_RATE_LIMIT;

    for i in 0..limit {
        let body = if i % 2 == 0 {
            serde_json::json!({ "email": user.email })
        } else {
            serde_json::json!({})
        };
        let res = app
            .client()
            .post(&url)
            .header("x-forwarded-for", &ip)
            .json(&body)
            .send()
            .await
            .expect("start request");
        assert_eq!(res.status(), StatusCode::OK, "call {i} within the limit");
    }

    for body in [
        serde_json::json!({ "email": user.email }),
        serde_json::json!({ "email": "nobody@example.com" }),
        serde_json::json!({}),
    ] {
        let res = app
            .client()
            .post(&url)
            .header("x-forwarded-for", &ip)
            .json(&body)
            .send()
            .await
            .expect("over-limit start request");
        assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
        let text = res.text().await.unwrap_or_default();
        assert!(text.contains("too-many-requests"), "{text}");
    }

    // 別の接続元は通る
    let other = crate::common::random_test_ip();
    let res = app
        .client()
        .post(&url)
        .header("x-forwarded-for", &other)
        .json(&serde_json::json!({}))
        .send()
        .await
        .expect("other client start request");
    assert_eq!(res.status(), StatusCode::OK);

    app.cleanup_user(user.id).await;
}

/// 認証の後に停止・強制削除された利用者に、パスキーと OAuth 連携を足さない。
#[tokio::test]
async fn suspended_user_cannot_gain_credentials() {
    let app = TestApp::new().await;
    let user = app.insert_user(false, true).await;

    let passkey =
        insert_passkey_under_user_lock(&app.state.db, user.id, dummy_passkey_model(1)).await;
    let link = service::oauth::connections::resolve_user_and_connection(
        &app.state.db,
        &app.state.oauth_settings,
        "gitlab",
        "gitlab",
        None,
        &auth_core::provider::ProviderUserInfo {
            provider_user_id: Uuid::new_v4().to_string(),
            email: None,
            email_verified: None,
            username: "late-link".into(),
            avatar_url: None,
        },
        &auth_core::client::TokenResponse {
            access_token: "token".into(),
            refresh_token: None,
            expires_at: None,
        },
        Some(user.id),
    )
    .await
    .map(|_| ());

    assert!(matches!(passkey, Err(AuthError::Suspended)), "{passkey:?}");
    assert!(
        matches!(link, Err(service::oauth::OAuthError::AccountSuspended)),
        "{link:?}"
    );
    assert_eq!(app.count_connections_for_user(user.id).await, 0);

    app.cleanup_user(user.id).await;
}
