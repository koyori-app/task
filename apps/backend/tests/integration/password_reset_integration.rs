use crate::common::{TestApp, insert_tenant};
use axum::http::StatusCode;
use backend::utils::password_reset;
use chrono::Utc;
use entity::{personal_tokens, scopes::Scope, tenants, users};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};

const RESET_MESSAGE: &str =
    "入力されたメールアドレスにリセットリンクを送信しました（登録済みの場合）";

#[tokio::test]
async fn password_reset_integration_suite() {
    let app = TestApp::new().await;

    // Test 1: 存在しないメールでも登録済みメールでも同一 200 レスポンス（列挙防止）
    {
        let user = app.insert_user(false, false).await;
        let unknown = format!("unknown-{}@example.com", uuid::Uuid::new_v4());

        let unknown_resp = app
            .post_json(
                "/v1/auth/password-reset/request",
                serde_json::json!({ "email": unknown }),
            )
            .await;
        assert_eq!(unknown_resp.status(), StatusCode::OK);
        let unknown_body: serde_json::Value = unknown_resp.json().await.expect("json");
        assert_eq!(
            unknown_body["message"].as_str(),
            Some(RESET_MESSAGE),
            "unknown email message"
        );

        let known_resp = app
            .post_json(
                "/v1/auth/password-reset/request",
                serde_json::json!({ "email": user.email }),
            )
            .await;
        assert_eq!(known_resp.status(), StatusCode::OK);
        let known_body: serde_json::Value = known_resp.json().await.expect("json");
        assert_eq!(
            known_body["message"].as_str(),
            Some(RESET_MESSAGE),
            "known email message"
        );

        app.cleanup_user(user.id).await;
    }

    // Test 2: トークン verify — 有効 200 / 無効 404
    {
        let user = app.insert_user(false, false).await;
        let token = format!("test-token-{}", uuid::Uuid::new_v4());
        password_reset::store_token(&app.state.redis_client, user.id, &token)
            .await
            .expect("store token");

        let valid = app
            .post_json(
                "/v1/auth/password-reset/verify",
                serde_json::json!({ "token": token }),
            )
            .await;
        assert_eq!(valid.status(), StatusCode::OK);

        let invalid = app
            .post_json(
                "/v1/auth/password-reset/verify",
                serde_json::json!({ "token": "not-a-real-token" }),
            )
            .await;
        assert_eq!(invalid.status(), StatusCode::NOT_FOUND);
        let body = invalid.text().await.expect("body");
        assert!(body.contains("password-reset-token-not-found"));

        app.cleanup_user(user.id).await;
    }

    // Test 3: reset complete 後、旧セッションは /me で 401
    {
        let mut app = TestApp::new().await;
        let user = app.insert_user(false, false).await;
        app.login_session(&user.email, &user.password).await;

        let me_ok = app.get_with_session("/v1/auth/me").await;
        assert_eq!(me_ok.status(), StatusCode::OK);

        let token = format!("session-revoke-{}", uuid::Uuid::new_v4());
        password_reset::store_token(&app.state.redis_client, user.id, &token)
            .await
            .expect("store token");

        let tenant_id = insert_tenant(&app.state.db, user.id).await;
        let _pat = app
            .insert_pat(user.id, tenant_id, vec![Scope::Api], None)
            .await;
        let pat_id = personal_tokens::Entity::find()
            .filter(personal_tokens::Column::UserId.eq(user.id))
            .one(&app.state.db)
            .await
            .expect("load pat")
            .expect("pat exists")
            .id;

        let complete = app
            .post_json(
                "/v1/auth/password-reset/complete",
                serde_json::json!({
                    "token": token,
                    "new_password": "NewPassword456!"
                }),
            )
            .await;
        assert_eq!(complete.status(), StatusCode::OK);

        let me_revoked = app.get_with_session("/v1/auth/me").await;
        assert_eq!(me_revoked.status(), StatusCode::UNAUTHORIZED);

        let row = entity::users::Entity::find_by_id(user.id)
            .one(&app.state.db)
            .await
            .expect("load user")
            .expect("user exists");
        assert!(row.sessions_revoked_at.is_some());

        let pat_row = personal_tokens::Entity::find_by_id(pat_id)
            .one(&app.state.db)
            .await
            .expect("load pat")
            .expect("pat exists");
        assert!(
            pat_row.revoked,
            "personal_tokens.revoked must be true after password reset complete"
        );

        let _ = tenants::Entity::delete_by_id(tenant_id)
            .exec(&app.state.db)
            .await;

        app.cleanup_user(user.id).await;
    }

    // Test 4: トークンは一度きり — 二回目の complete は 400
    {
        let user = app.insert_user(false, false).await;
        let token = format!("single-use-{}", uuid::Uuid::new_v4());
        password_reset::store_token(&app.state.redis_client, user.id, &token)
            .await
            .expect("store token");

        let first = app
            .post_json(
                "/v1/auth/password-reset/complete",
                serde_json::json!({
                    "token": token,
                    "new_password": "AnotherPass789!"
                }),
            )
            .await;
        assert_eq!(first.status(), StatusCode::OK);

        let second = app
            .post_json(
                "/v1/auth/password-reset/complete",
                serde_json::json!({
                    "token": token,
                    "new_password": "YetAnotherPass000!"
                }),
            )
            .await;
        assert_eq!(second.status(), StatusCode::BAD_REQUEST);
        let body = second.text().await.expect("body");
        assert!(body.contains("invalid-password-reset-token"));

        app.cleanup_user(user.id).await;
    }

    // Test 5: password change も sessions_revoked_at を更新し他セッションを無効化
    {
        let mut app = TestApp::new().await;
        let user = app.insert_user(false, false).await;
        app.login_session(&user.email, &user.password).await;

        let change = app
            .post_json_with_session(
                "/v1/auth/password/change",
                serde_json::json!({
                    "current_password": user.password,
                    "new_password": "ChangedPass999!"
                }),
            )
            .await;
        assert_eq!(change.status(), StatusCode::OK);

        let me_revoked = app.get_with_session("/v1/auth/me").await;
        assert_eq!(me_revoked.status(), StatusCode::UNAUTHORIZED);

        let row = entity::users::Entity::find_by_id(user.id)
            .one(&app.state.db)
            .await
            .expect("load user")
            .expect("user exists");
        assert!(row.sessions_revoked_at.is_some());
        assert!(row.sessions_revoked_at.unwrap() <= Utc::now());

        app.cleanup_user(user.id).await;
    }

    // Test 6: レート制限 — 60 秒以内に同一メールで 2 回 request すると 429
    {
        let user = app.insert_user(false, false).await;

        let first = app
            .post_json(
                "/v1/auth/password-reset/request",
                serde_json::json!({ "email": user.email }),
            )
            .await;
        assert_eq!(first.status(), StatusCode::OK);

        let second = app
            .post_json(
                "/v1/auth/password-reset/request",
                serde_json::json!({ "email": user.email }),
            )
            .await;
        assert_eq!(second.status(), StatusCode::TOO_MANY_REQUESTS);

        app.cleanup_user(user.id).await;
    }

    // Test 7: password/change — 現在パスワード不一致は 400
    {
        let mut app = TestApp::new().await;
        let user = app.insert_user(false, false).await;
        app.login_session(&user.email, &user.password).await;

        let resp = app
            .post_json_with_session(
                "/v1/auth/password/change",
                serde_json::json!({
                    "current_password": "WrongPassword999!",
                    "new_password": "NewPassword123!"
                }),
            )
            .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let body = resp.text().await.expect("body");
        assert!(body.contains("invalid-current-password"));

        app.cleanup_user(user.id).await;
    }

    // Test 9: password/change — password_hash が NULL（OAuth ユーザー）は 400
    // 通常ユーザーとしてログインしてからDB上で password_hash を NULL に更新し、
    // その後に password/change を呼ぶことで PasswordNotSet パスを検証する。
    {
        let mut app = TestApp::new().await;
        let user = app.insert_user(false, false).await;
        app.login_session(&user.email, &user.password).await;

        // セッション確立後に password_hash を NULL へ更新（OAuth ユーザー相当）
        users::ActiveModel {
            id: Set(user.id),
            password_hash: Set(None),
            ..Default::default()
        }
        .update(&app.state.db)
        .await
        .expect("clear password hash");

        let resp = app
            .post_json_with_session(
                "/v1/auth/password/change",
                serde_json::json!({
                    "current_password": user.password,
                    "new_password": "NewPassword123!"
                }),
            )
            .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let body = resp.text().await.expect("body");
        assert!(body.contains("password-not-set"));

        app.cleanup_user(user.id).await;
    }
}

