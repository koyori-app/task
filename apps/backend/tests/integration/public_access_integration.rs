//! 公開読み取りの認可（TASK-339 / TASK-346）。
//!
//! テナント許可 × プロジェクト公開 × 添付公開 × レビュー公開の全組合せを、
//! 匿名・認証済みの非所属者・所属者で比較する。設定 API の権限、個人プロジェクト、
//! 公開逆引き、認証失敗と cookie の優先、no-store もここで固定する。

use crate::common::{
    TestApp, TestTenantProject, TestUser, execute_sql, insert_tenant, random_test_ip,
    upload_drive_file,
};
use axum::http::StatusCode;
use entity::{drive_folder_shares, drive_folders, projects, scopes::Scope, tenants, users};
use sea_orm::{
    ActiveModelTrait,
    ActiveValue::{NotSet, Set},
    EntityTrait,
};
use serde_json::{Value, json};
use uuid::Uuid;

struct Fixture {
    owner: TestUser,
    stranger: TestUser,
    tp: TestTenantProject,
    display_id: String,
    project_key: String,
    task_id: Uuid,
    task_seq: i32,
}

async fn setup(app: &mut TestApp) -> Fixture {
    let owner = app.insert_user(false, false).await;
    let stranger = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    app.reset_session_client();
    app.login_session_no_content(&owner.email, &owner.password)
        .await;

    let status_resp = app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/statuses",
                tp.tenant_id, tp.project_id
            ),
            json!({ "name": "Backlog", "color": "#336699", "position": 0, "is_default": true }),
        )
        .await;
    assert_eq!(status_resp.status(), StatusCode::CREATED);
    let status: Value = status_resp.json().await.expect("status json");
    let status_id = status["id"].as_str().expect("status id").to_string();

    let task_resp = app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/tasks",
                tp.tenant_id, tp.project_id
            ),
            json!({ "title": "公開タスク", "status_id": status_id }),
        )
        .await;
    assert_eq!(task_resp.status(), StatusCode::CREATED);
    let task: Value = task_resp.json().await.expect("task json");
    let task_id: Uuid = task["id"].as_str().expect("task id").parse().unwrap();
    let task_seq = task["seq_id"].as_i64().expect("seq_id") as i32;

    let tenant = tenants::Entity::find_by_id(tp.tenant_id)
        .one(&app.state.db)
        .await
        .expect("tenant")
        .expect("tenant row");
    let project = projects::Entity::find_by_id(tp.project_id)
        .one(&app.state.db)
        .await
        .expect("project")
        .expect("project row");

    Fixture {
        owner,
        stranger,
        tp,
        display_id: tenant.display_id,
        project_key: project.key,
        task_id,
        task_seq,
    }
}

async fn set_public(
    app: &mut TestApp,
    owner: &TestUser,
    tp: &TestTenantProject,
    allow: bool,
    is_public: bool,
    attachments: bool,
    reviews: bool,
) {
    app.reset_session_client();
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    let tenant_resp = app
        .put_json_with_session(
            &format!("/v1/tenants/{}/public-projects", tp.tenant_id),
            json!({ "allow_public_projects": allow }),
        )
        .await;
    assert_eq!(
        tenant_resp.status(),
        StatusCode::OK,
        "テナント公開許可の更新"
    );
    let project_resp = app
        .put_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/public-access",
                tp.tenant_id, tp.project_id
            ),
            json!({
                "is_public": is_public,
                "public_attachments": attachments,
                "public_reviews": reviews
            }),
        )
        .await;
    assert_eq!(
        project_resp.status(),
        StatusCode::OK,
        "プロジェクト公開設定の更新"
    );
}

async fn anon_get(app: &TestApp, path: &str) -> reqwest::Response {
    let ip = random_test_ip();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client")
        .get(format!("{}{path}", app.base_url()))
        .header("x-forwarded-for", &ip)
        .send()
        .await
        .expect("anonymous get")
}

async fn bearer_get(app: &TestApp, path: &str, token: &str) -> reqwest::Response {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client")
        .get(format!("{}{path}", app.base_url()))
        .header("authorization", format!("Bearer {token}"))
        .send()
        .await
        .expect("bearer get")
}

