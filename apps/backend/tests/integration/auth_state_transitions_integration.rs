// 認証状態の遷移（docs/dev/features/auth/2fa.md）。
// - TOTP のセットアップと初回検証が同時に走っても、読み込んでいない秘密で 2FA が有効にならない
// - 半認証のセッションをログアウトできる
// - パスキーのログインは、前のログインの半認証を引き継がない

use crate::common::{TestApp, TestUser, current_totp_code, secret_from_otpauth_uri};
use crate::webauthn_integration::{soft_register_finish, webauthn_origin};
use axum::http::StatusCode;
use entity::{totp_credentials, users};
use sea_orm::EntityTrait;
use service::totp::{mark_totp_verified, replace_unverified_totp_secret, verify_totp_code};
use std::time::Duration;
use webauthn_authenticator_rs::prelude::WebauthnAuthenticator;
use webauthn_authenticator_rs::softtoken::SoftToken;
use webauthn_rs::prelude::RequestChallengeResponse;

/// セットアップを始め、返った秘密を返す。
async fn start_setup_secret(app: &TestApp) -> String {
    let setup = app
        .post_json_with_session("/v1/auth/2fa/totp/setup", serde_json::json!({}))
        .await;
    assert_eq!(setup.status(), StatusCode::OK, "totp setup");
    let body: serde_json::Value = setup.json().await.expect("setup json");
    secret_from_otpauth_uri(body["otpauth_uri"].as_str().expect("otpauth_uri"))
}

/// セットアップを始め、返った秘密の今のコードを返す。
async fn start_setup(app: &TestApp, user: &TestUser) -> String {
    let secret = start_setup_secret(app).await;
    current_totp_code(&secret, &app.state.settings.totp_issuer, &user.email)
}

/// サーバーと同じ照合（前後 1 ステップの窓）で、コードがその秘密に通るか。
fn accepts(app: &TestApp, user: &TestUser, secret: &str, code: &str) -> bool {
    verify_totp_code(secret, &app.state.settings.totp_issuer, &user.email, code)
        .expect("verify totp code")
}

async fn credential(app: &TestApp, user_id: uuid::Uuid) -> Option<totp_credentials::Model> {
    totp_credentials::Entity::find_by_id(user_id)
        .one(&app.state.db)
        .await
        .expect("load totp credential")
}

async fn totp_enabled(app: &TestApp, user_id: uuid::Uuid) -> bool {
    users::Entity::find_by_id(user_id)
        .one(&app.state.db)
        .await
        .expect("load user")
        .expect("user")
        .totp_enabled
}

