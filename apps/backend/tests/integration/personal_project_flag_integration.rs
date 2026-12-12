//! 個人プロジェクトの印は `personal_owner_id` の有無だけ（TASK-705）。
//! 入れる人の決まりと応答の `is_personal` が、列を消す前と変わらないこと。
use crate::common::{TestApp, TestTenantProject, TestUser, create_status, json_body};
use axum::http::StatusCode;
use uuid::Uuid;

async fn add_member(app: &mut TestApp, tp: &TestTenantProject, owner: &TestUser, user: &TestUser) {
    app.reset_session_client();
    app.login_session(&owner.email, &owner.password).await;
    let res = app
        .post_json_with_session(
            &format!("/v1/tenants/{}/members", tp.tenant_id),
            serde_json::json!({ "user_id": user.id, "role": "Member" }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
}

async fn login(app: &mut TestApp, user: &TestUser) {
    app.reset_session_client();
    app.login_session(&user.email, &user.password).await;
}

async fn personal_project(app: &TestApp, tenant_id: Uuid) -> serde_json::Value {
    let res = app
        .get_with_session(&format!(
            "/v1/tenants/{tenant_id}/users/me/personal-project"
        ))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    json_body(res).await
}

fn uuid(value: &serde_json::Value) -> Uuid {
    value.as_str().expect("uuid").parse().expect("uuid")
}

#[tokio::test]
async fn projects_has_no_is_personal_column() {
    let app = TestApp::new().await;
    let exists = common::db::column_exists(&app.state.db, "projects", "is_personal")
        .await
        .unwrap();
    assert!(!exists);
}

#[tokio::test]
async fn personal_project_opens_only_to_its_owner() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let bob = app.insert_user(false, false).await;
    let carol = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    add_member(&mut app, &tp, &owner, &bob).await;
    add_member(&mut app, &tp, &owner, &carol).await;

    login(&mut app, &bob).await;
    let inbox = personal_project(&app, tp.tenant_id).await;
    assert_eq!(inbox["is_personal"], true);
    assert_eq!(uuid(&inbox["personal_owner_id"]), bob.id);
    let inbox_path = format!(
        "/v1/tenants/{}/projects/{}",
        tp.tenant_id,
        uuid(&inbox["id"])
    );
    assert_eq!(
        app.get_with_session(&inbox_path).await.status(),
        StatusCode::OK
    );
    // 継承の切り替えは個人プロジェクトでは拒む
    let res = app
        .put_json_with_session(
            &inbox_path,
            serde_json::json!({ "inherit_tenant_members": false }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert!(
        res.text()
            .await
            .unwrap()
            .contains("personal-project-inheritance"),
        "個人プロジェクトの継承の更新は personal-project-inheritance"
    );

    // 同じテナントの別のメンバーは他人の Inbox に入れない（継承は真のまま）
    login(&mut app, &carol).await;
    assert!(
        !app.get_with_session(&inbox_path)
            .await
            .status()
            .is_success(),
        "他人の Inbox は継承で開かない"
    );
}

#[tokio::test]
async fn shared_project_follows_inheritance() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let bob = app.insert_user(false, false).await;
    let carol = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    add_member(&mut app, &tp, &owner, &bob).await;
    add_member(&mut app, &tp, &owner, &carol).await;
    let path = format!("/v1/tenants/{}/projects/{}", tp.tenant_id, tp.project_id);

    login(&mut app, &bob).await;
    let res = app.get_with_session(&path).await;
    assert_eq!(
        res.status(),
        StatusCode::OK,
        "継承でテナントのメンバーが入る"
    );
    let body = json_body(res).await;
    assert_eq!(body["is_personal"], false);
    assert!(body["personal_owner_id"].is_null());

    // 対照: 共有プロジェクトでは継承の切り替えが通る
    login(&mut app, &owner).await;
    let res = app
        .put_json_with_session(&path, serde_json::json!({ "inherit_tenant_members": true }))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
}

#[tokio::test]
async fn my_tasks_hides_personal_tasks_unless_asked() {
    let mut app = TestApp::new().await;
    let user = app.insert_user_default().await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;
    let inbox = personal_project(&app, tp.tenant_id).await;
    let inbox_tp = TestTenantProject {
        tenant_id: tp.tenant_id,
        project_id: uuid(&inbox["id"]),
    };
    let status_id = create_status(&app, &inbox_tp, "Flag todo", false).await;
    let res = app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/tasks",
                tp.tenant_id, inbox_tp.project_id
            ),
            serde_json::json!({
                "title": "Inbox task",
                "status_id": status_id,
                "assignees": [{"user_id": user.id, "role": "assignee"}],
            }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);

    let titles = |body: serde_json::Value| -> Vec<String> {
        body["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["title"].as_str().map(str::to_string))
            .collect()
    };
    let base = format!("/v1/tenants/{}/users/me/tasks?filter=all", tp.tenant_id);
    let hidden = json_body(
        app.get_with_session(&format!("{base}&include_personal=false"))
            .await,
    )
    .await;
    assert!(!titles(hidden).contains(&"Inbox task".to_string()));
    let shown = json_body(
        app.get_with_session(&format!("{base}&include_personal=true"))
            .await,
    )
    .await;
    assert!(titles(shown).contains(&"Inbox task".to_string()));
}

#[tokio::test]
async fn notification_visibility_keeps_others_inbox_out() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let bob = app.insert_user(false, false).await;
    let carol = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    add_member(&mut app, &tp, &owner, &bob).await;
    add_member(&mut app, &tp, &owner, &carol).await;
    login(&mut app, &bob).await;
    let inbox = uuid(&personal_project(&app, tp.tenant_id).await["id"]);

    let visible = |user_id| {
        let db = app.state.db.clone();
        async move {
            service::access::owned_or_member_visible_projects(&db, user_id, false)
                .await
                .unwrap()
                .into_iter()
                .map(|(_, id)| id)
                .collect::<Vec<_>>()
        }
    };
    let bob_sees = visible(bob.id).await;
    assert!(bob_sees.contains(&inbox), "本人の視界には入る");
    assert!(
        bob_sees.contains(&tp.project_id),
        "継承の共有プロジェクトは入る"
    );
    let carol_sees = visible(carol.id).await;
    assert!(
        !carol_sees.contains(&inbox),
        "他人の Inbox は継承でも入らない"
    );
    assert!(carol_sees.contains(&tp.project_id));
}
