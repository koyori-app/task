use crate::common::TestApp;
use axum::http::StatusCode;
use entity::users;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, PaginatorTrait,
    QueryFilter,
};

const REGISTER_SUCCESS_MESSAGE: &str = "Register successful";

#[tokio::test]
async fn register_integration_suite() {
    let app = TestApp::new().await;

    // Test 1: 未使用のメールアドレスでの登録は 201 + 成功メッセージ、ユーザー行が作られる
    {
        let email = format!("register-new-{}@example.com", uuid::Uuid::new_v4());
        let resp = app
            .post_json(
                "/v1/auth/register",
                serde_json::json!({
                    "username": "register_new_user",
                    "email": email,
                    "password": "TestPassword123!"
                }),
            )
            .await;
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body: String = resp.json().await.expect("json");
        assert_eq!(body, REGISTER_SUCCESS_MESSAGE);

        let user = users::Entity::find()
            .filter(users::Column::Email.eq(&email))
            .one(&app.state.db)
            .await
            .expect("query user")
            .expect("user row exists after register");

        app.cleanup_user(user.id).await;
    }

    // Test 2 (#26): 既に使用されているメールアドレスでも、未使用時と同一の 201 +
    // 同一メッセージを返す（メールアドレス列挙対策）。新規ユーザー行は作られない。
    {
        let existing = app.insert_user_default().await;

        let resp = app
            .post_json(
                "/v1/auth/register",
                serde_json::json!({
                    "username": "register_duplicate_attempt",
                    "email": existing.email,
                    "password": "AnotherPassword456!"
                }),
            )
            .await;
        assert_eq!(
            resp.status(),
            StatusCode::CREATED,
            "duplicate email must return the same status as a new registration"
        );
        let body: String = resp.json().await.expect("json");
        assert_eq!(
            body, REGISTER_SUCCESS_MESSAGE,
            "duplicate email must return the same body as a new registration"
        );

        let count = users::Entity::find()
            .filter(users::Column::Email.eq(&existing.email))
            .count(&app.state.db)
            .await
            .expect("count users by email");
        assert_eq!(count, 1, "no duplicate user row should be created");

        app.cleanup_user(existing.id).await;
    }

    // Test 3 (#281 レビュー): register のレート制限。同一メールへの連続リクエストは
    // 429 になる。存在オラクルを作らないため、新規メール・既存メールで同一の
    // シーケンス（1回目 201 → 2回目 429）になることを両方で確認する。
    {
        let register = |email: String| {
            app.post_json(
                "/v1/auth/register",
                serde_json::json!({
                    "username": "register_ratelimit_user",
                    "email": email,
                    "password": "TestPassword123!"
                }),
            )
        };

        // 新規メール: 1回目は 201、クールダウン中の2回目は 429
        let new_email = format!(
            "register-ratelimit-new-{}@example.com",
            uuid::Uuid::new_v4()
        );
        let first = register(new_email.clone()).await;
        assert_eq!(first.status(), StatusCode::CREATED);
        let second = register(new_email.clone()).await;
        assert_eq!(
            second.status(),
            StatusCode::TOO_MANY_REQUESTS,
            "second register with the same (new) email within cooldown must be 429"
        );

        // 既存メール: DB に直接作成したユーザー（クールダウンキー未消費）でも
        // 新規メールと同一のシーケンスになる = レート制限が存在オラクルにならない
        //（1 回目が新規と同じ 201 になることは Test 2 が見ている）
        let existing = app.insert_user_default().await;
        let _ = register(existing.email.clone()).await;
        let second = register(existing.email.clone()).await;
        assert_eq!(
            second.status(),
            StatusCode::TOO_MANY_REQUESTS,
            "second register with the same (existing) email within cooldown must be 429"
        );

        let created = users::Entity::find()
            .filter(users::Column::Email.eq(&new_email))
            .one(&app.state.db)
            .await
            .expect("query user")
            .expect("user row exists after register");
        app.cleanup_user(created.id).await;
        app.cleanup_user(existing.id).await;
    }
}