#[tokio::test]
async fn public_read_matrix_covers_tenant_project_attachments_and_reviews() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let stranger_pat = app
        .insert_pat(fx.stranger.id, fx.tp.tenant_id, vec![Scope::ReadApi], None)
        .await;

    let base = format!(
        "/v1/tenants/{}/projects/{}",
        fx.tp.tenant_id, fx.tp.project_id
    );
    let public_project = format!("/v1/public/{}/projects/{}", fx.display_id, fx.project_key);
    let public_task = format!(
        "/v1/public/{}/tasks/{}-{}",
        fx.display_id, fx.project_key, fx.task_seq
    );
    let attachments_path = format!("{base}/tasks/{}/attachments", fx.task_id);
    let reviews_path = format!("{base}/reviews?pr=1&repo=owner/name");

    for allow in [false, true] {
        for is_public in [false, true] {
            for attachments in [false, true] {
                for reviews in [false, true] {
                    set_public(
                        &mut app,
                        &fx.owner,
                        &fx.tp,
                        allow,
                        is_public,
                        attachments,
                        reviews,
                    )
                    .await;
                    let effective = allow && is_public;
                    let label = format!(
                        "allow={allow} public={is_public} attachments={attachments} reviews={reviews}"
                    );

                    let res = anon_get(&app, &base).await;
                    assert_eq!(
                        res.status(),
                        if effective {
                            StatusCode::OK
                        } else {
                            StatusCode::UNAUTHORIZED
                        },
                        "匿名のプロジェクト取得: {label}"
                    );
                    let res = anon_get(&app, &format!("{base}/tasks")).await;
                    assert_eq!(
                        res.status(),
                        if effective {
                            StatusCode::OK
                        } else {
                            StatusCode::UNAUTHORIZED
                        },
                        "匿名のタスク一覧: {label}"
                    );
                    let res = anon_get(&app, &public_project).await;
                    assert_eq!(
                        res.status(),
                        if effective {
                            StatusCode::OK
                        } else {
                            StatusCode::NOT_FOUND
                        },
                        "匿名の公開プロジェクト逆引き: {label}"
                    );
                    let res = anon_get(&app, &public_task).await;
                    assert_eq!(
                        res.status(),
                        if effective {
                            StatusCode::OK
                        } else {
                            StatusCode::NOT_FOUND
                        },
                        "匿名の公開タスク逆引き: {label}"
                    );
                    let res = anon_get(&app, &attachments_path).await;
                    assert_eq!(
                        res.status(),
                        if effective && attachments {
                            StatusCode::OK
                        } else {
                            StatusCode::NOT_FOUND
                        },
                        "匿名の添付一覧: {label}"
                    );
                    let res = anon_get(&app, &reviews_path).await;
                    assert_eq!(
                        res.status(),
                        if effective && reviews {
                            StatusCode::OK
                        } else {
                            StatusCode::NOT_FOUND
                        },
                        "匿名のレビュー一覧: {label}"
                    );

                    // 認証済みの非所属者は、公開されていれば通る。非公開なら従来の 403 / 404。
                    let res = bearer_get(&app, &base, &stranger_pat).await;
                    assert_eq!(
                        res.status(),
                        if effective {
                            StatusCode::OK
                        } else {
                            StatusCode::FORBIDDEN
                        },
                        "非所属者のプロジェクト取得: {label}"
                    );
                    let res = bearer_get(&app, &public_project, &stranger_pat).await;
                    assert_eq!(
                        res.status(),
                        if effective {
                            StatusCode::OK
                        } else {
                            StatusCode::NOT_FOUND
                        },
                        "非所属者の公開逆引き: {label}"
                    );
                    let res = bearer_get(&app, &attachments_path, &stranger_pat).await;
                    assert_eq!(
                        res.status(),
                        if effective && attachments {
                            StatusCode::OK
                        } else if effective {
                            StatusCode::NOT_FOUND
                        } else {
                            StatusCode::FORBIDDEN
                        },
                        "非所属者の添付一覧: {label}"
                    );

                    // 所属者は公開設定にかかわらず従来どおり読める。
                    app.reset_session_client();
                    app.login_session_no_content(&fx.owner.email, &fx.owner.password)
                        .await;
                    assert_eq!(
                        app.get(&attachments_path).await.status(),
                        StatusCode::OK,
                        "所属者の添付一覧: {label}"
                    );
                    assert_eq!(
                        app.get(&reviews_path).await.status(),
                        StatusCode::OK,
                        "所属者のレビュー一覧: {label}"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn public_lookup_requires_public_even_for_members_and_rejects_bad_refs() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let project_path = format!("/v1/public/{}/projects/{}", fx.display_id, fx.project_key);
    let task_path = format!(
        "/v1/public/{}/tasks/{}-{}",
        fx.display_id, fx.project_key, fx.task_seq
    );

    // 非公開のときは所属者でも 404。
    app.reset_session_client();
    app.login_session_no_content(&fx.owner.email, &fx.owner.password)
        .await;
    assert_eq!(app.get(&project_path).await.status(), StatusCode::NOT_FOUND);
    assert_eq!(app.get(&task_path).await.status(), StatusCode::NOT_FOUND);

    set_public(&mut app, &fx.owner, &fx.tp, true, true, true, false).await;
    app.reset_session_client();
    app.login_session_no_content(&fx.owner.email, &fx.owner.password)
        .await;
    let project = app.get(&project_path).await;
    assert_eq!(project.status(), StatusCode::OK);
    assert_eq!(
        project.headers().get("x-public-attachments").unwrap(),
        "true"
    );
    assert_eq!(project.headers().get("x-public-reviews").unwrap(), "false");
    let task = app.get(&task_path).await;
    assert_eq!(task.status(), StatusCode::OK);
    let body: Value = task.json().await.expect("task json");
    assert_eq!(body["tenant_id"], fx.tp.tenant_id.to_string());

    // 表示用 ID の連番は最後のハイフンで分け、正の i32 だけを受ける。
    let bad_refs = [
        format!("{}", fx.task_id),
        format!("{}-0", fx.project_key),
        format!("{}-abc", fx.project_key),
        format!("{}-2147483648", fx.project_key),
        format!("{}-{}", fx.project_key, fx.task_seq + 1),
        format!("OTHER-{}", fx.task_seq),
        format!("{}-{}", fx.project_key, fx.task_seq),
    ];
    for (index, task_ref) in bad_refs.iter().enumerate() {
        let path = format!("/v1/public/{}/tasks/{task_ref}", fx.display_id);
        if index == bad_refs.len() - 1 {
            // 対照: 正しい KEY-N は 200
            assert_eq!(app.get(&path).await.status(), StatusCode::OK);
            continue;
        }
        assert_eq!(
            app.get(&path).await.status(),
            StatusCode::NOT_FOUND,
            "不正な参照 {task_ref}"
        );
    }

    // スコープ不足の PAT は /public でも 403（404 に変換しない）。
    let narrow = app
        .insert_pat(
            fx.owner.id,
            fx.tp.tenant_id,
            vec![Scope::ReadTenant, Scope::ReadProject],
            None,
        )
        .await;
    assert_eq!(
        bearer_get(&app, &task_path, &narrow).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        bearer_get(&app, &project_path, &narrow).await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn anonymous_missing_and_personal_projects_are_not_found() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    set_public(&mut app, &fx.owner, &fx.tp, true, true, false, false).await;

    let missing = format!(
        "/v1/tenants/{}/projects/{}",
        fx.tp.tenant_id,
        Uuid::new_v4()
    );
    assert_eq!(
        anon_get(&app, &missing).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        anon_get(&app, &format!("{missing}/tasks")).await.status(),
        StatusCode::NOT_FOUND
    );

    // 個人プロジェクトは公開フラグを立てても匿名から見えない。
    let personal_id = Uuid::new_v4();
    let suffix = &personal_id.to_string()[..8];
    let personal_key = format!("Z{}", suffix.to_uppercase());
    projects::ActiveModel {
        id: Set(personal_id),
        name: Set("personal".into()),
        description: Set(String::new()),
        tenant_id: Set(fx.tp.tenant_id),
        icon_emoji: Set(None),
        icon_url: Set(None),
        icon_storage_key: Set(None),
        key: Set(personal_key.clone()),
        personal_owner_id: Set(Some(fx.owner.id)),
        inherit_tenant_members: Set(true),
        default_status_id: Set(None),
        default_done_status_id: Set(None),
        is_public: Set(true),
        public_attachments: Set(true),
        public_reviews: Set(true),
        auto_progress_on_done: Set(false),
    }
    .insert(&app.state.db)
    .await
    .expect("insert personal project");

    assert_eq!(
        anon_get(
            &app,
            &format!("/v1/tenants/{}/projects/{personal_id}", fx.tp.tenant_id)
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        anon_get(
            &app,
            &format!("/v1/public/{}/projects/{personal_key}", fx.display_id)
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );

    // 個人プロジェクトを公開しようとする更新は 400。
    app.reset_session_client();
    app.login_session_no_content(&fx.owner.email, &fx.owner.password)
        .await;
    let denied = app
        .put_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{personal_id}/public-access",
                fx.tp.tenant_id
            ),
            json!({ "is_public": true, "public_attachments": false, "public_reviews": false }),
        )
        .await;
    assert_eq!(denied.status(), StatusCode::BAD_REQUEST);
    let body: Value = denied.json().await.expect("error json");
    assert_eq!(body["message"], "personal-project-public");
}

#[tokio::test]
async fn settings_require_owner_and_project_admin() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let admin = app.insert_user(false, false).await;
    let member = app.insert_user(false, false).await;

    app.reset_session_client();
    app.login_session_no_content(&fx.owner.email, &fx.owner.password)
        .await;
    for (user, role) in [(&admin, "Admin"), (&member, "Member")] {
        let added = app
            .post_json_with_session(
                &format!("/v1/tenants/{}/members", fx.tp.tenant_id),
                json!({ "user_id": user.id, "role": role }),
            )
            .await;
        assert_eq!(added.status(), StatusCode::CREATED);
    }

    let tenant_path = format!("/v1/tenants/{}/public-projects", fx.tp.tenant_id);
    let project_path = format!(
        "/v1/tenants/{}/projects/{}/public-access",
        fx.tp.tenant_id, fx.tp.project_id
    );

    // テナントの公開許可は Owner だけ。
    for (user, expected) in [
        (&fx.owner, StatusCode::OK),
        (&admin, StatusCode::FORBIDDEN),
        (&member, StatusCode::FORBIDDEN),
    ] {
        app.reset_session_client();
        app.login_session_no_content(&user.email, &user.password)
            .await;
        let res = app
            .put_json_with_session(&tenant_path, json!({ "allow_public_projects": true }))
            .await;
        assert_eq!(res.status(), expected);
    }

    // プロジェクトの公開設定はプロジェクトの Admin 以上（共有プロジェクトのテナント Admin を含む）。
    app.reset_session_client();
    app.login_session_no_content(&fx.owner.email, &fx.owner.password)
        .await;
    assert_eq!(
        app.put_json_with_session(&tenant_path, json!({ "allow_public_projects": true }))
            .await
            .status(),
        StatusCode::OK
    );
    let body = json!({ "is_public": true, "public_attachments": false, "public_reviews": false });
    for (user, expected) in [
        (&fx.owner, StatusCode::OK),
        (&admin, StatusCode::OK),
        (&member, StatusCode::FORBIDDEN),
        (&fx.stranger, StatusCode::FORBIDDEN),
    ] {
        app.reset_session_client();
        app.login_session_no_content(&user.email, &user.password)
            .await;
        let res = app.get(&project_path).await;
        assert_eq!(res.status(), expected, "公開設定の取得");
        let res = app.put_json_with_session(&project_path, body.clone()).await;
        assert_eq!(res.status(), expected, "公開設定の更新");
    }
}

#[tokio::test]
async fn invalid_credentials_do_not_fall_back_to_cookie_or_anonymous() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    set_public(&mut app, &fx.owner, &fx.tp, true, true, false, false).await;
    let path = format!(
        "/v1/tenants/{}/projects/{}",
        fx.tp.tenant_id, fx.tp.project_id
    );

    app.reset_session_client();
    app.login_session_no_content(&fx.owner.email, &fx.owner.password)
        .await;
    assert_eq!(app.get(&path).await.status(), StatusCode::OK);

    // 不正な Bearer は有効な cookie があっても 401。
    let invalid_bearer = app.get_with_bearer(&path, "not-a-real-token").await;
    assert_eq!(invalid_bearer.status(), StatusCode::UNAUTHORIZED);
    let malformed = reqwest::Client::new()
        .get(format!("{}{path}", app.base_url()))
        .header("authorization", "Token abc")
        .send()
        .await
        .expect("malformed auth");
    assert_eq!(malformed.status(), StatusCode::UNAUTHORIZED);

    // 検証済みの半認証は匿名相当として公開を読める。
    let half_user = app.insert_user(false, false).await;
    crate::common::ensure_tenant_member_for_project(&app.state.db, fx.tp.project_id, half_user.id)
        .await;
    app.enable_2fa(&half_user).await;
    app.reset_session_client();
    app.login_half_authed(&half_user).await;
    let res = app.get(&path).await;
    assert_eq!(res.status(), StatusCode::OK, "半認証は公開を読める");
    // 公開が切れた非公開では 401。
    set_public(&mut app, &fx.owner, &fx.tp, true, false, false, false).await;
    app.reset_session_client();
    app.login_half_authed(&half_user).await;
    assert_eq!(
        app.get(&path).await.status(),
        StatusCode::UNAUTHORIZED,
        "半認証は非公開では匿名相当の 401"
    );
}

#[tokio::test]
async fn public_reads_are_not_stored() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let base = format!(
        "/v1/tenants/{}/projects/{}",
        fx.tp.tenant_id, fx.tp.project_id
    );
    let task = format!("{base}/tasks/{}", fx.task_id);

    // 公開で成功した応答も no-store。
    set_public(&mut app, &fx.owner, &fx.tp, true, true, false, false).await;
    for path in [&base, &task] {
        let res = anon_get(&app, path).await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store"),
            "公開 GET は no-store: {path}"
        );
    }

    // 拒否の応答も no-store。
    set_public(&mut app, &fx.owner, &fx.tp, true, false, false, false).await;
    let res = anon_get(&app, &base).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        res.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let res = anon_get(
        &app,
        &format!("/v1/public/{}/projects/{}", fx.display_id, fx.project_key),
    )
    .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        res.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );

    // 公開対象でない GET には付けない。
    app.reset_session_client();
    app.login_session_no_content(&fx.owner.email, &fx.owner.password)
        .await;
    let res = app
        .get(&format!("/v1/tenants/{}/members", fx.tp.tenant_id))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_ne!(
        res.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
}

#[tokio::test]
async fn a_bot_token_bound_to_another_tenant_keeps_403_on_public_reads() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    set_public(&mut app, &fx.owner, &fx.tp, true, true, false, false).await;

    let bot_id = Uuid::new_v4();
    users::ActiveModel {
        id: Set(bot_id),
        account_kind: Set(users::AccountKind::Bot),
        bot_tenant_id: Set(Some(fx.tp.tenant_id)),
        username: Set(format!("bot_{}", &bot_id.to_string()[..8])),
        email: Set(format!("{bot_id}@bots.task.invalid")),
        email_verified: Set(true),
        password_hash: Set(None),
        is_admin: Set(false),
        is_suspended: Set(false),
        sessions_revoked_at: Set(None),
        totp_enabled: Set(false),
        developer_mode: Set(false),
        review_auto_approve: NotSet,
        review_auto_request_changes: NotSet,
        bio: Set(None),
        avatar_url: Set(None),
        avatar_storage_key: Set(None),
    }
    .insert(&app.state.db)
    .await
    .expect("insert bot");
    let other_tenant = insert_tenant(&app.state.db, fx.stranger.id).await;
    let token = app
        .insert_pat(bot_id, other_tenant, vec![Scope::ReadApi], None)
        .await;

    let base = format!(
        "/v1/tenants/{}/projects/{}",
        fx.tp.tenant_id, fx.tp.project_id
    );
    let res = bearer_get(&app, &base, &token).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn non_members_are_not_blocked_by_2fa_when_reading_public_content() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let base = format!(
        "/v1/tenants/{}/projects/{}",
        fx.tp.tenant_id, fx.tp.project_id
    );

    // 添付付きの公開プロジェクトを用意する
    app.reset_session_client();
    app.login_session_no_content(&fx.owner.email, &fx.owner.password)
        .await;
    let root_folder = drive_folders::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set("project root".into()),
        parent_id: Set(None),
        tenant_id: Set(fx.tp.tenant_id),
        project_id: Set(Some(fx.tp.project_id)),
        created_by: Set(fx.owner.id),
        created_at: Set(chrono::Utc::now().into()),
    }
    .insert(&app.state.db)
    .await
    .expect("insert root folder");
    let uploaded = upload_drive_file(
        &app,
        fx.tp.tenant_id,
        Some(root_folder.id),
        "spec.txt",
        "text/plain",
        b"public spec",
    )
    .await;
    let file_id: Uuid = uploaded["id"].as_str().expect("file id").parse().unwrap();
    assert_eq!(
        app.post_json_with_session(
            &format!("{base}/tasks/{}/attachments", fx.task_id),
            json!({ "drive_file_id": file_id }),
        )
        .await
        .status(),
        StatusCode::CREATED
    );
    // 共有だけで通る非所属者（2FA 未設定）にも公開添付は読める
    let recipient = app.insert_user(false, false).await;
    drive_folder_shares::ActiveModel {
        id: Set(Uuid::new_v4()),
        folder_id: Set(root_folder.id),
        shared_with_user_id: Set(Some(recipient.id)),
        share_token: Set(None),
        permission: Set(drive_folder_shares::SharePermission::Viewer),
        created_by: Set(fx.owner.id),
        expires_at: Set(None),
        created_at: Set(chrono::Utc::now().into()),
    }
    .insert(&app.state.db)
    .await
    .expect("insert user share");
    // テナントに居ないプロジェクトだけのゲスト（2FA 未設定）
    let guest = app.insert_user(false, false).await;
    entity::project_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(fx.tp.project_id),
        user_id: Set(guest.id),
        role: Set(entity::project_members::ProjectRole::Viewer),
    }
    .insert(&app.state.db)
    .await
    .expect("insert project guest");
    set_public(&mut app, &fx.owner, &fx.tp, true, true, true, false).await;
    // 2FA の強制の前に入ったゲストのセッション（強制の後のログインは設定の案内になる）
    let owner_client = app.session_client();
    app.reset_session_client();
    app.login_session_no_content(&guest.email, &guest.password)
        .await;
    let guest_client = app.session_client();
    app.use_session_client(owner_client);
    execute_sql(
        &app.state.db,
        "UPDATE tenants SET require_2fa = true WHERE id = $1",
        vec![fx.tp.tenant_id.into()],
    )
    .await;

    // 所属者は 2FA 未設定なので拒否される（所属後の 2FA 拒否は維持）
    let member_denied = app.get(&format!("{base}/tasks/{}", fx.task_id)).await;
    assert_eq!(member_denied.status(), StatusCode::FORBIDDEN);
    let member_body: Value = member_denied.json().await.expect("body");
    assert_eq!(member_body["message"], "2fa-setup-required");
    let member_file = app.get(&format!("/v1/drive/files/{file_id}/content")).await;
    assert_eq!(member_file.status(), StatusCode::FORBIDDEN);
    let member_file_body: Value = member_file.json().await.expect("body");
    assert_eq!(member_file_body["message"], "2fa-setup-required");

    // 非所属者には 2FA の強制を適用せず、公開なら読める（匿名と同じ）
    app.reset_session_client();
    app.login_session_no_content(&fx.stranger.email, &fx.stranger.password)
        .await;
    let stranger_ok = app.get(&format!("{base}/tasks/{}", fx.task_id)).await;
    assert_eq!(stranger_ok.status(), StatusCode::OK);
    let stranger_file = app.get(&format!("/v1/drive/files/{file_id}/content")).await;
    assert_eq!(stranger_file.status(), StatusCode::OK);
    // 公開添付として読ませた本体は、認証済みでも写しを残させない
    assert_eq!(
        stranger_file
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    // フォルダ共有を受けた非所属者（共有だけで通る人）も公開添付なら読める
    app.reset_session_client();
    app.login_session_no_content(&recipient.email, &recipient.password)
        .await;
    let shared_file = app.get(&format!("/v1/drive/files/{file_id}/content")).await;
    assert_eq!(shared_file.status(), StatusCode::OK);
    assert_eq!(
        shared_file
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    // プロジェクトだけのゲストは所属者なので、2FA の拒否を公開で覆さない（添付の一覧と同じ）
    app.use_session_client(guest_client);
    for path in [
        format!("{base}/tasks/{}/attachments", fx.task_id),
        format!("/v1/drive/files/{file_id}/content"),
    ] {
        let denied = app.get(&path).await;
        assert_eq!(denied.status(), StatusCode::FORBIDDEN, "{path}");
        let body: Value = denied.json().await.expect("body");
        assert_eq!(body["message"], "2fa-setup-required", "{path}");
    }
    app.reset_session_client();
    app.login_session_no_content(&recipient.email, &recipient.password)
        .await;
    let lookup = app
        .get(&format!(
            "/v1/public/{}/tasks/{}-{}",
            fx.display_id, fx.project_key, fx.task_seq
        ))
        .await;
    assert_eq!(lookup.status(), StatusCode::OK);

    // 非公開なら元の所属拒否（2FA の強制設定を漏らさない）
    execute_sql(
        &app.state.db,
        "UPDATE projects SET is_public = false WHERE id = $1",
        vec![fx.tp.project_id.into()],
    )
    .await;
    app.reset_session_client();
    app.login_session_no_content(&fx.stranger.email, &fx.stranger.password)
        .await;
    let stranger_denied = app.get(&format!("{base}/tasks/{}", fx.task_id)).await;
    assert_eq!(stranger_denied.status(), StatusCode::FORBIDDEN);
    let body: Value = stranger_denied.json().await.expect("body");
    assert_ne!(body["message"], "2fa-setup-required");
    assert_eq!(
        app.get(&format!("/v1/drive/files/{file_id}/content"))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    // 共有受信者も非公開なら 2FA 拒否のまま
    app.reset_session_client();
    app.login_session_no_content(&recipient.email, &recipient.password)
        .await;
    let shared_denied = app.get(&format!("/v1/drive/files/{file_id}/content")).await;
    assert_eq!(shared_denied.status(), StatusCode::FORBIDDEN);
    let shared_body: Value = shared_denied.json().await.expect("body");
    assert_eq!(shared_body["message"], "2fa-setup-required");
}

/// 別テナントに束縛した PAT でも、非公開と不在は同じ 404（束縛の 403 で有無を漏らさない）
#[tokio::test]
async fn a_token_bound_to_another_tenant_cannot_tell_private_from_missing() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let own_tenant = insert_tenant(&app.state.db, fx.stranger.id).await;
    let token = app
        .insert_pat(
            fx.stranger.id,
            own_tenant,
            vec![Scope::ReadTenant, Scope::ReadProject, Scope::ReadTask],
            None,
        )
        .await;
    let project = format!("/v1/public/{}/projects/{}", fx.display_id, fx.project_key);
    let task = format!(
        "/v1/public/{}/tasks/{}-{}",
        fx.display_id, fx.project_key, fx.task_seq
    );
    let missing = format!("/v1/public/{}/projects/NOPE", fx.display_id);

    // テナントの許可だけ・プロジェクトの公開だけ、のどちらも非公開として扱う
    for (allow, is_public) in [(false, false), (true, false), (false, true)] {
        set_public(&mut app, &fx.owner, &fx.tp, allow, is_public, false, false).await;
        for path in [&project, &task, &missing] {
            assert_eq!(
                bearer_get(&app, path, &token).await.status(),
                StatusCode::NOT_FOUND,
                "allow={allow} public={is_public} {path}"
            );
        }
    }
    // 公開なら束縛の判定へ進み、従来どおり 403
    set_public(&mut app, &fx.owner, &fx.tp, true, true, false, false).await;
    assert_eq!(
        bearer_get(&app, &project, &token).await.status(),
        StatusCode::FORBIDDEN
    );
}
