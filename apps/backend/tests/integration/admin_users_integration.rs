use crate::common::{
    TestApp, TestUser, current_totp_code, ensure_tenant_member_for_project, insert_tenant,
    insert_user,
};
use axum::http::StatusCode;
use backend::error::AppError;
use backend::handlers::admin_users::ensure_not_last_admin;
use entity::{
    audit_logs, personal_tokens, project_statuses, recovery_codes, scopes::Scope, task_assignees,
    tasks, tenant_members, totp_credentials, users,
};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, PaginatorTrait,
    QueryFilter, TransactionTrait,
};
use std::time::Duration;
use uuid::Uuid;

#[tokio::test]
async fn admin_users_integration_suite() {
    let mut app = TestApp::new().await;

    // Test 1: 非 admin ユーザーは AdminUser 保護 API で 403
    {
        let user = app.insert_user(false, false).await;
        app.reset_session_client();
        app.login_session(&user.email, &user.password).await;
        let response = app.get_with_session("/v1/admin/users").await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = response.text().await.expect("body");
        assert!(body.contains("forbidden"));
        app.cleanup_user(user.id).await;
    }

    // Test 2: is_suspended ユーザーはセッション / PAT とも 403
    {
        let user = insert_user(&app.state.db, false, false).await;
        let tenant_id = insert_tenant(&app.state.db, user.id).await;
        app.reset_session_client();
        app.login_session(&user.email, &user.password).await;
        let pat = app
            .insert_pat(user.id, tenant_id, vec![Scope::Api], None)
            .await;

        let active = users::Entity::find_by_id(user.id)
            .one(&app.state.db)
            .await
            .expect("load user")
            .expect("user exists");
        let mut active: users::ActiveModel = active.into();
        active.is_suspended = sea_orm::ActiveValue::Set(true);
        active.update(&app.state.db).await.expect("suspend user");

        let session_response = app.get_with_session("/v1/admin/users").await;
        assert_eq!(session_response.status(), StatusCode::FORBIDDEN);
        let session_body = session_response.text().await.expect("session body");
        assert!(session_body.contains("account-suspended"));

        let pat_response = app.get_with_bearer("/v1/tenants", &pat).await;
        assert_eq!(pat_response.status(), StatusCode::FORBIDDEN);
        let pat_body = pat_response.text().await.expect("pat body");
        assert!(pat_body.contains("account-suspended"));
        app.cleanup_user(user.id).await;
    }

    // Test 3: 最後の admin 削除/降格ガード
    {
        let sole_admin = app.insert_user(true, false).await;
        let saved_admins: Vec<(uuid::Uuid, bool)> = users::Entity::find()
            .filter(users::Column::IsAdmin.eq(true))
            .all(&app.state.db)
            .await
            .expect("list admins")
            .into_iter()
            .map(|u| (u.id, u.is_admin))
            .collect();

        for (id, _) in &saved_admins {
            if *id != sole_admin.id
                && let Some(user) = users::Entity::find_by_id(*id)
                    .one(&app.state.db)
                    .await
                    .expect("load admin")
            {
                let mut active: users::ActiveModel = user.into();
                active.is_admin = sea_orm::ActiveValue::Set(false);
                active.update(&app.state.db).await.expect("demote admin");
            }
        }

        let result = ensure_not_last_admin(&app.state.db, sole_admin.id).await;
        assert!(matches!(result, Err(AppError::Forbidden)));

        for (id, was_admin) in saved_admins {
            if let Some(user) = users::Entity::find_by_id(id)
                .one(&app.state.db)
                .await
                .expect("restore load")
            {
                let mut active: users::ActiveModel = user.into();
                active.is_admin = sea_orm::ActiveValue::Set(was_admin);
                active.update(&app.state.db).await.expect("restore admin");
            }
        }
        app.cleanup_user(sole_admin.id).await;
    }

    // Test 4: admin ユーザー作成時に監査ログが記録される
    {
        let admin = app.insert_user(true, false).await;
        app.reset_session_client();
        app.login_session(&admin.email, &admin.password).await;
        let new_email = format!("created-{}@example.com", uuid::Uuid::new_v4());
        let payload = serde_json::json!({
            "username": "audit_test_user",
            "email": new_email,
            "password": "TestPassword123!",
            "is_admin": false,
            "email_verified": true
        });

        let response = app
            .post_json_with_session_and_headers(
                "/v1/admin/users",
                payload,
                "203.0.113.42",
                "AdminIntegrationTest/1.0",
            )
            .await;
        assert_eq!(response.status(), StatusCode::CREATED);

        let log = audit_logs::Entity::find()
            .filter(audit_logs::Column::Action.eq("user.create"))
            .filter(audit_logs::Column::ActorId.eq(Some(admin.id)))
            .filter(audit_logs::Column::IpAddress.eq(Some("203.0.113.42".to_string())))
            .filter(audit_logs::Column::UserAgent.eq(Some("AdminIntegrationTest/1.0".to_string())))
            .one(&app.state.db)
            .await
            .expect("query audit log")
            .expect("audit log row");

        assert_eq!(log.actor_id, Some(admin.id));
        assert_eq!(log.action, "user.create");
        assert_eq!(log.resource_type, "user");

        if let Ok(created_id) = uuid::Uuid::parse_str(&log.resource_id) {
            app.cleanup_user(created_id).await;
        }
        app.cleanup_user(admin.id).await;
    }

    // Test 5: 管理者 suspend でセッション無効化 + PAT revoke
    {
        let target = app.insert_user(false, false).await;
        let tenant_id = insert_tenant(&app.state.db, target.id).await;
        app.reset_session_client();
        app.login_session(&target.email, &target.password).await;
        let target_session_client = app.session_client();
        let pat = app
            .insert_pat(target.id, tenant_id, vec![Scope::Api], None)
            .await;

        let admin = app.insert_user(true, false).await;
        app.reset_session_client();
        app.login_session(&admin.email, &admin.password).await;

        let suspend_response = app
            .patch_json_with_session(
                &format!("/v1/admin/users/{}", target.id),
                serde_json::json!({ "is_suspended": true }),
            )
            .await;
        assert_eq!(suspend_response.status(), StatusCode::OK);

        let session_response = target_session_client
            .get(format!("{}/v1/tenants", app.base_url()))
            .send()
            .await
            .expect("target session request");
        assert_eq!(session_response.status(), StatusCode::UNAUTHORIZED);

        let pat_response = app.get_with_bearer("/v1/tenants", &pat).await;
        assert_eq!(pat_response.status(), StatusCode::UNAUTHORIZED);

        let token_row = entity::personal_tokens::Entity::find()
            .filter(entity::personal_tokens::Column::UserId.eq(target.id))
            .one(&app.state.db)
            .await
            .expect("load pat")
            .expect("pat exists");
        assert!(token_row.revoked);

        let user_row = users::Entity::find_by_id(target.id)
            .one(&app.state.db)
            .await
            .expect("load user")
            .expect("user exists");
        assert!(user_row.sessions_revoked_at.is_some());

        app.cleanup_user(target.id).await;
        app.cleanup_user(admin.id).await;
    }

    // Test 6: 管理者削除は tasks を soft-delete しユーザーを匿名化（物理削除しない）
    {
        let target = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(target.id).await;
        let status_id = Uuid::new_v4();
        crate::common::insert_status(
            &app.state.db,
            status_id,
            tp.project_id,
            "Todo",
            "#808080",
            0,
            project_statuses::StatusCategory::Todo,
            true,
            false,
        )
        .await
        .expect("insert status");

        let task_id = Uuid::new_v4();
        tasks::ActiveModel {
            id: Set(task_id),
            project_id: Set(tp.project_id),
            seq_id: Set(1),
            title: Set("admin delete test".into()),
            description: Set(None),
            status_id: Set(status_id),
            priority: Set(tasks::TaskPriority::Medium),
            progress_pct: Set(0),
            progress_before_done: Set(None),
            parent_task_id: Set(None),
            milestone_id: Set(None),
            sprint_id: Set(None),
            soft_deadline: Set(None),
            hard_deadline: Set(None),
            planned_start_on: Set(None),
            require_all_assignees_done: Set(false),
            task_type_id: Set(None),
            estimated_minutes: Set(None),
            is_archived: Set(false),
            created_by: Set(target.id),
            created_at: Set(chrono::Utc::now().into()),
            updated_at: Set(chrono::Utc::now().into()),
            completed_at: Set(None),
            deleted_at: Set(None),
            members_only: Set(false),
            created_via: Set(None),
        }
        .insert(&app.state.db)
        .await
        .expect("insert task");

        let admin = app.insert_user(true, false).await;
        app.reset_session_client();
        app.login_session(&admin.email, &admin.password).await;

        let delete_response = app
            .delete_with_session(&format!("/v1/admin/users/{}", target.id))
            .await;
        assert_eq!(delete_response.status(), StatusCode::NO_CONTENT);

        let task_row = tasks::Entity::find_by_id(task_id)
            .one(&app.state.db)
            .await
            .expect("load task")
            .expect("task still exists (not physically deleted)");
        assert_eq!(task_row.created_by, target.id);
        assert!(
            task_row.deleted_at.is_some(),
            "cascade must soft-delete owned tasks"
        );

        let user_row = users::Entity::find_by_id(target.id)
            .one(&app.state.db)
            .await
            .expect("load user")
            .expect("user still exists");
        assert!(user_row.email.starts_with("deleted+"));
        assert!(user_row.is_suspended);
        assert!(user_row.password_hash.is_none());

        app.cleanup_user(target.id).await;
        app.cleanup_user(admin.id).await;
    }

    // Test 7: 2FA 強制リセットは 2FA 未設定ユーザーに対しても 204 を返す
    // （information_schema 検査の `?` プレースホルダ未変換で常に 500 だった回帰の検知）
    {
        let target = app.insert_user(false, false).await;
        let admin = app.insert_user(true, false).await;
        app.reset_session_client();
        app.login_session(&admin.email, &admin.password).await;

        let response = app
            .post_json_with_session(
                &format!("/v1/admin/users/{}/reset-2fa", target.id),
                serde_json::json!({}),
            )
            .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        app.cleanup_user(target.id).await;
        app.cleanup_user(admin.id).await;
    }
}

