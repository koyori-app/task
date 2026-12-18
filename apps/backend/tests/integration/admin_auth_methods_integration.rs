use crate::common::TestApp;
use axum::http::StatusCode;
use chrono::Utc;
use entity::{oauth_connections, passkeys};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};
use uuid::Uuid;

#[tokio::test]
async fn admin_auth_methods_returns_no_secrets_and_rejects_non_admin() {
    let mut app = TestApp::new().await;
    let admin = app.insert_user(true, false).await;
    let normal = app.insert_user(false, false).await;
    let target = app.insert_user(false, false).await;
    let now = Utc::now().fixed_offset();

    let passkey_id = Uuid::new_v4();
    passkeys::ActiveModel {
        id: Set(passkey_id),
        user_id: Set(target.id),
        credential_id: Set(b"SECRET-CREDENTIAL-ID".to_vec()),
        public_key: Set(b"SECRET-PUBLIC-KEY".to_vec()),
        aaguid: Set(None),
        sign_count: Set(7),
        name: Set("My Key".into()),
        last_used_at: Set(None),
        created_at: Set(now),
    }
    .insert(&app.state.db)
    .await
    .expect("insert passkey");
    oauth_connections::ActiveModel {
        id: Set(Uuid::new_v4()),
        user_id: Set(target.id),
        provider: Set("github".into()),
        provider_user_id: Set(format!("SECRET-PROVIDER-UID-{}", Uuid::new_v4())),
        provider_email: Set(Some("gh@example.com".into())),
        instance_url: Set(None),
        access_token_enc: Set(Some("SECRET-ACCESS-TOKEN".into())),
        refresh_token_enc: Set(Some("SECRET-REFRESH-TOKEN".into())),
        token_expires_at: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
        provider_login: Set(Some("octocat".into())),
    }
    .insert(&app.state.db)
    .await
    .expect("insert oauth");

    let path = format!("/v1/admin/users/{}/auth-methods", target.id);

    // 非 admin は 403
    app.reset_session_client();
    app.login_session(&normal.email, &normal.password).await;
    assert_eq!(
        app.get_with_session(&path).await.status(),
        StatusCode::FORBIDDEN
    );

    // admin は 200。秘密値を含まない
    app.reset_session_client();
    app.login_session(&admin.email, &admin.password).await;
    let res = app.get_with_session(&path).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = res.text().await.expect("body");
    assert!(!body.contains("SECRET"), "secret leaked: {body}");
    assert!(!body.contains("public_key") && !body.contains("token"));
    let json: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(json["passkeys"][0]["id"], passkey_id.to_string());
    assert_eq!(json["passkeys"][0]["name"], "My Key");
    assert_eq!(json["oauth"][0]["provider"], "github");
    assert_eq!(json["oauth"][0]["provider_login"], "octocat");

    // 存在しない利用者は 404
    let missing = format!("/v1/admin/users/{}/auth-methods", Uuid::new_v4());
    assert_eq!(
        app.get_with_session(&missing).await.status(),
        StatusCode::NOT_FOUND
    );

    // 管理者の復旧操作（パスキー削除）の対照: 一覧の id でそのまま削除でき、一覧から消える
    let del = app
        .delete_with_session(&format!(
            "/v1/admin/users/{}/passkeys/{}",
            target.id, passkey_id
        ))
        .await;
    assert_eq!(del.status(), StatusCode::NO_CONTENT);
    let after: serde_json::Value = app
        .get_with_session(&path)
        .await
        .json()
        .await
        .expect("json");
    assert!(after["passkeys"].as_array().expect("arr").is_empty());

    for u in [admin.id, normal.id, target.id] {
        app.cleanup_user(u).await;
    }
}

#[tokio::test]
async fn admin_registration_policy_toggles_register_api() {
    let mut app = TestApp::new().await;
    let admin = app.insert_user(true, false).await;
    let normal = app.insert_user(false, false).await;
    ::common::system_settings::ensure_system_settings_row(&app.state.db)
        .await
        .expect("ensure settings row");
    let register = |email: String| {
        serde_json::json!({
            "username": "policy_user",
            "email": email,
            "password": "TestPassword123!"
        })
    };

    // 非 admin は設定を変えられない
    app.reset_session_client();
    app.login_session(&normal.email, &normal.password).await;
    let denied = app
        .patch_json_with_session(
            "/v1/admin/system/settings",
            serde_json::json!({ "user_registration_enabled": false }),
        )
        .await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    app.reset_session_client();
    app.login_session(&admin.email, &admin.password).await;
    let set = |enabled: bool| {
        app.patch_json_with_session(
            "/v1/admin/system/settings",
            serde_json::json!({ "user_registration_enabled": enabled }),
        )
    };

    // 無効: 現在値が返り、登録 API は 403
    let res = set(false).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value = res.json().await.expect("json");
    assert_eq!(body["user_registration_enabled"], false);
    let blocked = app
        .post_json(
            "/v1/auth/register",
            register(format!("policy-off-{}@example.com", Uuid::new_v4())),
        )
        .await;
    assert_eq!(blocked.status(), StatusCode::FORBIDDEN);

    // 有効に戻す: 登録 API は 201（過剰拒否でない）
    let res = set(true).await;
    let body: serde_json::Value = res.json().await.expect("json");
    assert_eq!(body["user_registration_enabled"], true);
    let email = format!("policy-on-{}@example.com", Uuid::new_v4());
    let ok = app
        .post_json("/v1/auth/register", register(email.clone()))
        .await;
    assert_eq!(ok.status(), StatusCode::CREATED);

    if let Some(u) = entity::users::Entity::find()
        .filter(entity::users::Column::Email.eq(&email))
        .one(&app.state.db)
        .await
        .expect("query user")
    {
        app.cleanup_user(u.id).await;
    }
    app.cleanup_user(admin.id).await;
    app.cleanup_user(normal.id).await;
}