async fn complete(app: &TestApp, token: &str, new_password: &str) -> reqwest::Response {
    app.post_json(
        "/v1/auth/password-reset/complete",
        serde_json::json!({ "token": token, "new_password": new_password }),
    )
    .await
}

async fn stored_password_hash(app: &TestApp, user_id: uuid::Uuid) -> String {
    users::Entity::find_by_id(user_id)
        .one(&app.state.db)
        .await
        .expect("find user")
        .expect("user exists")
        .password_hash
        .expect("password hash")
}

/// 同じトークンの同時リクエストは 1 件だけがコミットし、DB に残るのはその 200 のパスワードである。
#[tokio::test]
async fn password_reset_complete_concurrent_same_token_commits_once() {
    let app = TestApp::new().await;
    let user = app.insert_user(false, false).await;
    let token = format!("concurrent-{}", uuid::Uuid::new_v4());
    password_reset::store_token(&app.state.redis_client, user.id, &token)
        .await
        .expect("store token");

    let passwords: Vec<String> = (0..8).map(|i| format!("ConcurrentPass-{i}!")).collect();
    let responses =
        futures::future::join_all(passwords.iter().map(|p| complete(&app, &token, p))).await;

    let mut winners = Vec::new();
    for (password, resp) in passwords.iter().zip(responses) {
        match resp.status() {
            StatusCode::OK => winners.push(password.clone()),
            StatusCode::BAD_REQUEST => {
                let body = resp.text().await.expect("body");
                assert!(body.contains("invalid-password-reset-token"), "{body}");
            }
            other => panic!("unexpected status {other}"),
        }
    }
    assert_eq!(winners.len(), 1, "exactly one 200");

    let hash = stored_password_hash(&app, user.id).await;
    for password in &passwords {
        let matches = backend::utils::auth::verify_password(password, &hash).expect("verify");
        assert_eq!(
            matches,
            password == &winners[0],
            "stored password must be the 200 request's ({password})"
        );
    }
    assert!(
        !password_reset::token_exists(&app.state.redis_client, &token)
            .await
            .expect("token exists")
    );

    app.cleanup_user(user.id).await;
}