fn reset_2fa_path(id: Uuid) -> String {
    format!("/v1/admin/users/{id}/reset-2fa")
}

/// 管理者でログインした状態にする。
async fn login_admin(app: &mut TestApp) {
    let admin = app.insert_user(true, false).await;
    app.reset_session_client();
    app.login_session_no_content(&admin.email, &admin.password)
        .await;
}

/// メールの本文のリンクからトークンを取り出す。リンクが再設定の画面を指すことも確かめる。
fn reset_token_from_mail(app: &TestApp, mail: &service::smtp::SentMail) -> String {
    let link = format!(
        "{}/auth/reset-password?token=",
        app.state
            .settings
            .email_verification_app_url
            .trim_end_matches('/')
    );
    let html = mail.html.as_deref().expect("html body");
    assert!(mail.text.contains(&link), "text: {}", mail.text);
    assert!(html.contains(&link), "html: {html}");
    assert!(!mail.text.contains("/password-reset?token="));
    assert!(!html.contains("/password-reset?token="));
    let rest = mail.text.split(&link).nth(1).expect("token in text");
    rest.split_whitespace().next().expect("token").to_string()
}

#[tokio::test]
async fn admin_password_reset_mail_links_to_the_reset_page() {
    let mut app = TestApp::new().await;
    let target = app.insert_user(false, false).await;
    let relayed = app.insert_user(false, false).await;
    login_admin(&mut app).await;

    let response = app
        .post_json_with_session(
            &format!("/v1/admin/users/{}/password-reset", target.id),
            serde_json::json!({}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mail = app.sent_mails().pop().expect("reset mail");
    assert_eq!(mail.to, target.email);
    let token = reset_token_from_mail(&app, &mail);

    let verify = app
        .post_json(
            "/v1/auth/password-reset/verify",
            serde_json::json!({ "token": token }),
        )
        .await;
    assert_eq!(verify.status(), StatusCode::OK);
    let complete = app
        .post_json(
            "/v1/auth/password-reset/complete",
            serde_json::json!({ "token": token, "new_password": "NewPassword456!" }),
        )
        .await;
    assert_eq!(complete.status(), StatusCode::OK);

    // send_to で宛先を変えても同じリンクになる
    let relay = format!("relay-{}@example.com", Uuid::new_v4());
    let response = app
        .post_json_with_session(
            &format!("/v1/admin/users/{}/password-reset", relayed.id),
            serde_json::json!({ "send_to": relay }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let mail = app.sent_mails().pop().expect("relayed reset mail");
    assert_eq!(mail.to, relay);
    let token = reset_token_from_mail(&app, &mail);
    let verify = app
        .post_json(
            "/v1/auth/password-reset/verify",
            serde_json::json!({ "token": token }),
        )
        .await;
    assert_eq!(verify.status(), StatusCode::OK);

    app.reset_session_client();
    app.login_session_no_content(&target.email, "NewPassword456!")
        .await;
}

/// TOTP の行、リカバリーコード 2 件、`totp_enabled = true` を直接入れる。
async fn seed_2fa(app: &TestApp, id: Uuid) {
    app.state
        .db
        .execute_unprepared(&format!(
            "INSERT INTO totp_credentials (user_id, secret_enc, is_verified, created_at)
             VALUES ('{id}', 'secret', true, now());
             INSERT INTO recovery_codes (id, user_id, code_hash, created_at)
             VALUES (gen_random_uuid(), '{id}', 'hash-1', now()),
                    (gen_random_uuid(), '{id}', 'hash-2', now());
             UPDATE users SET totp_enabled = true WHERE id = '{id}';"
        ))
        .await
        .expect("seed 2fa");
}

#[derive(Debug, PartialEq)]
struct TwoFaState {
    has_totp: bool,
    recovery_codes: u64,
    totp_enabled: bool,
    sessions_revoked_at: Option<sea_orm::prelude::DateTimeWithTimeZone>,
}

async fn two_fa_state(app: &TestApp, id: Uuid) -> TwoFaState {
    let db = &app.state.db;
    let user = users::Entity::find_by_id(id)
        .one(db)
        .await
        .expect("load user")
        .expect("user");
    TwoFaState {
        has_totp: totp_credentials::Entity::find_by_id(id)
            .one(db)
            .await
            .expect("load totp")
            .is_some(),
        recovery_codes: recovery_codes::Entity::find()
            .filter(recovery_codes::Column::UserId.eq(id))
            .count(db)
            .await
            .expect("count recovery codes"),
        totp_enabled: user.totp_enabled,
        sessions_revoked_at: user.sessions_revoked_at,
    }
}

/// 2FA が外れ、何も残っていないこと（`sessions_revoked_at` は見ない）。
fn assert_2fa_cleared(state: &TwoFaState) {
    assert!(!state.has_totp, "{state:?}");
    assert_eq!(state.recovery_codes, 0, "{state:?}");
    assert!(!state.totp_enabled, "{state:?}");
}

async fn reset_2fa_audit_count(app: &TestApp, id: Uuid) -> u64 {
    audit_logs::Entity::find()
        .filter(audit_logs::Column::Action.eq("user.2fa.reset"))
        .filter(audit_logs::Column::ResourceId.eq(id.to_string()))
        .count(&app.state.db)
        .await
        .expect("count audit logs")
}

#[tokio::test]
async fn admin_reset_2fa_rolls_back_when_a_step_fails() {
    let mut app = TestApp::new().await;
    login_admin(&mut app).await;

    // 3 つ目の文（totp_enabled）と 4 つ目の文（sessions_revoked_at）でそれぞれ失敗させる
    for column in ["totp_enabled", "sessions_revoked_at"] {
        let target = app.insert_user(false, false).await;
        seed_2fa(&app, target.id).await;
        let before = two_fa_state(&app, target.id).await;
        assert!(before.has_totp && before.totp_enabled && before.recovery_codes == 2);

        let suffix = Uuid::new_v4().simple().to_string();
        let function = format!("fail_reset_2fa_{suffix}");
        let trigger = format!("fail_reset_2fa_trigger_{suffix}");
        app.state
            .db
            .execute_unprepared(&format!(
                "CREATE FUNCTION {function}() RETURNS trigger AS $$
                 BEGIN RAISE EXCEPTION 'forced reset-2fa failure'; END;
                 $$ LANGUAGE plpgsql;
                 CREATE TRIGGER {trigger} BEFORE UPDATE OF {column} ON users
                 FOR EACH ROW WHEN (NEW.id = '{}'::uuid)
                 EXECUTE FUNCTION {function}();",
                target.id
            ))
            .await
            .unwrap();

        let failed = app
            .post_json_with_session(&reset_2fa_path(target.id), serde_json::json!({}))
            .await
            .status();
        app.state
            .db
            .execute_unprepared(&format!(
                "DROP TRIGGER {trigger} ON users; DROP FUNCTION {function}();"
            ))
            .await
            .unwrap();
        assert_eq!(failed, StatusCode::INTERNAL_SERVER_ERROR, "{column}");
        assert_eq!(two_fa_state(&app, target.id).await, before, "{column}");
        assert_eq!(reset_2fa_audit_count(&app, target.id).await, 0, "{column}");

        // 対照の成功系
        let ok = app
            .post_json_with_session(&reset_2fa_path(target.id), serde_json::json!({}))
            .await;
        assert_eq!(ok.status(), StatusCode::NO_CONTENT, "{column}");
        let after = two_fa_state(&app, target.id).await;
        assert_2fa_cleared(&after);
        assert!(after.sessions_revoked_at.is_some());
        assert_ne!(after.sessions_revoked_at, before.sessions_revoked_at);
        assert_eq!(reset_2fa_audit_count(&app, target.id).await, 1, "{column}");
    }
}

/// FOR UPDATE で実装すると、外部キーの検査が users の行に取る FOR KEY SHARE を待って時間切れになる。
#[tokio::test]
async fn admin_reset_2fa_does_not_wait_for_key_share_on_the_user_row() {
    let mut app = TestApp::new().await;
    let target = app.insert_user(false, false).await;
    login_admin(&mut app).await;

    let txn = app.state.db.begin().await.expect("begin");
    txn.execute_unprepared(&format!(
        "INSERT INTO recovery_codes (id, user_id, code_hash, created_at)
         VALUES (gen_random_uuid(), '{}', 'uncommitted', now());",
        target.id
    ))
    .await
    .expect("insert recovery code");

    let response = tokio::time::timeout(
        Duration::from_secs(5),
        app.post_json_with_session(&reset_2fa_path(target.id), serde_json::json!({})),
    )
    .await
    .expect("reset-2fa must not wait for FOR KEY SHARE");
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    txn.rollback().await.expect("rollback");
}

/// 2FA を実際に有効にし、次の操作で同じ時間枠のコードを使えるようにして返す。
async fn enable_2fa_with_code(app: &mut TestApp) -> (TestUser, String) {
    let user = app.insert_user(false, false).await;
    let enabled = app.enable_2fa(&user).await;
    app.state
        .db
        .execute_unprepared(&format!(
            "UPDATE totp_credentials SET last_used_step = NULL WHERE user_id = '{}'",
            user.id
        ))
        .await
        .expect("reset last_used_step");
    let code = current_totp_code(
        &enabled.totp_secret,
        &app.state.settings.totp_issuer,
        &user.email,
    );
    (user, code)
}

/// users の行を掴んだままのトランザクション。コミットするまで、2FA を書く操作は行の前で並ぶ。
async fn hold_user_row(app: &TestApp, id: Uuid) -> sea_orm::DatabaseTransaction {
    let txn = app.state.db.begin().await.expect("begin");
    txn.execute_unprepared(&format!(
        "SELECT 1 FROM users WHERE id = '{id}' FOR NO KEY UPDATE"
    ))
    .await
    .expect("lock user row");
    txn
}

const QUEUE_GAP: Duration = Duration::from_millis(300);

#[tokio::test]
async fn admin_reset_2fa_leaves_no_recovery_codes_when_regeneration_is_in_flight() {
    let mut app = TestApp::new().await;
    let (user, code) = enable_2fa_with_code(&mut app).await;
    let (db, redis, settings) = (&app.state.db, &app.state.redis_client, &app.state.settings);

    // 再生成のトランザクションを、古いコードを消してから新しいコードを入れ終えるまで引き延ばす
    let suffix = Uuid::new_v4().simple().to_string();
    let function = format!("slow_recovery_insert_{suffix}");
    let trigger = format!("slow_recovery_insert_trigger_{suffix}");
    db.execute_unprepared(&format!(
        "CREATE FUNCTION {function}() RETURNS trigger AS $$
         BEGIN PERFORM pg_sleep(0.1); RETURN NEW; END;
         $$ LANGUAGE plpgsql;
         CREATE TRIGGER {trigger} BEFORE INSERT ON recovery_codes
         FOR EACH ROW WHEN (NEW.user_id = '{}'::uuid)
         EXECUTE FUNCTION {function}();",
        user.id
    ))
    .await
    .unwrap();

    let (_regenerated, reset) = tokio::join!(
        service::two_factor::regenerate_recovery_codes(db, redis, settings, user.id, &code),
        async {
            tokio::time::sleep(QUEUE_GAP).await;
            service::admin_users::reset_2fa(db, user.id).await
        }
    );
    db.execute_unprepared(&format!(
        "DROP TRIGGER {trigger} ON recovery_codes; DROP FUNCTION {function}();"
    ))
    .await
    .unwrap();

    reset.expect("reset_2fa");
    assert_2fa_cleared(&two_fa_state(&app, user.id).await);
}

#[tokio::test]
async fn regeneration_queued_behind_admin_reset_2fa_is_refused() {
    let mut app = TestApp::new().await;
    let (user, code) = enable_2fa_with_code(&mut app).await;
    let (db, redis, settings) = (&app.state.db, &app.state.redis_client, &app.state.settings);

    // 強制リセット、再生成の順に users の行の前で並ばせる。再生成は、コードの検証を済ませてから並ぶ
    let held = hold_user_row(&app, user.id).await;
    let (reset, regenerated, released) = tokio::join!(
        service::admin_users::reset_2fa(db, user.id),
        async {
            tokio::time::sleep(QUEUE_GAP).await;
            service::two_factor::regenerate_recovery_codes(db, redis, settings, user.id, &code)
                .await
        },
        async {
            tokio::time::sleep(QUEUE_GAP * 2).await;
            held.commit().await
        }
    );
    released.expect("release user row");

    reset.expect("reset_2fa");
    assert!(matches!(
        regenerated,
        Err(service::auth::AuthError::TwoFactorNotEnabled)
    ));
    assert_2fa_cleared(&two_fa_state(&app, user.id).await);
}

#[tokio::test]
async fn admin_reset_2fa_and_disable_totp_queue_on_the_user_row() {
    let mut app = TestApp::new().await;

    // どちらが先に並んでも、待ち合って止まらず、2FA は外れた状態で終わる
    for reset_first in [true, false] {
        let (user, code) = enable_2fa_with_code(&mut app).await;
        let (db, redis, settings) = (&app.state.db, &app.state.redis_client, &app.state.settings);
        let (reset_delay, disable_delay) = if reset_first {
            (Duration::ZERO, QUEUE_GAP)
        } else {
            (QUEUE_GAP, Duration::ZERO)
        };

        let held = hold_user_row(&app, user.id).await;
        let (reset, disabled, released) = tokio::join!(
            async {
                tokio::time::sleep(reset_delay).await;
                service::admin_users::reset_2fa(db, user.id).await
            },
            async {
                tokio::time::sleep(disable_delay).await;
                service::two_factor::disable_totp(db, redis, settings, user.id, Some(&code), None)
                    .await
            },
            async {
                tokio::time::sleep(QUEUE_GAP * 2).await;
                held.commit().await
            }
        );
        released.expect("release user row");

        reset.expect("reset_2fa");
        assert!(disabled.is_ok(), "reset_first={reset_first}");
        assert_2fa_cleared(&two_fa_state(&app, user.id).await);
    }
}

/// `keep` 以外の管理者を降格し、降格した ID を返す（DB を共有する `cargo test` でも前提を作れるように）。
async fn demote_other_admins(app: &TestApp, keep: &[Uuid]) -> Vec<Uuid> {
    let ids: Vec<Uuid> = users::Entity::find()
        .filter(users::Column::IsAdmin.eq(true))
        .filter(users::Column::Id.is_not_in(keep.iter().copied()))
        .all(&app.state.db)
        .await
        .expect("list admins")
        .into_iter()
        .map(|user| user.id)
        .collect();
    set_admin(app, &ids, false).await;
    ids
}

async fn set_admin(app: &TestApp, ids: &[Uuid], is_admin: bool) {
    users::Entity::update_many()
        .col_expr(users::Column::IsAdmin, Expr::value(is_admin))
        .filter(users::Column::Id.is_in(ids.iter().copied()))
        .exec(&app.state.db)
        .await
        .expect("set is_admin");
}

async fn load_user(app: &TestApp, id: Uuid) -> users::Model {
    users::Entity::find_by_id(id)
        .one(&app.state.db)
        .await
        .expect("load user")
        .expect("user exists")
}

async fn login_as(app: &mut TestApp, user: &TestUser) -> reqwest::Client {
    app.reset_session_client();
    app.login_session_no_content(&user.email, &user.password)
        .await;
    app.session_client()
}

async fn patch_user(
    app: &TestApp,
    client: &reqwest::Client,
    id: Uuid,
    body: serde_json::Value,
) -> StatusCode {
    client
        .patch(format!("{}/v1/admin/users/{id}", app.base_url()))
        .json(&body)
        .send()
        .await
        .expect("patch user")
        .status()
}

#[tokio::test]
async fn admin_cannot_suspend_self() {
    let mut app = TestApp::new().await;
    let a = app.insert_user(true, false).await;
    let b = app.insert_user(true, false).await;
    let client = login_as(&mut app, &a).await;
    let suspend = serde_json::json!({ "is_suspended": true });

    // 他に使える管理者がいても、自己の停止は通さない
    assert_eq!(
        patch_user(&app, &client, a.id, suspend.clone()).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        patch_user(&app, &client, b.id, suspend.clone()).await,
        StatusCode::OK
    );
    assert_eq!(
        patch_user(&app, &client, a.id, suspend).await,
        StatusCode::FORBIDDEN
    );
    assert!(!load_user(&app, a.id).await.is_suspended);

    app.cleanup_user(a.id).await;
    app.cleanup_user(b.id).await;
}

/// 停止中の管理者と、停止を解かれた墓標は「残っている管理者」に数えない。
/// 操作者の判定に隠れないよう、判定の関数を直接呼ぶ。
#[tokio::test]
async fn unusable_admins_do_not_count_as_remaining_admins() {
    let app = TestApp::new().await;
    let a = app.insert_user(true, false).await;
    let suspended = app.insert_user(true, true).await;
    let revived = app.insert_user(true, false).await;
    let mut active: users::ActiveModel = load_user(&app, revived.id).await.into();
    active.email = Set(format!("deleted+{}@invalid.local", revived.id));
    active.update(&app.state.db).await.expect("make tombstone");
    let keep = [a.id, suspended.id, revived.id];
    let others = demote_other_admins(&app, &keep).await;

    let alone = ensure_not_last_admin(&app.state.db, a.id).await;
    // 対照: 使える管理者がもう 1 人いれば通る
    let other = app.insert_user(true, false).await;
    let accompanied = ensure_not_last_admin(&app.state.db, a.id).await;
    set_admin(&app, &others, true).await;

    assert!(matches!(alone, Err(AppError::Forbidden)), "{alone:?}");
    assert!(accompanied.is_ok(), "{accompanied:?}");

    for id in [a.id, suspended.id, revived.id, other.id] {
        app.cleanup_user(id).await;
    }
}

/// 認証の後に停止・降格された操作者の要求は通さない。HTTP では認証で止まるので、service を直接呼ぶ。
#[tokio::test]
async fn actor_must_still_be_an_active_admin() {
    let app = TestApp::new().await;
    let active = app.insert_user(true, false).await;
    let suspended = app.insert_user(true, true).await;
    let demoted = app.insert_user(false, false).await;
    let target = app.insert_user(false, false).await;
    let before = load_user(&app, target.id).await;
    let db = &app.state.db;

    for actor in [suspended.id, demoted.id] {
        let update = service::admin_users::update_user(db, actor, target.id, Some(true), None)
            .await
            .map(|_| ());
        assert!(matches!(update, Err(AppError::Forbidden)), "{update:?}");
        let delete = service::admin_users::delete_user(db, actor, target.id)
            .await
            .map(|_| ());
        assert!(matches!(delete, Err(AppError::Forbidden)), "{delete:?}");
        assert_eq!(load_user(&app, target.id).await, before);
    }
    // 降格された本人が、待っていた要求で自分を昇格し直せない
    let regain = service::admin_users::update_user(db, demoted.id, demoted.id, Some(true), None)
        .await
        .map(|_| ());
    assert!(matches!(regain, Err(AppError::Forbidden)), "{regain:?}");

    // 対照: 使える管理者の操作は通る
    service::admin_users::update_user(db, active.id, target.id, Some(true), None)
        .await
        .expect("promote");
    service::admin_users::delete_user(db, active.id, target.id)
        .await
        .expect("delete");

    for id in [active.id, suspended.id, demoted.id, target.id] {
        app.cleanup_user(id).await;
    }
}

#[tokio::test]
async fn deleted_user_cannot_be_unsuspended_or_promoted() {
    let mut app = TestApp::new().await;
    let admin = app.insert_user(true, false).await;
    let deleted = app.insert_user(false, false).await;
    let suspended = app.insert_user(false, true).await;
    let client = login_as(&mut app, &admin).await;
    service::admin_users::delete_user(&app.state.db, admin.id, deleted.id)
        .await
        .expect("delete");
    let before = load_user(&app, deleted.id).await;

    for body in [
        serde_json::json!({ "is_suspended": false }),
        serde_json::json!({ "is_admin": true }),
    ] {
        assert_eq!(
            patch_user(&app, &client, deleted.id, body.clone()).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(load_user(&app, deleted.id).await, before);
        // 対照: 通常の停止中の利用者は、停止解除も昇格もできる
        assert_eq!(
            patch_user(&app, &client, suspended.id, body).await,
            StatusCode::OK
        );
    }

    for id in [admin.id, deleted.id, suspended.id] {
        app.cleanup_user(id).await;
    }
}

#[tokio::test]
async fn admins_can_be_demoted_while_an_active_admin_remains() {
    let mut app = TestApp::new().await;
    let a = app.insert_user(true, false).await;
    let b = app.insert_user(true, true).await;
    let c = app.insert_user(true, false).await;
    let client = login_as(&mut app, &c).await;
    let others = demote_other_admins(&app, &[a.id, b.id, c.id]).await;
    let demote = serde_json::json!({ "is_admin": false });

    let active = patch_user(&app, &client, a.id, demote.clone()).await;
    // 使える管理者が C だけでも、停止中の管理者の降格は数を減らさないので通る
    let suspended = patch_user(&app, &client, b.id, demote).await;
    set_admin(&app, &others, true).await;

    assert_eq!(active, StatusCode::OK);
    assert_eq!(suspended, StatusCode::OK);
    assert!(!load_user(&app, a.id).await.is_admin);
    assert!(!load_user(&app, b.id).await.is_admin);

    for id in [a.id, b.id, c.id] {
        app.cleanup_user(id).await;
    }
}

#[tokio::test]
async fn admin_operations_wait_for_the_system_admin_lock() {
    let mut app = TestApp::new().await;
    let admin = app.insert_user(true, false).await;
    let target = app.insert_user(false, false).await;
    let client = login_as(&mut app, &admin).await;

    let holder = app.state.db.begin().await.expect("begin");
    holder
        .execute_unprepared("SELECT pg_advisory_xact_lock(835, 0)")
        .await
        .expect("take lock");
    let mut suspend = Box::pin(patch_user(
        &app,
        &client,
        target.id,
        serde_json::json!({ "is_suspended": true }),
    ));
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(300), &mut suspend)
            .await
            .is_err(),
        "ロックが空くまで終わらない"
    );
    holder.rollback().await.expect("release lock");
    assert_eq!(suspend.await, StatusCode::OK);

    app.cleanup_user(target.id).await;
    app.cleanup_user(admin.id).await;
}

#[tokio::test]
async fn mutual_demotion_leaves_one_active_admin() {
    let mut app = TestApp::new().await;
    let a = app.insert_user(true, false).await;
    let b = app.insert_user(true, false).await;
    let client_a = login_as(&mut app, &a).await;
    let client_b = login_as(&mut app, &b).await;
    let others = demote_other_admins(&app, &[a.id, b.id]).await;
    let demote = serde_json::json!({ "is_admin": false });

    let (first, second) = tokio::join!(
        patch_user(&app, &client_a, b.id, demote.clone()),
        patch_user(&app, &client_b, a.id, demote),
    );
    let remaining = users::Entity::find()
        .filter(users::Column::IsAdmin.eq(true))
        .filter(users::Column::IsSuspended.eq(false))
        .count(&app.state.db)
        .await
        .expect("count admins");
    set_admin(&app, &others, true).await;

    let mut statuses = [first, second];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::FORBIDDEN]);
    assert_eq!(remaining, 1);

    app.cleanup_user(a.id).await;
    app.cleanup_user(b.id).await;
}

/// 強制削除は、最後の段（墓標化）が失敗したら前の段も残さず、成功したら全部を反映する。
#[tokio::test]
async fn delete_user_is_atomic() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let target = app.insert_user(false, false).await;
    let admin = app.insert_user(true, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    ensure_tenant_member_for_project(&app.state.db, tp.project_id, target.id).await;
    let status_id = Uuid::new_v4();
    crate::common::insert_status(
        &app.state.db,
        status_id,
        tp.project_id,
        "Todo",
        "#808080",
        0,
        project_statuses::StatusCategory::Todo,
        true,
        false,
    )
    .await
    .expect("insert status");
    for seq_id in 1..=3 {
        let task_id = Uuid::new_v4();
        tasks::ActiveModel {
            id: Set(task_id),
            project_id: Set(tp.project_id),
            seq_id: Set(seq_id),
            title: Set(format!("atomic delete {seq_id}")),
            description: Set(None),
            status_id: Set(status_id),
            priority: Set(tasks::TaskPriority::Medium),
            progress_pct: Set(0),
            progress_before_done: Set(None),
            parent_task_id: Set(None),
            milestone_id: Set(None),
            sprint_id: Set(None),
            soft_deadline: Set(None),
            hard_deadline: Set(None),
            planned_start_on: Set(None),
            require_all_assignees_done: Set(false),
            task_type_id: Set(None),
            estimated_minutes: Set(None),
            is_archived: Set(false),
            created_by: Set(target.id),
            created_at: Set(chrono::Utc::now().into()),
            updated_at: Set(chrono::Utc::now().into()),
            completed_at: Set(None),
            deleted_at: Set(None),
            members_only: Set(false),
            created_via: Set(None),
        }
        .insert(&app.state.db)
        .await
        .expect("insert task");
        task_assignees::ActiveModel {
            id: Set(Uuid::new_v4()),
            task_id: Set(task_id),
            user_id: Set(target.id),
            role: Set("assignee".into()),
            assigned_at: Set(chrono::Utc::now().into()),
            completed_at: Set(None),
        }
        .insert(&app.state.db)
        .await
        .expect("insert assignee");
    }
    app.insert_pat(target.id, tp.tenant_id, vec![Scope::Api], None)
        .await;

    let target_client = login_as(&mut app, &target).await;
    let uploaded = target_client
        .post(format!("{}/v1/auth/me/avatar", app.base_url()))
        .multipart(reqwest::multipart::Form::new().part(
            "file",
            reqwest::multipart::Part::bytes(b"\x89PNG\r\n\x1a\n".to_vec()).file_name("avatar.png"),
        ))
        .send()
        .await
        .expect("upload avatar");
    assert_eq!(uploaded.status(), StatusCode::OK);
    let before = load_user(&app, target.id).await;
    let avatar_url = before.avatar_url.clone().expect("avatar_url");

    let admin_client = login_as(&mut app, &admin).await;
    // (生きているタスク, 担当, テナント所属, 有効な PAT) の件数
    let counts = async || {
        let db = &app.state.db;
        (
            tasks::Entity::find()
                .filter(tasks::Column::CreatedBy.eq(target.id))
                .filter(tasks::Column::DeletedAt.is_null())
                .count(db)
                .await
                .expect("count tasks"),
            task_assignees::Entity::find()
                .filter(task_assignees::Column::UserId.eq(target.id))
                .count(db)
                .await
                .expect("count assignees"),
            tenant_members::Entity::find()
                .filter(tenant_members::Column::UserId.eq(target.id))
                .count(db)
                .await
                .expect("count members"),
            personal_tokens::Entity::find()
                .filter(personal_tokens::Column::UserId.eq(target.id))
                .filter(personal_tokens::Column::Revoked.eq(false))
                .count(db)
                .await
                .expect("count tokens"),
        )
    };
    assert_eq!(counts().await, (3, 3, 1, 1));

    let delete = async || {
        admin_client
            .delete(format!("{}/v1/admin/users/{}", app.base_url(), target.id))
            .send()
            .await
            .expect("delete user")
            .status()
    };

    let trigger = format!("fail_tombstone_{}", target.id.simple());
    app.state
        .db
        .execute_unprepared(&format!(
            "CREATE FUNCTION {trigger}() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN RAISE EXCEPTION 'injected tombstone failure'; END $$;
             CREATE TRIGGER {trigger} BEFORE UPDATE ON users FOR EACH ROW
             WHEN (NEW.id = '{}'::uuid AND NEW.email LIKE 'deleted+%') EXECUTE FUNCTION {trigger}();",
            target.id
        ))
        .await
        .expect("create trigger");
    let failed = delete().await;
    app.state
        .db
        .execute_unprepared(&format!(
            "DROP TRIGGER {trigger} ON users; DROP FUNCTION {trigger}();"
        ))
        .await
        .expect("drop trigger");
    assert_eq!(failed, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(counts().await, (3, 3, 1, 1));
    assert_eq!(load_user(&app, target.id).await, before);
    let served = reqwest::get(&avatar_url).await.expect("get avatar");
    assert_eq!(served.status(), StatusCode::OK);

    assert_eq!(delete().await, StatusCode::NO_CONTENT);
    assert_eq!(counts().await, (0, 0, 0, 0));
    let after = load_user(&app, target.id).await;
    assert!(after.is_suspended && !after.is_admin);
    assert_eq!((after.avatar_url, after.avatar_storage_key), (None, None));
    let served = reqwest::get(&avatar_url).await.expect("get avatar");
    assert_eq!(served.status(), StatusCode::NOT_FOUND);

    app.cleanup_user(owner.id).await;
    app.cleanup_user(target.id).await;
    app.cleanup_user(admin.id).await;
}
