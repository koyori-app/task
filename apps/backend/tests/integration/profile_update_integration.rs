// テストケースの一覧（docs/dev/features/account-settings.md から移した）
// - 更新と永続化、省略項目を壊さないこと、`clear_avatar_url`、空 PATCH、スキーム拒否、長さ制限、未ログイン拒否、Bearer 拒否
// - 開発者モードの切り替えと監査ログ、同じ値・省略で変えないこと、アバターを消さないこと、未ログイン・PAT・型違いの拒否
// - レビューの自動化設定（両既定・片方ずつ・同時・省略・null・同値・別利用者への非干渉・監査）と拒否

use crate::common::{TestApp, insert_tenant};
use axum::http::StatusCode;
use entity::{audit_logs, scopes::Scope, users};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, IntoActiveModel, PaginatorTrait,
    QueryFilter,
};

async fn me_json(app: &TestApp) -> serde_json::Value {
    app.get_me()
        .await
        .json::<serde_json::Value>()
        .await
        .expect("me body")
}

async fn profile_audit_count(app: &TestApp, user_id: uuid::Uuid) -> u64 {
    audit_logs::Entity::find()
        .filter(audit_logs::Column::Action.eq("user.profile.update"))
        .filter(audit_logs::Column::ActorId.eq(Some(user_id)))
        .count(&app.state.db)
        .await
        .expect("count profile audit logs")
}