/// 消費より前の失敗ではトークンが残り、成功ではトークンが消える。
#[tokio::test]
async fn password_reset_complete_failure_before_consume_keeps_token() {
    let app = TestApp::new().await;

    // 利用者の行が無い: DB の段階で 500、トークンは残る
    let gone = app.insert_user(false, false).await;
    let token = format!("before-consume-{}", uuid::Uuid::new_v4());
    password_reset::store_token(&app.state.redis_client, gone.id, &token)
        .await
        .expect("store token");
    app.cleanup_user(gone.id).await;
    let resp = complete(&app, &token, "KeptTokenPass1!").await;
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(
        password_reset::token_exists(&app.state.redis_client, &token)
            .await
            .expect("token exists")
    );

    // 成功系の対照: 200 でトークンが消える
    let user = app.insert_user(false, false).await;
    let token = format!("before-consume-ok-{}", uuid::Uuid::new_v4());
    password_reset::store_token(&app.state.redis_client, user.id, &token)
        .await
        .expect("store token");
    let resp = complete(&app, &token, "ConsumedPass1!").await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        !password_reset::token_exists(&app.state.redis_client, &token)
            .await
            .expect("token exists")
    );
    let hash = stored_password_hash(&app, user.id).await;
    assert!(backend::utils::auth::verify_password("ConsumedPass1!", &hash).expect("verify"));

    app.cleanup_user(user.id).await;
}

