use crate::common::{
    TestApp, TestUser, current_totp_code, insert_tenant, json_body, secret_from_otpauth_uri,
};
use axum::http::StatusCode;
use entity::{recovery_codes, scopes::Scope, totp_credentials, users};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseBackend, EntityTrait,
    PaginatorTrait, QueryFilter, Statement, TransactionTrait,
};
use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

const REGENERATE: &str = "/v1/auth/2fa/recovery-codes/regenerate";

/// 有効化（verify-setup）で使った時間枠は再利用できないので、印を消してから同じ枠のコードで通す。
async fn login_with_totp(app: &mut TestApp, user: &TestUser, secret: &str) {
    app.login_half_authed(user).await;
    reset_last_used_step(app, user.id).await;
    let code = current_totp_code(secret, &app.state.settings.totp_issuer, &user.email);
    let verify = app
        .post_json_with_session("/v1/auth/2fa/verify", serde_json::json!({ "code": code }))
        .await;
    assert_eq!(verify.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn auth_2fa_integration_suite() {
    // Test 1: AuthUser rejects half_authed session on /me
    {
        let mut app = TestApp::new().await;
        let user = app.insert_user_default().await;
        let _enabled = app.enable_2fa(&user).await;
        app.login_half_authed(&user).await;

        let me = app.get_with_session("/v1/auth/me").await;
        assert_eq!(me.status(), StatusCode::FORBIDDEN);

        app.cleanup_user(user.id).await;
    }

    // Test 2: HalfAuthedUser accepts POST /2fa/verify
    {
        let mut app = TestApp::new().await;
        let user = app.insert_user_default().await;
        let enabled = app.enable_2fa(&user).await;
        app.login_half_authed(&user).await;

        let recovery = &enabled.recovery_codes[0];
        let verify = app
            .post_json_with_session(
                "/v1/auth/2fa/verify",
                serde_json::json!({ "recovery_code": recovery }),
            )
            .await;
        assert_eq!(verify.status(), StatusCode::NO_CONTENT);

        let me = app.get_with_session("/v1/auth/me").await;
        assert_eq!(me.status(), StatusCode::OK);

        app.cleanup_user(user.id).await;
    }

    // Test 3: Recovery code single-use
    {
        let mut app = TestApp::new().await;
        let user = app.insert_user_default().await;
        let enabled = app.enable_2fa(&user).await;
        let code = enabled.recovery_codes[1].clone();

        app.login_half_authed(&user).await;
        let first = app
            .post_json_with_session(
                "/v1/auth/2fa/verify",
                serde_json::json!({ "recovery_code": code }),
            )
            .await;
        assert_eq!(first.status(), StatusCode::NO_CONTENT);

        app.reset_session_client();
        app.login_half_authed(&user).await;
        let second = app
            .post_json_with_session(
                "/v1/auth/2fa/verify",
                serde_json::json!({ "recovery_code": code }),
            )
            .await;
        assert_eq!(second.status(), StatusCode::UNAUTHORIZED);

        app.cleanup_user(user.id).await;
    }

    // Test 4: Concurrent recovery consume — exactly one succeeds
    {
        let mut app = TestApp::new().await;
        let user = app.insert_user_default().await;
        let enabled = app.enable_2fa(&user).await;
        let recovery = enabled.recovery_codes[2].clone();
        app.login_half_authed(&user).await;

        let base = app.base_url.clone();
        let client = app.client().clone();
        let body = serde_json::json!({ "recovery_code": recovery });

        let (r1, r2) = tokio::join!(
            client
                .post(format!("{base}/v1/auth/2fa/verify"))
                .json(&body)
                .send(),
            client
                .post(format!("{base}/v1/auth/2fa/verify"))
                .json(&body)
                .send(),
        );
        let s1 = r1.expect("req1").status();
        let s2 = r2.expect("req2").status();
        let successes = [s1, s2]
            .iter()
            .filter(|s| **s == StatusCode::NO_CONTENT)
            .count();
        assert_eq!(successes, 1, "only one concurrent consume may succeed");

        app.cleanup_user(user.id).await;
    }

    // Test 5: Lockout after repeated invalid codes
    {
        let mut app = TestApp::new().await;
        let user = app.insert_user_default().await;
        let _enabled = app.enable_2fa(&user).await;
        app.login_half_authed(&user).await;

        for attempt in 1..=4 {
            let bad = app
                .post_json_with_session(
                    "/v1/auth/2fa/verify",
                    serde_json::json!({ "code": "000000" }),
                )
                .await;
            assert_eq!(
                bad.status(),
                StatusCode::UNAUTHORIZED,
                "attempt {attempt} should be 401"
            );
        }

        let fifth = app
            .post_json_with_session(
                "/v1/auth/2fa/verify",
                serde_json::json!({ "code": "000000" }),
            )
            .await;
        assert_eq!(
            fifth.status(),
            StatusCode::TOO_MANY_REQUESTS,
            "5th failure must return 429 immediately"
        );

        app.cleanup_user(user.id).await;
    }

    // Test 6: Tenant require_2fa blocks DELETE /2fa/totp
    {
        let mut app = TestApp::new().await;
        let user = app.insert_user_default().await;
        let enabled = app.enable_2fa(&user).await;

        app.login_half_authed(&user).await;
        let verify = app
            .post_json_with_session(
                "/v1/auth/2fa/verify",
                serde_json::json!({ "recovery_code": &enabled.recovery_codes[0] }),
            )
            .await;
        assert_eq!(verify.status(), StatusCode::NO_CONTENT);

        let display_id = format!("req2fa-{}", &user.id.to_string()[..8]);
        let create = app
            .post_json_with_session(
                "/v1/tenants",
                serde_json::json!({
                    "display_id": display_id,
                    "name": "Require 2FA Tenant",
                    "description": "",
                    "icon_url": ""
                }),
            )
            .await;
        assert_eq!(create.status(), StatusCode::CREATED);
        let tenant: serde_json::Value = create.json().await.expect("tenant json");
        let tenant_id = tenant["id"].as_str().expect("tenant id");

        let policy = app
            .post_json_with_session(
                &format!("/v1/tenants/{tenant_id}/require-2fa"),
                serde_json::json!({ "enabled": true }),
            )
            .await;
        assert_eq!(policy.status(), StatusCode::OK);

        let delete = app
            .delete_json_with_session(
                "/v1/auth/2fa/totp",
                serde_json::json!({ "recovery_code": &enabled.recovery_codes[1] }),
            )
            .await;
        assert_eq!(delete.status(), StatusCode::FORBIDDEN);

        let user_row = users::Entity::find_by_id(user.id)
            .one(&app.state.db)
            .await
            .expect("load user")
            .expect("user exists");
        assert!(
            user_row.totp_enabled,
            "totp_enabled must remain true after forbidden delete"
        );

        let cred_count = totp_credentials::Entity::find()
            .filter(totp_credentials::Column::UserId.eq(user.id))
            .count(&app.state.db)
            .await
            .expect("count totp credentials");
        assert!(
            cred_count > 0,
            "totp_credentials must not be deleted on forbidden delete"
        );

        app.cleanup_user(user.id).await;
    }

    // Test 7: Suspended user cannot POST /2fa/verify with existing half_authed session
    {
        let mut app = TestApp::new().await;
        let user = app.insert_user_default().await;
        let _enabled = app.enable_2fa(&user).await;
        app.login_half_authed(&user).await;
        let half_authed_client = app.session_client();

        let admin = app.insert_user(true, false).await;
        app.reset_session_client();
        app.login_session_no_content(&admin.email, &admin.password)
            .await;

        let suspend = app
            .patch_json_with_session(
                &format!("/v1/admin/users/{}", user.id),
                serde_json::json!({ "is_suspended": true }),
            )
            .await;
        assert_eq!(suspend.status(), StatusCode::OK);

        let verify = half_authed_client
            .post(format!("{}/v1/auth/2fa/verify", app.base_url()))
            .json(&serde_json::json!({ "code": "000000" }))
            .send()
            .await
            .expect("verify request");
        assert_eq!(verify.status(), StatusCode::FORBIDDEN);
        let body = verify.text().await.expect("verify body");
        assert!(
            body.contains("account-suspended"),
            "expected account-suspended in body, got: {body}"
        );

        app.cleanup_user(user.id).await;
        app.cleanup_user(admin.id).await;
    }

    // Test 8: Concurrent attempts cannot exceed the attempt limit
    {
        let mut app = TestApp::new().await;
        let user = app.insert_user_default().await;
        let enabled = app.enable_2fa(&user).await;
        app.login_half_authed(&user).await;

        // 有効なコードは失敗にならず修正前は回数が増えないので、検証まで進んだ件数が成功数に出る。
        // 成功は回数を消すため、recovery_codes をロックして全件が検証前に揃うまで成功させない
        let lock = app.state.db.begin().await.expect("begin lock");
        lock.execute_unprepared("LOCK TABLE recovery_codes IN ACCESS EXCLUSIVE MODE")
            .await
            .expect("lock recovery_codes");

        // 共有プール（既定 10 本）でロック待ちの要求が接続を持つので 7 件に抑える
        let requests: Vec<_> = enabled.recovery_codes[..7]
            .iter()
            .map(|code| {
                let request = app
                    .client()
                    .post(format!("{}/v1/auth/2fa/verify", app.base_url))
                    .json(&serde_json::json!({ "recovery_code": code }));
                tokio::spawn(async move { request.send().await.expect("verify request").status() })
            })
            .collect();
        let mut settled = false;
        for _ in 0..500 {
            let waiting: i64 = lock
                .query_one_raw(Statement::from_string(
                    DatabaseBackend::Postgres,
                    "SELECT count(*) AS n FROM pg_locks \
                     WHERE NOT granted AND relation = 'recovery_codes'::regclass",
                ))
                .await
                .expect("count lock waiters")
                .expect("count row")
                .try_get("", "n")
                .expect("waiter count");
            let finished = requests.iter().filter(|r| r.is_finished()).count();
            if waiting as usize + finished == requests.len() {
                settled = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(settled, "requests must reach the lock or finish");
        lock.commit().await.expect("release lock");

        let statuses: Vec<StatusCode> = futures::future::join_all(requests)
            .await
            .into_iter()
            .map(|r| r.expect("verify task"))
            .collect();
        let verified = statuses
            .iter()
            .filter(|s| **s == StatusCode::NO_CONTENT)
            .count();
        assert!(
            verified <= 5,
            "only 5 attempts may reach verification, got {statuses:?}"
        );
        assert!(
            statuses
                .iter()
                .all(|s| *s == StatusCode::NO_CONTENT || *s == StatusCode::TOO_MANY_REQUESTS),
            "attempts beyond the limit must be 429, got {statuses:?}"
        );

        app.cleanup_user(user.id).await;
    }

    // Test 9: A valid code within the limit passes and clears the counter
    {
        let mut app = TestApp::new().await;
        let user = app.insert_user_default().await;
        let enabled = app.enable_2fa(&user).await;
        app.login_half_authed(&user).await;

        for attempt in 1..=4 {
            let bad = app
                .post_json_with_session(
                    "/v1/auth/2fa/verify",
                    serde_json::json!({ "code": "000000" }),
                )
                .await;
            assert_eq!(
                bad.status(),
                StatusCode::UNAUTHORIZED,
                "attempt {attempt} should be 401"
            );
        }
        let fifth = app
            .post_json_with_session(
                "/v1/auth/2fa/verify",
                serde_json::json!({ "recovery_code": &enabled.recovery_codes[0] }),
            )
            .await;
        assert_eq!(
            fifth.status(),
            StatusCode::NO_CONTENT,
            "valid 5th attempt must pass"
        );

        app.reset_session_client();
        app.login_half_authed(&user).await;
        for attempt in 1..=4 {
            let bad = app
                .post_json_with_session(
                    "/v1/auth/2fa/verify",
                    serde_json::json!({ "code": "000000" }),
                )
                .await;
            assert_eq!(
                bad.status(),
                StatusCode::UNAUTHORIZED,
                "attempt {attempt} after success should be 401"
            );
        }

        app.cleanup_user(user.id).await;
    }
}

#[tokio::test]
async fn regenerate_recovery_codes_replaces_old_codes() {
    let mut app = TestApp::new().await;
    let user = app.insert_user_default().await;
    let enabled = app.enable_2fa(&user).await;
    login_with_totp(&mut app, &user, &enabled.totp_secret).await;
    // ログインで使った時間枠のコードを再生成にもう一度使うため
    reset_last_used_step(&app, user.id).await;

    let code = current_totp_code(
        &enabled.totp_secret,
        &app.state.settings.totp_issuer,
        &user.email,
    );
    let res = app
        .post_json_with_session(REGENERATE, serde_json::json!({ "code": code }))
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    let body = json_body(res).await;
    let new_codes: Vec<String> =
        serde_json::from_value(body["recovery_codes"].clone()).expect("recovery_codes array");
    assert_eq!(new_codes.len(), 10);
    assert!(new_codes.iter().all(|c| !c.is_empty()));

    let new_set: HashSet<&str> = new_codes.iter().map(String::as_str).collect();
    assert_eq!(new_set.len(), 10, "regenerated codes must be unique");

    let old_set: HashSet<&str> = enabled.recovery_codes.iter().map(String::as_str).collect();
    assert!(
        new_set.is_disjoint(&old_set),
        "regenerated codes must not overlap initial codes"
    );

    let rows = recovery_codes::Entity::find()
        .filter(recovery_codes::Column::UserId.eq(user.id))
        .all(&app.state.db)
        .await
        .expect("load recovery codes");
    assert_eq!(rows.len(), 10);
    assert!(rows.iter().all(|row| row.used_at.is_none()));

    let expected_hashes: HashSet<String> = new_codes
        .iter()
        .map(|c| {
            let normalized = service::totp::normalize_recovery_code(c);
            service::totp::hash_recovery_code(&normalized, &app.state.settings.recovery_code_secret)
                .expect("hash recovery code")
        })
        .collect();
    let actual_hashes: HashSet<String> = rows.into_iter().map(|row| row.code_hash).collect();
    assert_eq!(actual_hashes, expected_hashes);

    app.reset_session_client();
    app.login_half_authed(&user).await;

    let old_verify = app
        .post_json_with_session(
            "/v1/auth/2fa/verify",
            serde_json::json!({ "recovery_code": &enabled.recovery_codes[0] }),
        )
        .await;
    assert_eq!(old_verify.status(), StatusCode::UNAUTHORIZED);
    let old_body = json_body(old_verify).await;
    assert_eq!(old_body["message"], "invalid-2fa-code");

    let new_verify = app
        .post_json_with_session(
            "/v1/auth/2fa/verify",
            serde_json::json!({ "recovery_code": &new_codes[0] }),
        )
        .await;
    assert_eq!(new_verify.status(), StatusCode::NO_CONTENT);

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn regenerate_recovery_codes_rejects_wrong_totp() {
    let mut app = TestApp::new().await;
    let user = app.insert_user_default().await;
    let enabled = app.enable_2fa(&user).await;
    login_with_totp(&mut app, &user, &enabled.totp_secret).await;

    let totp = service::totp::build_totp(
        &enabled.totp_secret,
        &app.state.settings.totp_issuer,
        &user.email,
    )
    .expect("build totp");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix epoch")
        .as_secs();
    let forbidden_codes: HashSet<String> = (-2i64..=2)
        .map(|offset| totp.generate(now.saturating_add_signed(offset * totp.step as i64)))
        .collect();
    let wrong_code = (0..=5)
        .map(|n| format!("{n:06}"))
        .find(|candidate| !forbidden_codes.contains(candidate))
        .expect("select wrong totp code");

    let res = app
        .post_json_with_session(REGENERATE, serde_json::json!({ "code": wrong_code }))
        .await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    let body = json_body(res).await;
    assert_eq!(body["message"], "invalid-2fa-code");

    app.reset_session_client();
    app.login_half_authed(&user).await;
    let verify = app
        .post_json_with_session(
            "/v1/auth/2fa/verify",
            serde_json::json!({ "recovery_code": &enabled.recovery_codes[0] }),
        )
        .await;
    assert_eq!(verify.status(), StatusCode::NO_CONTENT);

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn regenerate_recovery_codes_requires_enabled_2fa() {
    let mut app = TestApp::new().await;
    let user = app.insert_user_default().await;
    app.login_session_no_content(&user.email, &user.password)
        .await;

    let res = app
        .post_json_with_session(REGENERATE, serde_json::json!({ "code": "123456" }))
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let body = json_body(res).await;
    assert_eq!(body["message"], "2fa-not-enabled");

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn regenerate_recovery_codes_rejects_pat() {
    let mut app = TestApp::new().await;
    let user = app.insert_user_default().await;
    let enabled = app.enable_2fa(&user).await;

    let tenant_id = insert_tenant(&app.state.db, user.id).await;
    let pat = app
        .insert_pat(user.id, tenant_id, vec![Scope::Api], None)
        .await;

    let me = app.get_with_bearer("/v1/personal_tokens/me", &pat).await;
    assert_eq!(me.status(), StatusCode::OK);

    let code = current_totp_code(
        &enabled.totp_secret,
        &app.state.settings.totp_issuer,
        &user.email,
    );
    let res = app
        .post_json_with_bearer(REGENERATE, serde_json::json!({ "code": code }), &pat)
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    let body = json_body(res).await;
    assert_eq!(body["message"], "forbidden");

    app.cleanup_user(user.id).await;
}

async fn reset_last_used_step(app: &TestApp, user_id: uuid::Uuid) {
    let row = totp_credentials::Entity::find_by_id(user_id)
        .one(&app.state.db)
        .await
        .expect("load totp credential")
        .expect("totp credential");
    let mut active: totp_credentials::ActiveModel = row.into();
    active.last_used_step = Set(None);
    active
        .update(&app.state.db)
        .await
        .expect("reset last_used_step");
}

fn totp_code_for_step(secret: &str, issuer: &str, email: &str, step: u64) -> String {
    let totp = service::totp::build_totp(secret, issuer, email).expect("totp");
    totp.generate(step * totp.step)
}

fn current_step() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("time")
        .as_secs()
        / 30
}

async fn setup_secret(app: &mut TestApp) -> String {
    let setup = app
        .post_json_with_session("/v1/auth/2fa/totp/setup", serde_json::json!({}))
        .await;
    assert_eq!(setup.status(), StatusCode::OK);
    let body: serde_json::Value = setup.json().await.expect("setup json");
    secret_from_otpauth_uri(body["otpauth_uri"].as_str().expect("otpauth_uri"))
}

async fn attempts_count(app: &TestApp, user_id: uuid::Uuid) -> Option<i64> {
    let mut conn = app
        .state
        .redis_client
        .conn
        .acquire()
        .await
        .expect("redis acquire");
    redis::cmd("GET")
        .arg(format!("2fa_attempts:{user_id}"))
        .query_async(&mut conn)
        .await
        .expect("redis GET")
}

// TASK-812: verify-setup で使ったコードは、有効時間内でも 2fa/verify に再利用できない。
#[tokio::test]
async fn verify_setup_code_cannot_be_reused_for_2fa_verify() {
    let mut app = TestApp::new().await;
    let user = app.insert_user_default().await;
    app.login_session_no_content(&user.email, &user.password)
        .await;

    let secret = setup_secret(&mut app).await;
    let code = current_totp_code(&secret, &app.state.settings.totp_issuer, &user.email);
    let verify_setup = app
        .post_json_with_session(
            "/v1/auth/2fa/totp/verify-setup",
            serde_json::json!({ "code": code }),
        )
        .await;
    assert_eq!(verify_setup.status(), StatusCode::OK);

    app.reset_session_client();
    app.login_half_authed(&user).await;
    let reuse = app
        .post_json_with_session("/v1/auth/2fa/verify", serde_json::json!({ "code": code }))
        .await;
    assert_eq!(reuse.status(), StatusCode::UNAUTHORIZED);
    let body = reuse.text().await.unwrap_or_default();
    assert!(body.contains("invalid-2fa-code"), "{body}");

    app.cleanup_user(user.id).await;
}

// TASK-812: 一度通った TOTP コードと過去ステップのコードは拒まれて試行回数が増え、次のステップは通る。
#[tokio::test]
async fn totp_code_cannot_be_replayed_and_next_step_still_works() {
    let mut app = TestApp::new().await;
    let user = app.insert_user_default().await;
    let _enabled = app.enable_2fa(&user).await;
    let secret = {
        let row = totp_credentials::Entity::find_by_id(user.id)
            .one(&app.state.db)
            .await
            .expect("load totp credential")
            .expect("totp credential");
        service::totp::decrypt_totp_secret(&row.secret_enc, &app.state.settings.totp_encryption_key)
            .expect("decrypt secret")
    };
    reset_last_used_step(&app, user.id).await;

    let issuer = app.state.settings.totp_issuer.clone();
    let step = current_step();
    let code = totp_code_for_step(&secret, &issuer, &user.email, step);

    app.reset_session_client();
    app.login_half_authed(&user).await;
    let first = app
        .post_json_with_session("/v1/auth/2fa/verify", serde_json::json!({ "code": code }))
        .await;
    assert_eq!(
        first.status(),
        StatusCode::NO_CONTENT,
        "fresh code is accepted"
    );

    // 同じコードの再利用は拒否され、試行回数が増える
    app.reset_session_client();
    app.login_half_authed(&user).await;
    let replay = app
        .post_json_with_session("/v1/auth/2fa/verify", serde_json::json!({ "code": code }))
        .await;
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);
    let body = replay.text().await.unwrap_or_default();
    assert!(body.contains("invalid-2fa-code"), "{body}");
    assert_eq!(attempts_count(&app, user.id).await, Some(1));

    // 1 つ前のステップのコードも通らない
    app.reset_session_client();
    app.login_half_authed(&user).await;
    let past = totp_code_for_step(&secret, &issuer, &user.email, step - 1);
    let past_res = app
        .post_json_with_session("/v1/auth/2fa/verify", serde_json::json!({ "code": past }))
        .await;
    assert_eq!(past_res.status(), StatusCode::UNAUTHORIZED);
    let body = past_res.text().await.unwrap_or_default();
    assert!(body.contains("invalid-2fa-code"), "{body}");
    assert_eq!(attempts_count(&app, user.id).await, Some(2));

    // 対照: 次のステップのコードは通る
    app.reset_session_client();
    app.login_half_authed(&user).await;
    let next = totp_code_for_step(&secret, &issuer, &user.email, step + 1);
    let next_res = app
        .post_json_with_session("/v1/auth/2fa/verify", serde_json::json!({ "code": next }))
        .await;
    assert_eq!(next_res.status(), StatusCode::NO_CONTENT);

    app.cleanup_user(user.id).await;
}

// TASK-812: 同じ未使用ステップのコードを同時に送っても 1 本しか通らない。
#[tokio::test]
async fn concurrent_totp_verify_accepts_only_one() {
    let mut app1 = TestApp::new().await;
    let user = app1.insert_user_default().await;
    let _enabled = app1.enable_2fa(&user).await;
    let secret = {
        let row = totp_credentials::Entity::find_by_id(user.id)
            .one(&app1.state.db)
            .await
            .expect("load totp credential")
            .expect("totp credential");
        service::totp::decrypt_totp_secret(
            &row.secret_enc,
            &app1.state.settings.totp_encryption_key,
        )
        .expect("decrypt secret")
    };
    reset_last_used_step(&app1, user.id).await;

    let mut app2 = TestApp::new().await;
    app1.reset_session_client();
    app1.login_half_authed(&user).await;
    app2.reset_session_client();
    app2.login_half_authed(&user).await;

    let code = current_totp_code(&secret, &app1.state.settings.totp_issuer, &user.email);
    let body = serde_json::json!({ "code": code });
    let (r1, r2) = tokio::join!(
        app1.post_json_with_session("/v1/auth/2fa/verify", body.clone()),
        app2.post_json_with_session("/v1/auth/2fa/verify", body.clone()),
    );
    let statuses = [r1.status(), r2.status()];
    let successes = statuses
        .iter()
        .filter(|s| **s == StatusCode::NO_CONTENT)
        .count();
    let rejected = statuses
        .iter()
        .filter(|s| **s == StatusCode::UNAUTHORIZED)
        .count();
    assert_eq!(
        successes, 1,
        "only one concurrent verify may succeed: {statuses:?}"
    );
    assert_eq!(rejected, 1, "the other is rejected: {statuses:?}");

    app1.cleanup_user(user.id).await;
}