#[tokio::test]
async fn stale_secret_cannot_enable_totp() {
    let mut app = TestApp::new().await;
    let user = app.insert_user_default().await;
    app.login_session_no_content(&user.email, &user.password)
        .await;

    start_setup(&app, &user).await;
    let first = credential(&app, user.id).await.expect("first secret");
    start_setup(&app, &user).await;
    let second = credential(&app, user.id).await.expect("second secret");
    assert_ne!(first.secret_enc, second.secret_enc);

    let db = &app.state.db;
    assert!(
        !mark_totp_verified(db, user.id, &first.secret_enc, 0)
            .await
            .expect("mark stale"),
        "入れ替わった秘密では検証済みにしない"
    );
    assert!(!credential(&app, user.id).await.expect("row").is_verified);

    // 対照: 今の秘密なら 1 度だけ検証済みにできる
    assert!(
        mark_totp_verified(db, user.id, &second.secret_enc, 0)
            .await
            .expect("mark current")
    );
    assert!(credential(&app, user.id).await.expect("row").is_verified);
    assert!(
        !mark_totp_verified(db, user.id, &second.secret_enc, 0)
            .await
            .expect("mark twice")
    );

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn setup_does_not_replace_a_verified_secret() {
    let mut app = TestApp::new().await;
    let db = app.state.db.clone();

    // 対照: 未検証の行は置き換わる
    let pending = app.insert_user_default().await;
    app.login_session_no_content(&pending.email, &pending.password)
        .await;
    start_setup(&app, &pending).await;
    assert!(
        replace_unverified_totp_secret(&db, pending.id, "replaced")
            .await
            .expect("replace pending")
    );
    let row = credential(&app, pending.id).await.expect("row");
    assert_eq!(row.secret_enc, "replaced");
    assert!(!row.is_verified);

    let user = app.insert_user_default().await;
    app.enable_2fa(&user).await;
    let before = credential(&app, user.id).await.expect("verified row");
    assert!(
        !replace_unverified_totp_secret(&db, user.id, "replaced")
            .await
            .expect("replace verified")
    );
    let after = credential(&app, user.id).await.expect("verified row");
    assert_eq!(after.secret_enc, before.secret_enc);
    assert!(after.is_verified);

    app.cleanup_user(pending.id).await;
    app.cleanup_user(user.id).await;
}

/// verify-setup と 2 回目の setup を同時に送っても、検証に使った秘密以外で 2FA が有効にならず、
/// 有効になった後の setup が検証済みの行を消さない。
#[tokio::test]
async fn concurrent_setup_and_verify_setup_keep_totp_consistent() {
    let mut app = TestApp::new().await;
    for round in 0..40 {
        app.reset_session_client();
        let user = app.insert_user_default().await;
        app.login_session_no_content(&user.email, &user.password)
            .await;
        let code = start_setup(&app, &user).await;
        let first = credential(&app, user.id).await.expect("first secret");

        // 同時に送るだけでは重なり方が偏るので、回ごとに片方を 0〜3 ms 遅らせる
        let offset = Duration::from_millis(round % 4);
        let (verify_delay, setup_delay) = if round % 8 < 4 {
            (offset, Duration::ZERO)
        } else {
            (Duration::ZERO, offset)
        };
        let (verify, setup) = tokio::join!(
            async {
                tokio::time::sleep(verify_delay).await;
                app.post_json_with_session(
                    "/v1/auth/2fa/totp/verify-setup",
                    serde_json::json!({ "code": code }),
                )
                .await
            },
            async {
                tokio::time::sleep(setup_delay).await;
                app.post_json_with_session("/v1/auth/2fa/totp/setup", serde_json::json!({}))
                    .await
            },
        );
        let (verify, setup_body) = (verify.status(), setup);
        let setup = setup_body.status();
        let row = credential(&app, user.id).await;
        let enabled = totp_enabled(&app, user.id).await;

        // setup が先に秘密を替え、古いコードが新しい秘密の照合窓でも偶然通った回は、正しい有効化なので確かめない
        if verify == StatusCode::OK && setup == StatusCode::OK {
            let body: serde_json::Value = setup_body.json().await.expect("setup json");
            let replaced =
                secret_from_otpauth_uri(body["otpauth_uri"].as_str().expect("otpauth_uri"));
            if accepts(&app, &user, &replaced, &code) {
                app.cleanup_user(user.id).await;
                continue;
            }
        }

        if verify == StatusCode::OK {
            let row = row.as_ref().expect("verified row");
            assert!(row.is_verified, "round {round}: 有効化した行が検証済み");
            assert_eq!(
                row.secret_enc, first.secret_enc,
                "round {round}: 検証に使った秘密のまま"
            );
            // 409 か、verify-setup がセッションを作り直した後に古い cookie で届けば 401
            assert!(
                matches!(setup, StatusCode::CONFLICT | StatusCode::UNAUTHORIZED),
                "round {round}: 有効化と同時の setup は成功しない: {setup}"
            );
        } else {
            assert!(
                !enabled,
                "round {round}: verify-setup {verify} で有効化しない"
            );
        }
        if enabled {
            assert!(
                row.is_some_and(|r| r.is_verified),
                "round {round}: totp_enabled なら検証済みの行がある"
            );
        }

        app.cleanup_user(user.id).await;
    }
}

#[tokio::test]
async fn sequential_resetup_rejects_the_old_code() {
    let mut app = TestApp::new().await;
    let user = app.insert_user_default().await;
    app.login_session_no_content(&user.email, &user.password)
        .await;

    let old_code = start_setup(&app, &user).await;
    let new_secret = start_setup_secret(&app).await;
    let new_code = current_totp_code(&new_secret, &app.state.settings.totp_issuer, &user.email);
    // 古いコードが新しい秘密の照合窓でも偶然通るときは、拒否を確かめられない
    if !accepts(&app, &user, &new_secret, &old_code) {
        let old = app
            .post_json_with_session(
                "/v1/auth/2fa/totp/verify-setup",
                serde_json::json!({ "code": old_code }),
            )
            .await;
        assert_eq!(old.status(), StatusCode::UNAUTHORIZED);
        assert!(
            old.text()
                .await
                .unwrap_or_default()
                .contains("invalid-2fa-code")
        );
        assert!(!totp_enabled(&app, user.id).await);
    }

    let new = app
        .post_json_with_session(
            "/v1/auth/2fa/totp/verify-setup",
            serde_json::json!({ "code": new_code }),
        )
        .await;
    assert_eq!(new.status(), StatusCode::OK);
    assert!(totp_enabled(&app, user.id).await);

    app.cleanup_user(user.id).await;
}

/// 同じコードの verify-setup を 2 つ同時に送っても、成功は高々 1 つで、
/// その応答のリカバリーコードが後の verify-setup で無効にならない。
#[tokio::test]
async fn double_verify_setup_keeps_the_returned_recovery_codes() {
    let mut app = TestApp::new().await;
    for round in 0..10 {
        app.reset_session_client();
        let user = app.insert_user_default().await;
        app.login_session_no_content(&user.email, &user.password)
            .await;
        let code = start_setup(&app, &user).await;

        let body = serde_json::json!({ "code": code });
        let (r1, r2) = tokio::join!(
            app.post_json_with_session("/v1/auth/2fa/totp/verify-setup", body.clone()),
            app.post_json_with_session("/v1/auth/2fa/totp/verify-setup", body.clone()),
        );
        let mut issued = Vec::new();
        for response in [r1, r2] {
            if response.status() == StatusCode::OK {
                let json: serde_json::Value = response.json().await.expect("verify-setup json");
                issued.push(
                    json["recovery_codes"][0]
                        .as_str()
                        .expect("recovery code")
                        .to_string(),
                );
            }
        }
        assert_eq!(issued.len(), 1, "round {round}: 成功は 1 つだけ");

        app.reset_session_client();
        app.login_half_authed(&user).await;
        let verify = app
            .post_json_with_session(
                "/v1/auth/2fa/verify",
                serde_json::json!({ "recovery_code": issued[0] }),
            )
            .await;
        assert_eq!(
            verify.status(),
            StatusCode::NO_CONTENT,
            "round {round}: 返したリカバリーコードが使える"
        );

        app.cleanup_user(user.id).await;
    }
}

#[tokio::test]
async fn half_authed_session_can_log_out() {
    let mut app = TestApp::new().await;
    let user = app.insert_user_default().await;
    app.enable_2fa(&user).await;
    app.login_half_authed(&user).await;

    let logout = app
        .post_json_with_session("/v1/auth/logout", serde_json::json!({}))
        .await;
    assert_eq!(logout.status(), StatusCode::NO_CONTENT);
    assert_eq!(app.get_me().await.status(), StatusCode::UNAUTHORIZED);
    let verify = app
        .post_json_with_session(
            "/v1/auth/2fa/verify",
            serde_json::json!({ "code": "000000" }),
        )
        .await;
    // 半認証の印も消えるので、2FA の検証も受け付けない（半認証でないセッションは 403）
    assert_eq!(verify.status(), StatusCode::FORBIDDEN);

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn fully_authed_logout_and_anonymous_logout() {
    let mut app = TestApp::new().await;
    let user = app.insert_user_default().await;
    app.login_session_no_content(&user.email, &user.password)
        .await;

    let logout = app
        .post_json_with_session("/v1/auth/logout", serde_json::json!({}))
        .await;
    assert_eq!(logout.status(), StatusCode::NO_CONTENT);
    assert_eq!(app.get_me().await.status(), StatusCode::UNAUTHORIZED);

    // セッションが無ければ 401
    let again = app
        .post_json_with_session("/v1/auth/logout", serde_json::json!({}))
        .await;
    assert_eq!(again.status(), StatusCode::UNAUTHORIZED);

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn passkey_login_clears_a_leftover_half_authed_flag() {
    let mut app = TestApp::new().await;
    let user = app
        .insert_passkey_user(true, Some("TestPassword123!"))
        .await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let (soft, _) = SoftToken::new(true).expect("softtoken");
    let mut wa = WebauthnAuthenticator::new(soft);
    soft_register_finish(&app, &mut wa, "key").await;
    app.enable_2fa(&user).await;

    app.login_half_authed(&user).await;
    assert_eq!(app.get_me().await.status(), StatusCode::FORBIDDEN);

    // 同じ cookie のまま、パスキーでログインし直す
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
    let cred = wa
        .do_authentication(origin, rcr)
        .expect("softtoken authentication");
    let finish = app
        .post_json_with_session(
            "/v1/auth/passkeys/authentication/finish",
            serde_json::json!({ "challenge_id": challenge_id, "credential": cred }),
        )
        .await;
    assert_eq!(finish.status(), StatusCode::NO_CONTENT);

    assert_eq!(app.get_me().await.status(), StatusCode::OK);

    app.cleanup_user(user.id).await;
}