/// リセットメールの古いジョブと、同じミリ秒に積まれた別のジョブは、前のトークンを置き換えない。
/// 同じジョブの再試行と、管理者の発行は置き換える（TASK-880）。
#[tokio::test]
async fn only_newer_issues_replace_the_reset_token() {
    let app = TestApp::new().await;
    let redis = &app.state.redis_client;
    let user_id = uuid::Uuid::new_v4();
    let token = |name: &str| format!("{name}-{user_id}");
    let store = async |name: &str, issued_at: u64, task_id: &str| {
        password_reset::store_token_at(redis, user_id, &token(name), issued_at, task_id)
            .await
            .expect("store token")
    };
    let valid = async |name: &str| {
        password_reset::lookup_token_user_id(redis, &token(name))
            .await
            .expect("lookup")
            == Some(user_id)
    };
    let now = Utc::now().timestamp_millis() as u64;

    assert!(store("first", now, "job-a").await);
    assert!(!store("older", now - 1, "job-0").await);
    assert!(!store("same-ms", now, "job-b").await);
    assert!(valid("first").await);
    assert!(!valid("older").await && !valid("same-ms").await);
    assert!(store("retry", now, "job-a").await);
    assert!(valid("retry").await && !valid("first").await);

    // ジョブの時計が進んでいても、管理者の発行は置き換え、そのジョブの再試行には戻されない
    assert!(store("ahead", now + 60_000, "job-c").await);
    password_reset::store_token(redis, user_id, &token("admin"))
        .await
        .expect("store token");
    assert!(valid("admin").await && !valid("ahead").await);
    assert!(!store("ahead-retry", now + 60_000, "job-c").await);
    assert!(valid("admin").await);
}

/// 認証メールも同じ規則に従う。試行の時刻を世代にしていた旧版の鍵とは比べない（TASK-880）。
#[tokio::test]
async fn only_newer_issues_replace_the_verification_token() {
    use service::email_verification;
    let app = TestApp::new().await;
    let redis = &app.state.redis_client;
    let user_id = uuid::Uuid::new_v4();
    let token = |name: &str| format!("{name}-{user_id}");
    let store = async |name: &str, issued_at: u64, task_id: &str| {
        email_verification::store_token(redis, user_id, &token(name), issued_at, task_id)
            .await
            .expect("store token")
    };
    let now = Utc::now().timestamp_millis() as u64;
    let mut conn = redis.conn.acquire().await.expect("redis");
    let _: () = redis::cmd("SET")
        .arg(format!("email_verify:gen:{user_id}"))
        .arg(now + 60_000)
        .query_async(&mut conn)
        .await
        .expect("seed the old generation");

    assert!(store("first", now, "job-a").await);
    assert!(!store("older", now - 1, "job-0").await);
    assert!(!store("same-ms", now, "job-b").await);
    assert!(store("retry", now, "job-a").await);
    assert!(store("newer", now + 1, "job-c").await);
    for (name, expected) in [
        ("first", None),
        ("older", None),
        ("same-ms", None),
        ("retry", None),
        ("newer", Some(user_id)),
    ] {
        assert_eq!(
            email_verification::consume_token(redis, &token(name))
                .await
                .expect("consume"),
            expected,
            "{name}"
        );
    }
}