#[tokio::test]
async fn admin_system_settings_drive_quota_is_in_bytes() {
    let mut app = TestApp::new().await;
    let admin = app.insert_user(true, false).await;
    ::common::system_settings::ensure_system_settings_row(&app.state.db)
        .await
        .expect("ensure settings row");
    app.reset_session_client();
    app.login_session(&admin.email, &admin.password).await;
    const PATH: &str = "/v1/admin/system/settings";
    let quotas = |body: &serde_json::Value| {
        (
            body["drive_default_quota_bytes"].as_i64(),
            body["drive_system_max_quota_bytes"].as_i64(),
        )
    };

    // 1 MiB の倍数でない値がそのまま往復する
    let res = app
        .patch_json_with_session(
            PATH,
            serde_json::json!({
                "drive_default_quota_bytes": 1536,
                "drive_system_max_quota_bytes": 4096,
            }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value = res.json().await.expect("json");
    assert_eq!(quotas(&body), (Some(1536), Some(4096)));
    assert!(body.get("drive_default_quota_mb").is_none(), "{body}");
    let body: serde_json::Value = app.get_with_session(PATH).await.json().await.expect("json");
    assert_eq!(quotas(&body), (Some(1536), Some(4096)));

    let log = entity::audit_logs::Entity::find()
        .filter(entity::audit_logs::Column::ActorId.eq(admin.id))
        .filter(entity::audit_logs::Column::Action.eq("system.settings.update"))
        .one(&app.state.db)
        .await
        .expect("query audit")
        .and_then(|l| l.metadata)
        .expect("audit metadata");
    assert_eq!(log["after"]["drive_default_quota_bytes"], 1536);
    assert!(
        log["changed_fields"]
            .as_array()
            .expect("changed_fields")
            .contains(&serde_json::json!("drive_default_quota_bytes")),
        "{log}"
    );

    // 拒否: 負の値と上限を超える既定は 400 で、何も書かない
    for rejected in [
        serde_json::json!({ "drive_default_quota_bytes": -1 }),
        serde_json::json!({ "drive_default_quota_bytes": 4097 }),
    ] {
        let res = app.patch_json_with_session(PATH, rejected).await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    }
    // 拒否: 古い欄名は黙って捨てず 422 で断る
    let res = app
        .patch_json_with_session(PATH, serde_json::json!({ "drive_default_quota_mb": 20480 }))
        .await;
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body: serde_json::Value = app.get_with_session(PATH).await.json().await.expect("json");
    assert_eq!(quotas(&body), (Some(1536), Some(4096)));

    // 対照: 上限なし（0）なら同じ既定が通る
    let res = app
        .patch_json_with_session(
            PATH,
            serde_json::json!({ "drive_system_max_quota_bytes": 0 }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = app
        .patch_json_with_session(
            PATH,
            serde_json::json!({ "drive_default_quota_bytes": 4097 }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    // cargo test は 1 つの DB を共有するので既定へ戻す
    let res = app
        .patch_json_with_session(
            PATH,
            serde_json::json!({
                "drive_default_quota_bytes": 10737418240_i64,
                "drive_system_max_quota_bytes": 107374182400_i64,
            }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    app.cleanup_user(admin.id).await;
}

#[tokio::test]
async fn admin_can_disconnect_oauth_and_missing_provider_is_404() {
    let mut app = TestApp::new().await;
    let admin = app.insert_user(true, false).await;
    let target = app.insert_user(false, false).await;
    let now = Utc::now().fixed_offset();
    oauth_connections::ActiveModel {
        id: Set(Uuid::new_v4()),
        user_id: Set(target.id),
        provider: Set("github".into()),
        provider_user_id: Set(Uuid::new_v4().to_string()),
        provider_email: Set(None),
        instance_url: Set(None),
        access_token_enc: Set(None),
        refresh_token_enc: Set(None),
        token_expires_at: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
        provider_login: Set(Some(format!("login-{}", Uuid::new_v4()))),
    }
    .insert(&app.state.db)
    .await
    .expect("insert oauth");
    let db = app.state.db.clone();
    let connections = || async {
        oauth_connections::Entity::find()
            .filter(oauth_connections::Column::UserId.eq(target.id))
            .all(&db)
            .await
            .expect("query oauth")
    };

    app.reset_session_client();
    app.login_session(&admin.email, &admin.password).await;

    // 連携の無い provider は 404 で、ある連携は消さない
    let missing = app
        .delete_with_session(&format!("/v1/admin/users/{}/oauth/gitlab", target.id))
        .await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert_eq!(connections().await.len(), 1);

    // 対照: 連携のある provider は 204 で行が消え、監査ログが残る
    let ok = app
        .delete_with_session(&format!("/v1/admin/users/{}/oauth/github", target.id))
        .await;
    assert_eq!(ok.status(), StatusCode::NO_CONTENT);
    assert!(connections().await.is_empty());
    let logs = entity::audit_logs::Entity::find()
        .filter(entity::audit_logs::Column::ActorId.eq(admin.id))
        .filter(entity::audit_logs::Column::Action.eq("user.oauth.disconnect"))
        .all(&app.state.db)
        .await
        .expect("query audit");
    // 404 の側は監査を書かない
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].resource_id, target.id.to_string());
    assert_eq!(
        logs[0].metadata.as_ref().expect("metadata")["provider"],
        "github"
    );

    for u in [admin.id, target.id] {
        app.cleanup_user(u).await;
    }
}