/// 送った項目だけが更新され、GET /me にも反映される。
#[tokio::test]
async fn updates_editable_fields_and_persists() {
    let mut app = TestApp::new().await;

    let user = app.insert_user(false, false).await;
    app.reset_session_client();
    app.login_session_no_content(&user.email, &user.password)
        .await;

    let res = app
        .patch_json_with_session(
            "/v1/auth/me",
            serde_json::json!({
                "username": "renamed",
                "bio": "プロフィールの説明",
                "avatar_url": "https://example.com/a.png",
            }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK, "更新は成功する");

    let body = res.json::<serde_json::Value>().await.expect("patch body");
    assert_eq!(body["username"], "renamed");
    assert_eq!(body["bio"], "プロフィールの説明");
    assert_eq!(body["avatar_url"], "https://example.com/a.png");
    // 編集できない項目がレスポンスで書き換わっていないこと。
    assert_eq!(body["email"], user.email);
    assert_eq!(body["is_admin"], false);

    let after = me_json(&app).await;
    assert_eq!(after["username"], "renamed", "DB に永続化されている");
    assert_eq!(after["bio"], "プロフィールの説明");
    assert_eq!(after["avatar_url"], "https://example.com/a.png");

    let audit = audit_logs::Entity::find()
        .filter(audit_logs::Column::Action.eq("user.profile.update"))
        .filter(audit_logs::Column::ActorId.eq(Some(user.id)))
        .filter(audit_logs::Column::ResourceId.eq(user.id.to_string()))
        .one(&app.state.db)
        .await
        .expect("query profile audit log")
        .expect("profile audit log row");
    let metadata = audit.metadata.expect("profile audit metadata");
    assert_eq!(
        metadata["username"]["before"],
        format!("test_{}", &user.id.to_string()[..8])
    );
    assert_eq!(metadata["username"]["after"], "renamed");
    assert_eq!(
        metadata["changed_fields"],
        serde_json::json!(["username", "bio", "avatar_url"])
    );

    app.cleanup_user(user.id).await;
}

/// 省略した項目は変更しない（PATCH なので全項目送信を強制しない）。
#[tokio::test]
async fn omitted_fields_are_left_untouched() {
    let mut app = TestApp::new().await;

    let user = app.insert_user(false, false).await;
    app.reset_session_client();
    app.login_session_no_content(&user.email, &user.password)
        .await;

    app.patch_json_with_session(
        "/v1/auth/me",
        serde_json::json!({ "bio": "最初の説明", "avatar_url": "https://example.com/a.png" }),
    )
    .await;

    let res = app
        .patch_json_with_session("/v1/auth/me", serde_json::json!({ "username": "renamed" }))
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    let after = me_json(&app).await;
    assert_eq!(after["username"], "renamed");
    assert_eq!(after["bio"], "最初の説明", "送っていない bio は消えない");
    assert_eq!(
        after["avatar_url"], "https://example.com/a.png",
        "送っていない avatar_url は消えない"
    );

    app.cleanup_user(user.id).await;
}

/// avatar_url は空文字が URL 検証を通らないため、clear_avatar_url で明示的に外す。
/// bio は空文字がそのまま有効な値。
#[tokio::test]
async fn clears_avatar_url_and_empties_bio() {
    let mut app = TestApp::new().await;

    let user = app.insert_user(false, false).await;
    app.reset_session_client();
    app.login_session_no_content(&user.email, &user.password)
        .await;

    app.patch_json_with_session(
        "/v1/auth/me",
        serde_json::json!({ "bio": "消す前", "avatar_url": "https://example.com/a.png" }),
    )
    .await;

    let res = app
        .patch_json_with_session(
            "/v1/auth/me",
            serde_json::json!({ "bio": "", "clear_avatar_url": true }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    let after = me_json(&app).await;
    assert_eq!(after["bio"], "", "bio は空文字になる");
    assert!(after["avatar_url"].is_null(), "avatar_url が null になる");

    app.cleanup_user(user.id).await;
}

/// 変更点のない PATCH でも 200 を返し、UPDATE や監査ログを発生させない。
#[tokio::test]
async fn unchanged_patch_is_a_no_op() {
    let mut app = TestApp::new().await;

    let user = app.insert_user(false, false).await;
    app.reset_session_client();
    app.login_session_no_content(&user.email, &user.password)
        .await;

    let before = me_json(&app).await;
    let audits_before = profile_audit_count(&app, user.id).await;

    let res = app
        .patch_json_with_session("/v1/auth/me", serde_json::json!({}))
        .await;
    assert_eq!(res.status(), StatusCode::OK, "空の PATCH でも 500 にしない");

    let res = app
        .patch_json_with_session(
            "/v1/auth/me",
            serde_json::json!({
                "username": before["username"].clone(),
                "bio": before["bio"].clone(),
                "clear_avatar_url": true,
            }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK, "同じ値の再送も成功する");

    let after = me_json(&app).await;
    assert_eq!(before["username"], after["username"]);
    assert_eq!(before["bio"], after["bio"]);
    assert_eq!(
        profile_audit_count(&app, user.id).await,
        audits_before,
        "変更がなければ監査ログを増やさない"
    );

    app.cleanup_user(user.id).await;
}

/// `<img src>` に流し込む avatar_url は HTTPS 以外を受け付けない。
#[tokio::test]
async fn rejects_non_https_avatar_url() {
    let mut app = TestApp::new().await;

    let user = app.insert_user(false, false).await;
    app.reset_session_client();
    app.login_session_no_content(&user.email, &user.password)
        .await;

    for bad in [
        "http://example.com/a.png",
        "javascript:alert(1)",
        "data:text/html;base64,PHN2Zz4=",
        "/relative/path.png",
    ] {
        let res = app
            .patch_json_with_session("/v1/auth/me", serde_json::json!({ "avatar_url": bad }))
            .await;
        assert_eq!(
            res.status(),
            StatusCode::BAD_REQUEST,
            "{bad} は受け付けない"
        );
    }

    // 対照: HTTPS は通る（過剰な拒否になっていないこと）。
    let ok = app
        .patch_json_with_session(
            "/v1/auth/me",
            serde_json::json!({ "avatar_url": "https://example.com/a.png" }),
        )
        .await;
    assert_eq!(ok.status(), StatusCode::OK, "HTTPS は通る");

    let after = me_json(&app).await;
    assert_eq!(after["avatar_url"], "https://example.com/a.png");

    app.cleanup_user(user.id).await;
}

/// avatar_url の設定と削除を同時に要求する曖昧な payload は拒否する。
#[tokio::test]
async fn rejects_conflicting_avatar_update() {
    let mut app = TestApp::new().await;

    let user = app.insert_user(false, false).await;
    app.reset_session_client();
    app.login_session_no_content(&user.email, &user.password)
        .await;

    let res = app
        .patch_json_with_session(
            "/v1/auth/me",
            serde_json::json!({
                "avatar_url": "https://example.com/a.png",
                "clear_avatar_url": true,
            }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    let after = me_json(&app).await;
    assert!(after["avatar_url"].is_null(), "競合 payload では更新しない");

    app.cleanup_user(user.id).await;
}

/// username の長さ制限。
#[tokio::test]
async fn rejects_out_of_range_username() {
    let mut app = TestApp::new().await;

    let user = app.insert_user(false, false).await;
    app.reset_session_client();
    app.login_session_no_content(&user.email, &user.password)
        .await;

    let too_short = app
        .patch_json_with_session("/v1/auth/me", serde_json::json!({ "username": "ab" }))
        .await;
    assert_eq!(
        too_short.status(),
        StatusCode::BAD_REQUEST,
        "3 文字未満は拒否"
    );

    let too_long = app
        .patch_json_with_session(
            "/v1/auth/me",
            serde_json::json!({ "username": "a".repeat(256) }),
        )
        .await;
    assert_eq!(
        too_long.status(),
        StatusCode::BAD_REQUEST,
        "255 文字超は拒否"
    );

    let ok = app
        .patch_json_with_session("/v1/auth/me", serde_json::json!({ "username": "abc" }))
        .await;
    assert_eq!(ok.status(), StatusCode::OK, "境界の 3 文字は通る");

    app.cleanup_user(user.id).await;
}

/// 未ログインでは更新できない。
#[tokio::test]
async fn rejects_unauthenticated_request() {
    let mut app = TestApp::new().await;
    app.reset_session_client();

    let res = app
        .patch_json_with_session("/v1/auth/me", serde_json::json!({ "username": "renamed" }))
        .await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

/// 開発者モード（TASK-639）: 既定は無効で、本人の PATCH で切り替わり、監査ログに残る。
/// 同じ値の再送と、省略した PATCH では変わらず、監査ログも増えない。
#[tokio::test]
async fn toggles_developer_mode_and_records_audit() {
    let mut app = TestApp::new().await;

    let user = app.insert_user(false, false).await;
    app.reset_session_client();
    app.login_session_no_content(&user.email, &user.password)
        .await;

    assert_eq!(me_json(&app).await["developer_mode"], false, "既定は無効");
    let audits_before = profile_audit_count(&app, user.id).await;

    let res = app
        .patch_json_with_session("/v1/auth/me", serde_json::json!({ "developer_mode": true }))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = res.json::<serde_json::Value>().await.expect("patch body");
    assert_eq!(body["developer_mode"], true);
    assert_eq!(
        me_json(&app).await["developer_mode"],
        true,
        "DB に永続化されている"
    );
    assert_eq!(profile_audit_count(&app, user.id).await, audits_before + 1);

    let audit = audit_logs::Entity::find()
        .filter(audit_logs::Column::Action.eq("user.profile.update"))
        .filter(audit_logs::Column::ActorId.eq(Some(user.id)))
        .one(&app.state.db)
        .await
        .expect("query profile audit log")
        .expect("profile audit log row");
    assert_eq!(
        audit.metadata.expect("metadata")["changed_fields"],
        serde_json::json!(["developer_mode"])
    );

    let same = app
        .patch_json_with_session("/v1/auth/me", serde_json::json!({ "developer_mode": true }))
        .await;
    assert_eq!(same.status(), StatusCode::OK, "同じ値の再送も成功する");
    assert_eq!(
        profile_audit_count(&app, user.id).await,
        audits_before + 1,
        "同じ値なら監査ログを増やさない"
    );

    let omitted = app
        .patch_json_with_session("/v1/auth/me", serde_json::json!({ "bio": "x" }))
        .await;
    assert_eq!(omitted.status(), StatusCode::OK);
    assert_eq!(
        me_json(&app).await["developer_mode"],
        true,
        "省略した PATCH では変えない"
    );

    let off = app
        .patch_json_with_session(
            "/v1/auth/me",
            serde_json::json!({ "developer_mode": false }),
        )
        .await;
    assert_eq!(off.status(), StatusCode::OK);
    assert_eq!(me_json(&app).await["developer_mode"], false, "無効に戻せる");

    app.cleanup_user(user.id).await;
}

/// 開発者モードだけの変更で、アップロード済みのアバター（storage key）を消さない。
#[tokio::test]
async fn developer_mode_change_keeps_uploaded_avatar() {
    let mut app = TestApp::new().await;

    let user = app.insert_user(false, false).await;
    app.reset_session_client();
    app.login_session_no_content(&user.email, &user.password)
        .await;

    let mut row = users::Entity::find_by_id(user.id)
        .one(&app.state.db)
        .await
        .expect("find user")
        .expect("user row")
        .into_active_model();
    row.avatar_url = Set(Some("https://example.com/v1/avatars/avatar-x.png".into()));
    row.avatar_storage_key = Set(Some("avatar-x.png".into()));
    row.update(&app.state.db).await.expect("set avatar");

    let res = app
        .patch_json_with_session("/v1/auth/me", serde_json::json!({ "developer_mode": true }))
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    let after = users::Entity::find_by_id(user.id)
        .one(&app.state.db)
        .await
        .expect("find user")
        .expect("user row");
    assert!(after.developer_mode);
    assert_eq!(
        after.avatar_url.as_deref(),
        Some("https://example.com/v1/avatars/avatar-x.png")
    );
    assert_eq!(after.avatar_storage_key.as_deref(), Some("avatar-x.png"));

    app.cleanup_user(user.id).await;
}

/// 開発者モードを変えられるのは、本人のセッションだけ。未ログイン・PAT・型違いは拒否し、値は変わらない。
#[tokio::test]
async fn rejects_developer_mode_change_without_session_or_with_bad_type() {
    let mut app = TestApp::new().await;

    let user = app.insert_user(false, false).await;
    let tenant_id = insert_tenant(&app.state.db, user.id).await;
    let pat = app
        .insert_pat(user.id, tenant_id, vec![Scope::WriteTask], None)
        .await;

    app.reset_session_client();
    let anonymous = app
        .patch_json_with_session("/v1/auth/me", serde_json::json!({ "developer_mode": true }))
        .await;
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);

    let by_pat = reqwest::Client::new()
        .patch(format!("{}/v1/auth/me", app.base_url()))
        .bearer_auth(&pat)
        .json(&serde_json::json!({ "developer_mode": true }))
        .send()
        .await
        .expect("pat request");
    assert_eq!(by_pat.status(), StatusCode::FORBIDDEN);

    app.login_session_no_content(&user.email, &user.password)
        .await;
    let bad_type = app
        .patch_json_with_session(
            "/v1/auth/me",
            serde_json::json!({ "developer_mode": "yes" }),
        )
        .await;
    assert_eq!(
        bad_type.status(),
        StatusCode::BAD_REQUEST,
        "型違いは本文の読み取りで拒否"
    );

    assert_eq!(
        me_json(&app).await["developer_mode"],
        false,
        "拒否された要求で値は変わらない"
    );

    app.cleanup_user(user.id).await;
}

/// レビューの自動化設定（TASK-685）: 既定は両方有効。片方ずつ・同時に切り替わり、
/// 省略・null・同値では変わらず、監査ログには差のあった列だけが残る。別の利用者には影響しない。
#[tokio::test]
async fn toggles_review_automation_and_records_audit() {
    let mut app = TestApp::new().await;

    let user = app.insert_user(false, false).await;
    let other = app.insert_user(false, false).await;
    app.reset_session_client();
    app.login_session_no_content(&user.email, &user.password)
        .await;

    let me = me_json(&app).await;
    assert_eq!(me["review_auto_approve"], true, "既定は有効");
    assert_eq!(me["review_auto_request_changes"], true, "既定は有効");
    let audits_before = profile_audit_count(&app, user.id).await;

    // 片方だけ OFF
    let res = app
        .patch_json_with_session(
            "/v1/auth/me",
            serde_json::json!({ "review_auto_approve": false }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = res.json::<serde_json::Value>().await.expect("patch body");
    assert_eq!(body["review_auto_approve"], false);
    assert_eq!(body["review_auto_request_changes"], true);
    let after = me_json(&app).await;
    assert_eq!(after["review_auto_approve"], false, "DB に永続化されている");
    assert_eq!(after["review_auto_request_changes"], true);
    assert_eq!(profile_audit_count(&app, user.id).await, audits_before + 1);
    let audit = audit_logs::Entity::find()
        .filter(audit_logs::Column::Action.eq("user.profile.update"))
        .filter(audit_logs::Column::ActorId.eq(Some(user.id)))
        .one(&app.state.db)
        .await
        .expect("query profile audit log")
        .expect("profile audit log row");
    assert_eq!(
        audit.metadata.expect("metadata")["changed_fields"],
        serde_json::json!(["review_auto_approve"])
    );

    // 両方を同時に切り替える（承認は戻し、変更要求は止める）
    let res = app
        .patch_json_with_session(
            "/v1/auth/me",
            serde_json::json!({
                "review_auto_approve": true,
                "review_auto_request_changes": false,
            }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = res.json::<serde_json::Value>().await.expect("patch body");
    assert_eq!(body["review_auto_approve"], true);
    assert_eq!(body["review_auto_request_changes"], false);
    let after = me_json(&app).await;
    assert_eq!(after["review_auto_approve"], true);
    assert_eq!(after["review_auto_request_changes"], false);
    assert_eq!(profile_audit_count(&app, user.id).await, audits_before + 2);
    let logs = audit_logs::Entity::find()
        .filter(audit_logs::Column::Action.eq("user.profile.update"))
        .filter(audit_logs::Column::ActorId.eq(Some(user.id)))
        .all(&app.state.db)
        .await
        .expect("query audit logs");
    assert_eq!(
        logs[logs.len() - 1].metadata.as_ref().expect("metadata")["changed_fields"],
        serde_json::json!(["review_auto_approve", "review_auto_request_changes"])
    );

    // 省略・null・同値では変わらず、監査ログも増えない
    for body in [
        serde_json::json!({ "bio": "x" }),
        serde_json::json!({ "review_auto_approve": null, "review_auto_request_changes": null }),
        serde_json::json!({ "review_auto_approve": true }),
        serde_json::json!({ "review_auto_request_changes": false }),
    ] {
        let res = app
            .patch_json_with_session("/v1/auth/me", body.clone())
            .await;
        assert_eq!(res.status(), StatusCode::OK, "{body}");
    }
    let after = me_json(&app).await;
    assert_eq!(after["review_auto_approve"], true, "省略・null で変えない");
    assert_eq!(
        after["review_auto_request_changes"], false,
        "省略・null で変えない"
    );
    assert_eq!(
        profile_audit_count(&app, user.id).await,
        audits_before + 3,
        "同値・null の再送では監査ログを増やさない（bio の変更の 1 件だけ増える）"
    );

    // 別の利用者には影響しない
    let other_row = users::Entity::find_by_id(other.id)
        .one(&app.state.db)
        .await
        .expect("find other")
        .expect("other row");
    assert!(other_row.review_auto_approve);
    assert!(other_row.review_auto_request_changes);

    app.cleanup_user(user.id).await;
    app.cleanup_user(other.id).await;
}

/// レビューの設定を変えられるのは本人のセッションだけ。未ログイン・PAT・型違いは拒否し、
/// 値も監査ログも変えない。
#[tokio::test]
async fn rejects_review_automation_change_without_session_or_with_bad_type() {
    let mut app = TestApp::new().await;

    let user = app.insert_user(false, false).await;
    let tenant_id = insert_tenant(&app.state.db, user.id).await;
    let pat = app
        .insert_pat(user.id, tenant_id, vec![Scope::WriteTask], None)
        .await;
    let body = serde_json::json!({
        "review_auto_approve": false,
        "review_auto_request_changes": false,
    });

    app.reset_session_client();
    let anonymous = app
        .patch_json_with_session("/v1/auth/me", body.clone())
        .await;
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);

    let by_pat = reqwest::Client::new()
        .patch(format!("{}/v1/auth/me", app.base_url()))
        .bearer_auth(&pat)
        .json(&body)
        .send()
        .await
        .expect("pat request");
    assert_eq!(by_pat.status(), StatusCode::FORBIDDEN);

    app.login_session_no_content(&user.email, &user.password)
        .await;
    let bad_type = app
        .patch_json_with_session(
            "/v1/auth/me",
            serde_json::json!({ "review_auto_approve": "yes" }),
        )
        .await;
    assert_eq!(bad_type.status(), StatusCode::BAD_REQUEST);

    let me = me_json(&app).await;
    assert_eq!(
        me["review_auto_approve"], true,
        "拒否された要求で値は変わらない"
    );
    assert_eq!(
        me["review_auto_request_changes"], true,
        "拒否された要求で値は変わらない"
    );
    assert_eq!(
        profile_audit_count(&app, user.id).await,
        0,
        "拒否された要求は監査に残さない"
    );

    app.cleanup_user(user.id).await;
}

const AUDIT_IP: &str = "203.0.113.42";
const AUDIT_USER_AGENT: &str = "ProfileAuditTest/1.0";

async fn patch_me_with_origin(app: &TestApp, body: serde_json::Value) -> reqwest::Response {
    app.session_client()
        .patch(format!("{}/v1/auth/me", app.base_url()))
        .header("x-forwarded-for", AUDIT_IP)
        .header(axum::http::header::USER_AGENT, AUDIT_USER_AGENT)
        .json(&body)
        .send()
        .await
        .expect("patch request")
}

/// プロフィールの更新は、監査ログの全部の列（IP と User-Agent を含む）を埋める。
#[tokio::test]
async fn profile_update_records_the_whole_audit_row() {
    let mut app = TestApp::new().await;

    let user = app.insert_user(false, false).await;
    app.reset_session_client();
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let before = me_json(&app).await;

    let res = patch_me_with_origin(
        &app,
        serde_json::json!({ "username": "audit-renamed", "bio": "監査の確認" }),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);

    let logs = audit_logs::Entity::find()
        .filter(audit_logs::Column::Action.eq("user.profile.update"))
        .filter(audit_logs::Column::ActorId.eq(Some(user.id)))
        .all(&app.state.db)
        .await
        .expect("query audit logs");
    assert_eq!(logs.len(), 1);
    let log = &logs[0];
    assert_eq!(log.actor_id, Some(user.id));
    assert_eq!(log.actor_type, audit_logs::ActorType::User);
    assert_eq!(log.action, "user.profile.update");
    assert_eq!(log.resource_type, "user");
    assert_eq!(log.resource_id, user.id.to_string());
    assert_eq!(log.tenant_id, None);
    assert_eq!(
        log.metadata,
        Some(serde_json::json!({
            "changed_fields": ["username", "bio"],
            "username": { "before": before["username"], "after": "audit-renamed" },
        }))
    );
    assert_eq!(log.ip_address.as_deref(), Some(AUDIT_IP));
    assert_eq!(log.user_agent.as_deref(), Some(AUDIT_USER_AGENT));

    app.cleanup_user(user.id).await;
}

/// 検証で落ちる更新は、監査ログも利用者の行も変えない。
#[tokio::test]
async fn rejected_profile_update_records_no_audit_row() {
    let mut app = TestApp::new().await;

    let user = app.insert_user(false, false).await;
    app.reset_session_client();
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let before = me_json(&app).await;

    let res = patch_me_with_origin(
        &app,
        serde_json::json!({ "avatar_url": "http://example.com/a.png" }),
    )
    .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(profile_audit_count(&app, user.id).await, 0);
    assert_eq!(me_json(&app).await, before);

    app.cleanup_user(user.id).await;
}