async fn queued_verification_jobs_for(app: &TestApp, user_id: uuid::Uuid) -> i64 {
    let row = app
        .state
        .db
        .query_one_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DatabaseBackend::Postgres,
            "SELECT COUNT(*) AS count FROM apalis.jobs \
             WHERE job_type = $1 AND convert_from(job, 'UTF8') LIKE $2",
            [
                job::verification_email::QUEUE_NAME.into(),
                format!("%{user_id}%").into(),
            ],
        ))
        .await
        .expect("count verification email jobs")
        .expect("count row");
    row.try_get::<i64>("", "count").expect("count column")
}

async fn set_email_verified(app: &TestApp, user_id: uuid::Uuid, verified: bool) {
    let user = users::Entity::find_by_id(user_id)
        .one(&app.state.db)
        .await
        .expect("load user")
        .expect("user");
    let mut active: users::ActiveModel = user.into();
    active.email_verified = Set(verified);
    active
        .update(&app.state.db)
        .await
        .expect("update email_verified");
}

// TASK-809: 認証メールの再送 API は、未登録・確認済み・BOT・停止中でも同じ 200 と同じ本文を返し、
// メールを送るジョブは稼働中で未確認の利用者にだけ積む。
#[tokio::test]
async fn resend_verification_email_hides_account_state() {
    let mut app = TestApp::new().await;

    // BOT をテナントに作る
    let owner = app.insert_user_default().await;
    let tenant = app.insert_tenant_project(owner.id).await;
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    let res = app
        .post_json_with_session(
            &format!("/v1/tenants/{}/bots", tenant.tenant_id),
            serde_json::json!({ "username": "resend-bot", "role": "Member" }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let created: serde_json::Value = res.json().await.expect("bot json");
    let bot_id = uuid::Uuid::parse_str(created["id"].as_str().expect("bot id")).expect("uuid");
    let bot_email = users::Entity::find_by_id(bot_id)
        .one(&app.state.db)
        .await
        .expect("load bot")
        .expect("bot")
        .email;

    let verified = app.insert_user_default().await;
    let unverified = app.insert_user_default().await;
    set_email_verified(&app, unverified.id, false).await;
    let suspended = app.insert_user(false, true).await;
    set_email_verified(&app, suspended.id, false).await;
    let unregistered = format!("resend-missing-{}@example.com", uuid::Uuid::new_v4());

    let mut responses = Vec::new();
    for email in [
        unregistered.clone(),
        verified.email.clone(),
        unverified.email.clone(),
        bot_email.clone(),
        suspended.email.clone(),
    ] {
        let res = app
            .post_json(
                "/v1/auth/resend-verification-email",
                serde_json::json!({ "email": email }),
            )
            .await;
        let status = res.status();
        let body = res.text().await.unwrap_or_default();
        responses.push((email, status, body));
    }
    let (_, expected_status, expected_body) = &responses[0];
    assert_eq!(*expected_status, StatusCode::OK);
    for (email, status, body) in &responses {
        assert_eq!(*status, StatusCode::OK, "{email}: status");
        assert_eq!(body, expected_body, "{email}: body");
    }

    assert_eq!(queued_verification_jobs_for(&app, unverified.id).await, 1);
    assert_eq!(queued_verification_jobs_for(&app, verified.id).await, 0);
    assert_eq!(queued_verification_jobs_for(&app, suspended.id).await, 0);
    assert_eq!(queued_verification_jobs_for(&app, bot_id).await, 0);

    // クールダウン中の再送は、未登録でも登録済みでも同じ 429
    for email in [unregistered, verified.email.clone()] {
        let res = app
            .post_json(
                "/v1/auth/resend-verification-email",
                serde_json::json!({ "email": email }),
            )
            .await;
        assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS, "{email}");
        let body = res.text().await.unwrap_or_default();
        assert!(body.contains("too-many-requests"), "{body}");
    }

    app.cleanup_user(unverified.id).await;
    app.cleanup_user(verified.id).await;
    app.cleanup_user(suspended.id).await;
    app.cleanup_user(bot_id).await;
    app.cleanup_user(owner.id).await;
}
