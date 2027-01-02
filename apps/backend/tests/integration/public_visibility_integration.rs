//! タスク・コメント単位の表示制限（TASK-345）と公開添付の範囲（TASK-339）。

use crate::common::{TestApp, TestTenantProject, TestUser, random_test_ip, upload_drive_file};
use axum::http::StatusCode;
use entity::{drive_folders, projects, tenants};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serde_json::{Value, json};
use uuid::Uuid;

struct Fixture {
    owner: TestUser,
    member: TestUser,
    tp: TestTenantProject,
    display_id: String,
    project_key: String,
    status_id: String,
}

async fn setup(app: &mut TestApp) -> Fixture {
    let owner = app.insert_user(false, false).await;
    let member = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    crate::common::ensure_tenant_member_for_project(&app.state.db, tp.project_id, member.id).await;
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
        member,
        tp,
        display_id: tenant.display_id,
        project_key: project.key,
        status_id,
    }
}

fn base(fx: &Fixture) -> String {
    format!(
        "/v1/tenants/{}/projects/{}",
        fx.tp.tenant_id, fx.tp.project_id
    )
}

async fn login(app: &mut TestApp, user: &TestUser) {
    app.reset_session_client();
    app.login_session_no_content(&user.email, &user.password)
        .await;
}

async fn create_task(app: &mut TestApp, fx: &Fixture, body: Value) -> (Uuid, i32) {
    let resp = app
        .post_json_with_session(&format!("{}/tasks", base(fx)), body)
        .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let task: Value = resp.json().await.expect("task json");
    (
        task["id"].as_str().expect("task id").parse().unwrap(),
        task["seq_id"].as_i64().expect("seq_id") as i32,
    )
}

async fn create_comment(
    app: &mut TestApp,
    fx: &Fixture,
    task_id: Uuid,
    body: &str,
    parent_comment_id: Option<Uuid>,
    members_only: bool,
) -> Uuid {
    let resp = app
        .post_json_with_session(
            &format!("{}/tasks/{task_id}/comments", base(fx)),
            json!({
                "body": body,
                "parent_comment_id": parent_comment_id,
                "members_only": members_only
            }),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let comment: Value = resp.json().await.expect("comment json");
    comment["id"].as_str().expect("comment id").parse().unwrap()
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

async fn enable_public(app: &mut TestApp, fx: &Fixture, attachments: bool) {
    login(app, &fx.owner).await;
    assert_eq!(
        app.put_json_with_session(
            &format!("/v1/tenants/{}/public-projects", fx.tp.tenant_id),
            json!({ "allow_public_projects": true })
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        app.put_json_with_session(
            &format!("{}/public-access", base(fx)),
            json!({
                "is_public": true,
                "public_attachments": attachments,
                "public_reviews": false
            })
        )
        .await
        .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn hidden_task_is_invisible_to_public_reads_but_visible_to_members() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    login(&mut app, &fx.owner).await;

    let (hidden_id, hidden_seq) = create_task(
        &mut app,
        &fx,
        json!({
            "title": "秘密の計画 unique-hidden-word",
            "status_id": fx.status_id,
            "members_only": true
        }),
    )
    .await;
    let (public_id, public_seq) = create_task(
        &mut app,
        &fx,
        json!({ "title": "公開タスク unique-public-word", "status_id": fx.status_id }),
    )
    .await;
    enable_public(&mut app, &fx, false).await;

    // 所属者には見え、管理可否が付く。
    let detail: Value = app
        .get(&format!("{}/tasks/{hidden_id}", base(&fx)))
        .await
        .json()
        .await
        .expect("detail json");
    assert_eq!(detail["members_only"], true);
    assert_eq!(detail["can_manage_visibility"], true);

    // 匿名の詳細・一覧・検索・公開逆引きからは消える。
    assert_eq!(
        anon_get(&app, &format!("{}/tasks/{hidden_id}", base(&fx)))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    let list: Value = anon_get(&app, &format!("{}/tasks", base(&fx)))
        .await
        .json()
        .await
        .expect("list json");
    let ids: Vec<&str> = list["tasks"]
        .as_array()
        .expect("tasks")
        .iter()
        .map(|t| t["id"].as_str().expect("id"))
        .collect();
    assert!(ids.contains(&public_id.to_string().as_str()));
    assert!(!ids.contains(&hidden_id.to_string().as_str()));
    assert_eq!(list["total"], 1);

    let public_detail: Value = anon_get(&app, &format!("{}/tasks/{public_id}", base(&fx)))
        .await
        .json()
        .await
        .expect("public detail");
    assert_eq!(public_detail["members_only"], false);
    assert!(
        public_detail.get("can_manage_visibility").is_none()
            || public_detail["can_manage_visibility"].is_null()
    );

    let search: Value = anon_get(
        &app,
        &format!("{}/tasks/search?q=unique-hidden-word", base(&fx)),
    )
    .await
    .json()
    .await
    .expect("search json");
    assert_eq!(search["total"], 0);
    let search_owner: Value = app
        .get(&format!("{}/tasks/search?q=unique-hidden-word", base(&fx)))
        .await
        .json()
        .await
        .expect("search owner json");
    assert_eq!(search_owner["total"], 1);

    assert_eq!(
        anon_get(
            &app,
            &format!(
                "/v1/public/{}/tasks/{}-{}",
                fx.display_id, fx.project_key, hidden_seq
            )
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        anon_get(
            &app,
            &format!(
                "/v1/public/{}/tasks/{}-{}",
                fx.display_id, fx.project_key, public_seq
            )
        )
        .await
        .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn visibility_can_be_changed_by_author_or_admin_only() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    login(&mut app, &fx.owner).await;
    let (task_id, _) = create_task(
        &mut app,
        &fx,
        json!({ "title": "表示制限の対象", "status_id": fx.status_id }),
    )
    .await;
    let comment_id = create_comment(&mut app, &fx, task_id, "投稿者のコメント", None, false).await;
    let other_task = create_task(
        &mut app,
        &fx,
        json!({ "title": "別のタスク", "status_id": fx.status_id }),
    )
    .await
    .0;

    let task_vis = format!("{}/tasks/{task_id}/visibility", base(&fx));
    let comment_vis = format!(
        "{}/tasks/{task_id}/comments/{comment_id}/visibility",
        base(&fx)
    );

    // 作成者本人は切り替えられる。
    let res = app
        .put_json_with_session(&task_vis, json!({ "members_only": true }))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = res.json().await.expect("visibility json");
    assert_eq!(body["members_only"], true);

    let res = app
        .put_json_with_session(&comment_vis, json!({ "members_only": true }))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = res.json().await.expect("comment visibility json");
    assert_eq!(body["members_only"], true);

    // プロジェクト Admin 以上は他者の投稿でも切り替えられる。
    let admin = app.insert_user(false, false).await;
    login(&mut app, &fx.owner).await;
    let added = app
        .post_json_with_session(
            &format!("/v1/tenants/{}/members", fx.tp.tenant_id),
            json!({ "user_id": admin.id, "role": "Admin" }),
        )
        .await;
    assert_eq!(added.status(), StatusCode::CREATED);
    login(&mut app, &admin).await;
    assert_eq!(
        app.put_json_with_session(&task_vis, json!({ "members_only": false }))
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        app.put_json_with_session(&comment_vis, json!({ "members_only": false }))
            .await
            .status(),
        StatusCode::OK
    );

    // 第三者の Member は 403。
    login(&mut app, &fx.member).await;
    assert_eq!(
        app.put_json_with_session(&task_vis, json!({ "members_only": true }))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.put_json_with_session(&comment_vis, json!({ "members_only": true }))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );

    // 別タスクのコメント ID と存在しないコメントは 404。
    let wrong = format!(
        "{}/tasks/{other_task}/comments/{comment_id}/visibility",
        base(&fx)
    );
    assert_eq!(
        app.put_json_with_session(&wrong, json!({ "members_only": true }))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    let missing = format!(
        "{}/tasks/{task_id}/comments/{}/visibility",
        base(&fx),
        Uuid::new_v4()
    );
    assert_eq!(
        app.put_json_with_session(&missing, json!({ "members_only": true }))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );

    // 匿名は変更できない。
    let res = anon_put(&app, &task_vis, json!({ "members_only": true })).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

async fn anon_put(app: &TestApp, path: &str, body: Value) -> reqwest::Response {
    let ip = random_test_ip();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client")
        .put(format!("{}{path}", app.base_url()))
        .header("x-forwarded-for", &ip)
        .json(&body)
        .send()
        .await
        .expect("anonymous put")
}

#[tokio::test]
async fn hidden_parent_comment_hides_replies_and_reply_can_be_hidden_alone() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    login(&mut app, &fx.owner).await;
    let (task_id, _) = create_task(
        &mut app,
        &fx,
        json!({ "title": "コメント制限", "status_id": fx.status_id }),
    )
    .await;
    let open_parent = create_comment(&mut app, &fx, task_id, "公開の親", None, false).await;
    let open_reply = create_comment(
        &mut app,
        &fx,
        task_id,
        "公開の返信",
        Some(open_parent),
        false,
    )
    .await;
    let hidden_parent = create_comment(&mut app, &fx, task_id, "制限する親", None, false).await;
    let reply_of_hidden = create_comment(
        &mut app,
        &fx,
        task_id,
        "制限した親の返信",
        Some(hidden_parent),
        false,
    )
    .await;
    let hidden_reply = create_comment(
        &mut app,
        &fx,
        task_id,
        "単体で制限する返信",
        Some(open_parent),
        true,
    )
    .await;

    // 親を制限する。返信自身は制限していなくてもまとめて隠れる。
    assert_eq!(
        app.put_json_with_session(
            &format!(
                "{}/tasks/{task_id}/comments/{hidden_parent}/visibility",
                base(&fx)
            ),
            json!({ "members_only": true })
        )
        .await
        .status(),
        StatusCode::OK
    );
    enable_public(&mut app, &fx, false).await;

    let comments_path = format!("{}/tasks/{task_id}/comments", base(&fx));
    let anon: Value = anon_json(&app, &comments_path).await;
    let anon_ids: Vec<&str> = anon["comments"]
        .as_array()
        .expect("comments")
        .iter()
        .map(|c| c["id"].as_str().expect("id"))
        .collect();
    assert!(anon_ids.contains(&open_parent.to_string().as_str()));
    assert!(!anon_ids.contains(&hidden_parent.to_string().as_str()));
    let open_thread = anon["comments"]
        .as_array()
        .expect("comments")
        .iter()
        .find(|c| c["id"] == open_parent.to_string())
        .expect("open thread");
    let reply_ids: Vec<&str> = open_thread["replies"]
        .as_array()
        .expect("replies")
        .iter()
        .map(|r| r["id"].as_str().expect("id"))
        .collect();
    assert!(reply_ids.contains(&open_reply.to_string().as_str()));
    assert!(!reply_ids.contains(&hidden_reply.to_string().as_str()));
    let anon_text = anon.to_string();
    assert!(!anon_text.contains(&reply_of_hidden.to_string()));

    // 所属者にはすべて見える。
    let owner: Value = app
        .get(&comments_path)
        .await
        .json()
        .await
        .expect("owner json");
    assert_eq!(owner["comments"].as_array().expect("comments").len(), 2);
    let owner_text = owner.to_string();
    assert!(owner_text.contains(&hidden_parent.to_string()));
    assert!(owner_text.contains(&reply_of_hidden.to_string()));
    assert!(owner_text.contains(&hidden_reply.to_string()));

    // 活動履歴にも制限したコメントの参照は出ない。
    let activities: Value =
        anon_json(&app, &format!("{}/tasks/{task_id}/activities", base(&fx))).await;
    let activity_text = activities.to_string();
    assert!(!activity_text.contains(&hidden_parent.to_string()));
    assert!(!activity_text.contains(&reply_of_hidden.to_string()));
}

async fn anon_json(app: &TestApp, path: &str) -> Value {
    let res = anon_get(app, path).await;
    assert_eq!(res.status(), StatusCode::OK, "anonymous json {path}");
    res.json().await.expect("json body")
}

#[tokio::test]
async fn hidden_parent_task_is_null_in_child_and_excluded_from_relations() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    login(&mut app, &fx.owner).await;
    let (parent_id, _) = create_task(
        &mut app,
        &fx,
        json!({
            "title": "制限する親タスク",
            "status_id": fx.status_id,
            "members_only": true
        }),
    )
    .await;
    let (child_id, _) = create_task(
        &mut app,
        &fx,
        json!({
            "title": "子タスク",
            "status_id": fx.status_id,
            "parent_task_id": parent_id
        }),
    )
    .await;
    enable_public(&mut app, &fx, false).await;

    let child: Value = anon_json(&app, &format!("{}/tasks/{child_id}", base(&fx))).await;
    assert!(child["parent_task_id"].is_null(), "親は null になる");

    let relations: Value =
        anon_json(&app, &format!("{}/tasks/{child_id}/relations", base(&fx))).await;
    assert!(relations["parent"].is_null());
    let relations_text = relations.to_string();
    assert!(!relations_text.contains(&parent_id.to_string()));

    assert_eq!(
        anon_get(&app, &format!("{}/tasks/{parent_id}/relations", base(&fx)))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn public_attachments_follow_flags_and_task_visibility() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    login(&mut app, &fx.owner).await;
    let (task_id, task_seq) = create_task(
        &mut app,
        &fx,
        json!({ "title": "添付つきタスク", "status_id": fx.status_id }),
    )
    .await;
    let (hidden_task, _) = create_task(
        &mut app,
        &fx,
        json!({
            "title": "制限タスク",
            "status_id": fx.status_id,
            "members_only": true
        }),
    )
    .await;

    // プロジェクトのルートフォルダへアップロードする（公開添付はプロジェクト付きファイルだけ）。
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

    // テナント共通ファイル（project_id なし）も添付できるが、公開ではメタデータも出さない。
    let common = upload_drive_file(
        &app,
        fx.tp.tenant_id,
        None,
        "customers.txt",
        "text/plain",
        b"secret list",
    )
    .await;
    let common_id: Uuid = common["id"].as_str().expect("file id").parse().unwrap();

    for target in [task_id, hidden_task] {
        let attached = app
            .post_json_with_session(
                &format!("{}/tasks/{target}/attachments", base(&fx)),
                json!({ "drive_file_id": file_id }),
            )
            .await;
        assert_eq!(attached.status(), StatusCode::CREATED);
    }
    assert_eq!(
        app.post_json_with_session(
            &format!("{}/tasks/{task_id}/attachments", base(&fx)),
            json!({ "drive_file_id": common_id }),
        )
        .await
        .status(),
        StatusCode::CREATED
    );

    let content_path = format!("/v1/drive/files/{file_id}/content");
    let list_path = format!("{}/tasks/{task_id}/attachments", base(&fx));
    let hidden_list_path = format!("{}/tasks/{hidden_task}/attachments", base(&fx));

    // 添付の公開が無効なら、公開されていても 404 と空一覧。
    enable_public(&mut app, &fx, false).await;
    assert_eq!(
        anon_get(&app, &list_path).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        anon_get(&app, &content_path).await.status(),
        StatusCode::NOT_FOUND
    );
    let detail: Value = anon_json(&app, &format!("{}/tasks/{task_id}", base(&fx))).await;
    assert_eq!(
        detail["attachments"].as_array().expect("attachments").len(),
        0
    );

    // 添付も公開すると、可視タスクに付いたプロジェクトファイルだけが読める。
    enable_public(&mut app, &fx, true).await;
    let list: Value = anon_json(&app, &list_path).await;
    assert_eq!(
        list["attachments"].as_array().expect("attachments").len(),
        1
    );
    let detail: Value = anon_json(&app, &format!("{}/tasks/{task_id}", base(&fx))).await;
    assert_eq!(
        detail["attachments"].as_array().expect("attachments").len(),
        1
    );
    assert!(
        !detail.to_string().contains(&common_id.to_string()),
        "共通ファイルのメタデータは詳細にも出ない"
    );
    let lookup: Value = anon_json(
        &app,
        &format!(
            "/v1/public/{}/tasks/{}-{task_seq}",
            fx.display_id, fx.project_key
        ),
    )
    .await;
    assert_eq!(
        lookup["attachments"].as_array().expect("attachments").len(),
        1
    );
    assert!(!lookup.to_string().contains(&common_id.to_string()));
    let content = anon_get(&app, &content_path).await;
    assert_eq!(content.status(), StatusCode::OK);
    assert_eq!(
        content
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store"),
        "匿名の公開読み取りで取った本体は保存させない"
    );
    assert_eq!(content.text().await.expect("body"), "public spec");

    // 制限タスクの一覧は 404。ファイルは可視タスクにも付いているので content は読める。
    assert_eq!(
        anon_get(&app, &hidden_list_path).await.status(),
        StatusCode::NOT_FOUND
    );

    // 不正な Bearer は 401（匿名へ落とさない）。
    let invalid = reqwest::Client::new()
        .get(format!("{}{content_path}", app.base_url()))
        .header("authorization", "Bearer invalid")
        .header("x-forwarded-for", random_test_ip())
        .send()
        .await
        .expect("content invalid");
    assert_eq!(invalid.status(), StatusCode::UNAUTHORIZED);

    // 存在しないファイルは 404。
    let missing = format!("/v1/drive/files/{}/content", Uuid::new_v4());
    assert_eq!(
        anon_get(&app, &missing).await.status(),
        StatusCode::NOT_FOUND
    );
    // 共通ファイルの本文も 404。
    assert_eq!(
        anon_get(&app, &format!("/v1/drive/files/{common_id}/content"))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn public_relations_parent_is_sanitized_and_hidden_parent_filter_matches_nothing() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    login(&mut app, &fx.owner).await;
    let (grandparent, _) = create_task(
        &mut app,
        &fx,
        json!({
            "title": "隠れた祖父",
            "status_id": fx.status_id,
            "members_only": true
        }),
    )
    .await;
    let (parent, _) = create_task(
        &mut app,
        &fx,
        json!({
            "title": "公開の親",
            "status_id": fx.status_id,
            "parent_task_id": grandparent
        }),
    )
    .await;
    let (child, _) = create_task(
        &mut app,
        &fx,
        json!({
            "title": "公開の子",
            "status_id": fx.status_id,
            "parent_task_id": parent
        }),
    )
    .await;
    let (hidden_blocker, _) = create_task(
        &mut app,
        &fx,
        json!({
            "title": "隠れたブロッカー",
            "status_id": fx.status_id,
            "members_only": true
        }),
    )
    .await;
    let rel = app
        .post_json_with_session(
            &format!("{}/tasks/{parent}/relations", base(&fx)),
            json!({ "target_task_id": hidden_blocker, "type": "blocked_by" }),
        )
        .await;
    assert_eq!(rel.status(), StatusCode::CREATED);
    enable_public(&mut app, &fx, false).await;

    let relations: Value = anon_json(&app, &format!("{}/tasks/{child}/relations", base(&fx))).await;
    assert_eq!(relations["parent"]["id"], parent.to_string());
    assert!(relations["parent"]["parent_task_id"].is_null());
    assert_eq!(
        relations["parent"]["blockers"]
            .as_array()
            .expect("blockers")
            .len(),
        0
    );
    let text = relations.to_string();
    assert!(!text.contains(&grandparent.to_string()));
    assert!(!text.contains(&hidden_blocker.to_string()));

    // 隠れた親の UUID を指定しても子は返らない。
    let filtered: Value = anon_json(
        &app,
        &format!("{}/tasks?parent_task_id={grandparent}", base(&fx)),
    )
    .await;
    assert_eq!(filtered["tasks"].as_array().expect("tasks").len(), 0);
    let visible: Value = anon_json(
        &app,
        &format!("{}/tasks?parent_task_id={parent}", base(&fx)),
    )
    .await;
    assert_eq!(visible["tasks"].as_array().expect("tasks").len(), 1);
    assert_eq!(visible["tasks"][0]["id"], child.to_string());
}

#[tokio::test]
async fn anonymous_assignee_filters_do_not_reveal_unknown_names() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    login(&mut app, &fx.owner).await;
    create_task(
        &mut app,
        &fx,
        json!({ "title": "公開タスク", "status_id": fx.status_id }),
    )
    .await;
    enable_public(&mut app, &fx, false).await;

    // 存在しない名前でも公開では 400 にせず 0 件。所属者には従来どおり 400。
    let anon: Value = anon_json(&app, &format!("{}/tasks?q=assignee:nobody-here", base(&fx))).await;
    assert_eq!(anon["tasks"].as_array().expect("tasks").len(), 0);
    // `@me` は閲覧者が居ないので未知の値として 400（0 件や全件に倒さない）
    for query in ["assignee:@me", "-assignee:@me", "author:@me"] {
        let res = anon_get(&app, &format!("{}/tasks?q={query}", base(&fx))).await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "anonymous {query}");
    }
    let owner = app
        .get(&format!("{}/tasks?q=assignee:nobody-here", base(&fx)))
        .await;
    assert_eq!(owner.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn comment_visibility_permission_is_returned_per_comment() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    login(&mut app, &fx.owner).await;
    let (task_id, _) = create_task(
        &mut app,
        &fx,
        json!({ "title": "コメント権限のタスク", "status_id": fx.status_id }),
    )
    .await;
    let owner_comment =
        create_comment(&mut app, &fx, task_id, "オーナーのコメント", None, false).await;
    login(&mut app, &fx.member).await;
    let member_comment =
        create_comment(&mut app, &fx, task_id, "メンバーのコメント", None, false).await;

    let comments: Value = app
        .get(&format!("{}/tasks/{task_id}/comments", base(&fx)))
        .await
        .json()
        .await
        .expect("member comments");
    let find = |value: &Value, id: Uuid| -> bool {
        value["comments"]
            .as_array()
            .expect("comments")
            .iter()
            .find(|c| c["id"] == id.to_string())
            .expect("comment")["can_manage_visibility"]
            .as_bool()
            .expect("bool")
    };
    assert!(!find(&comments, owner_comment));
    assert!(find(&comments, member_comment));

    login(&mut app, &fx.owner).await;
    let comments: Value = app
        .get(&format!("{}/tasks/{task_id}/comments", base(&fx)))
        .await
        .json()
        .await
        .expect("owner comments");
    assert!(find(&comments, owner_comment));
    assert!(find(&comments, member_comment));

    enable_public(&mut app, &fx, false).await;
    let anon: Value = anon_json(&app, &format!("{}/tasks/{task_id}/comments", base(&fx))).await;
    assert!(!find(&anon, owner_comment));
    assert!(!find(&anon, member_comment));
}

/// `KEY-N` はテナントの中で解決するので、同じテナントの非公開プロジェクトのリポジトリの PR・コミット・
/// ブランチも公開タスクに結び付く。公開読み取り（匿名・認証済みの非所属者）ではそれらを返さない。
#[tokio::test]
async fn public_task_forge_hides_links_from_private_project_repositories() {
    use service::forge::events::{ForgeCommit, ForgeRepo};

    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let stranger = app.insert_user(false, false).await;
    login(&mut app, &fx.owner).await;
    let (task_id, seq) = create_task(
        &mut app,
        &fx,
        json!({ "title": "公開タスク", "status_id": fx.status_id }),
    )
    .await;
    enable_public(&mut app, &fx, false).await;
    let key = format!("{}-{seq}", fx.project_key);

    let private_project = crate::forge_commit_links_integration::insert_project(
        &app,
        fx.tp.tenant_id,
        &format!(
            "P{}",
            Uuid::new_v4().simple().to_string()[..6].to_uppercase()
        ),
    )
    .await;
    let repo = |name: &str| ForgeRepo {
        host: "github".into(),
        host_url: "https://github.com".into(),
        repo_owner: "acme".into(),
        repo_name: name.into(),
    };
    // 同じ SHA のコミットを両方のリポジトリから届ける。行はリポジトリごとに分かれるので、
    // SHA だけで見分けると非公開側の履歴も通ってしまう
    let shared_sha = format!("{:x}", Uuid::new_v4().as_u128());
    for (project_id, name) in [
        (fx.tp.project_id, "public-repo"),
        (private_project, "secret-repo"),
    ] {
        crate::common::insert_github_integration(
            &app.state.db,
            project_id,
            crate::forge_commit_links_integration::unique_installation_id(),
            "acme",
            name,
            fx.owner.id,
        )
        .await;
        service::forge::commits::apply_push(
            &app.state.db,
            project_id,
            &repo(name),
            &[ForgeCommit {
                html_url: format!("https://github.com/acme/{name}/commit/{shared_sha}"),
                sha: shared_sha.clone(),
                message: format!("fix: commit-in-{name} {key}"),
                author_handle: "yupix".into(),
                author_name: "Yupix".into(),
                committed_at: chrono::Utc::now(),
            }],
        )
        .await
        .expect("apply push");
        let applied = service::forge::pull_requests::apply_pull_request(
            &app.state.db,
            project_id,
            &repo(name),
            7,
            service::forge::pull_requests::PullRequestSnapshot {
                title: format!("feat: pr-in-{name} ({key})"),
                body: String::new(),
                author_handle: "yupix".into(),
                state: "open".into(),
                draft: Some(false),
                merged_at: None,
                head_sha: format!("{:x}", Uuid::new_v4().as_u128()),
                head_branch: format!("branch-in-{name}"),
                head_repo: None,
                html_url: format!("https://github.com/acme/{name}/pull/7"),
                updated_at: chrono::Utc::now(),
            },
            false,
            None,
            || async { Err(anyhow::anyhow!("取り直さない")) },
            |_| async { Ok(true) },
        )
        .await
        .expect("apply pull request");
        assert!(applied);
        service::forge::branches::apply_branch_created(
            &app.state.db,
            project_id,
            &repo(name),
            &format!("{key}-branch-in-{name}"),
            &format!("https://github.com/acme/{name}/tree/x"),
        )
        .await
        .expect("apply branch");
    }

    let forge_path = format!("{}/tasks/{task_id}/forge", base(&fx));
    let activities_path = format!("{}/tasks/{task_id}/activities", base(&fx));

    // 所属者には両方のリポジトリのものが見える（前提の確認）
    login(&mut app, &fx.owner).await;
    for path in [&forge_path, &activities_path] {
        let res = app.get_with_session(path).await;
        assert_eq!(res.status(), StatusCode::OK, "{path}");
        let text = res.text().await.expect("body");
        assert!(
            text.contains("secret-repo"),
            "所属者は {path} で非公開側も見える: {text}"
        );
        assert!(
            text.contains("public-repo"),
            "所属者は {path} で公開側も見える: {text}"
        );
    }

    login(&mut app, &stranger).await;
    let mut readers = Vec::new();
    for path in [&forge_path, &activities_path] {
        let res = anon_get(&app, path).await;
        assert_eq!(res.status(), StatusCode::OK, "匿名 {path}");
        readers.push(("匿名", path, res.text().await.expect("body")));
        let res = app.get_with_session(path).await;
        assert_eq!(res.status(), StatusCode::OK, "非所属者 {path}");
        readers.push(("非所属者", path, res.text().await.expect("body")));
    }
    for (who, path, text) in readers {
        assert!(
            !text.contains("secret-repo"),
            "{who} の {path} に非公開側が出た: {text}"
        );
        assert!(
            text.contains("public-repo"),
            "{who} の {path} に公開側が出ない: {text}"
        );
    }
    let forge: Value = anon_json(&app, &forge_path).await;
    assert_eq!(forge["pull_requests"].as_array().expect("prs").len(), 1);
    assert_eq!(forge["commits"].as_array().expect("commits").len(), 1);
    assert_eq!(forge["branches"].as_array().expect("branches").len(), 1);
    assert_eq!(forge["commits"][0]["pull_requests"], json!([]));

    app.cleanup_user(stranger.id).await;
}

/// 公開の履歴のコミットの照合は、(repository_id, sha) の一意索引で一点を引く。dedupe_key の
/// コミット ID だけで照合すると索引が repository_id の範囲を全部なめる
#[tokio::test]
async fn public_forge_activity_commit_lookup_uses_repo_sha_index() {
    use sea_orm::{
        ColumnTrait, ConnectionTrait, DbBackend, QueryFilter, QueryTrait, Statement,
        TransactionTrait,
    };

    let app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let repository_id = Uuid::new_v4();
    let mut stmt = entity::task_activities::Entity::find()
        .filter(entity::task_activities::Column::TaskId.eq(Uuid::new_v4()))
        .filter(service::task_comments::public_forge_activity_condition(
            Some(repository_id),
            tp.project_id,
        ))
        .build(DbBackend::Postgres);
    stmt.sql = format!("EXPLAIN (FORMAT JSON) {}", stmt.sql);

    let txn = app.state.db.begin().await.expect("begin");
    // コミットの多いリポジトリを作り、統計を取り直す（行が少ないと範囲を全部読む方が安くなる）。
    // 作った行は最後の rollback で消える
    txn.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO forge_repositories (id, project_id, host, host_url, owner, name) VALUES ($1, $2, 'github', 'https://github.com', 'acme', 'many-commits')",
        [repository_id.into(), tp.project_id.into()],
    ))
    .await
    .expect("insert repository");
    txn.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO forge_commits (id, project_id, repository_id, sha, message, author_name, committed_at, html_url) SELECT gen_random_uuid(), $2, $1, md5(i::text), 'm', 'a', now(), 'u' FROM generate_series(1, 20000) i",
        [repository_id.into(), tp.project_id.into()],
    ))
    .await
    .expect("insert commits");
    txn.execute_unprepared("ANALYZE forge_commits")
        .await
        .expect("analyze");
    let row = txn
        .query_one_raw(stmt)
        .await
        .expect("explain")
        .expect("plan row");
    let plan: Value = row.try_get("", "QUERY PLAN").expect("plan json");
    txn.rollback().await.expect("rollback");
    app.cleanup_user(owner.id).await;

    fn index_conds(node: &Value, found: &mut Vec<String>) {
        if node["Relation Name"] == "forge_commits" {
            found.push(node["Index Cond"].as_str().unwrap_or_default().to_string());
        }
        for child in node["Plans"].as_array().into_iter().flatten() {
            index_conds(child, found);
        }
    }
    let mut found = Vec::new();
    index_conds(&plan[0]["Plan"], &mut found);
    assert!(
        !found.is_empty() && found.iter().all(|cond| cond.contains("sha")),
        "forge_commits を (repository_id, sha) で引いていない: {found:?} / {plan}"
    );
}

/// 匿名で読むマイルストーンの件数には、メンバー限定のタスクを数えない（所属者には数える）
#[tokio::test]
async fn public_milestone_counts_exclude_members_only_tasks() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    login(&mut app, &fx.owner).await;
    let resp = app
        .post_json_with_session(
            &format!("{}/milestones", base(&fx)),
            json!({ "name": "v1", "due_date": "2026-07-01" }),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let milestone: Value = resp.json().await.expect("milestone json");
    let milestone_id = milestone["id"].as_str().expect("milestone id").to_string();
    for members_only in [true, false] {
        create_task(
            &mut app,
            &fx,
            json!({
                "title": "マイルストーンのタスク",
                "status_id": fx.status_id,
                "milestone_id": milestone_id,
                "members_only": members_only
            }),
        )
        .await;
    }
    enable_public(&mut app, &fx, false).await;
    let path = format!("{}/milestones/{milestone_id}", base(&fx));

    login(&mut app, &fx.owner).await;
    let res = app.get_with_session(&path).await;
    assert_eq!(res.status(), StatusCode::OK);
    let detail: Value = res.json().await.expect("detail json");
    assert_eq!(detail["task_counts"]["total"], 2, "所属者は両方を数える");

    let detail = anon_json(&app, &path).await;
    assert_eq!(
        detail["task_counts"]["total"], 1,
        "匿名にメンバー限定タスクの件数が漏れた: {detail}"
    );
}

/// 公開の読み取りのスプリント詳細は、件数にもバーンダウンにもメンバー限定のタスクを数えない。
/// 所属者は両方を数える（TASK-907）。
#[tokio::test]
async fn public_sprint_counts_and_burndown_exclude_members_only_tasks() {
    use sea_orm::{ConnectionTrait, Statement};

    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    login(&mut app, &fx.owner).await;
    let resp = app
        .post_json_with_session(
            &format!("{}/sprints", base(&fx)),
            json!({ "name": "スプリント 1", "start_date": "2026-06-01", "end_date": "2026-06-14" }),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let sprint: Value = resp.json().await.expect("sprint json");
    let sprint_id = sprint["id"].as_str().expect("sprint id").to_string();
    let mut task_ids = Vec::new();
    for members_only in [true, false] {
        let (task_id, _) = create_task(
            &mut app,
            &fx,
            json!({
                "title": "スプリントのタスク",
                "status_id": fx.status_id,
                "members_only": members_only
            }),
        )
        .await;
        task_ids.push(task_id);
    }
    let assign = app
        .post_json_with_session(
            &format!("{}/sprints/{sprint_id}/tasks", base(&fx)),
            json!({ "task_ids": task_ids }),
        )
        .await;
    assert_eq!(assign.status(), StatusCode::OK);
    // バーンダウンが作った日に依らぬよう、タスクをスプリントの初日に作ったことにする
    app.state
        .db
        .execute_raw(Statement::from_sql_and_values(
            app.state.db.get_database_backend(),
            "UPDATE tasks SET created_at = $1::timestamptz WHERE id IN ($2, $3)",
            [
                "2026-06-01T09:00:00Z".into(),
                task_ids[0].into(),
                task_ids[1].into(),
            ],
        ))
        .await
        .expect("set task created_at");
    enable_public(&mut app, &fx, false).await;
    let path = format!("{}/sprints/{sprint_id}", base(&fx));

    fn remaining(detail: &Value) -> (i64, u64) {
        let burndown = detail["burndown"].as_array().expect("burndown");
        let first = burndown.first().expect("first burndown point");
        let last = burndown.last().expect("last burndown point");
        (
            first["ideal_remaining"].as_i64().expect("ideal_remaining"),
            last["actual_remaining"].as_u64().expect("actual_remaining"),
        )
    }

    login(&mut app, &fx.owner).await;
    let res = app.get_with_session(&path).await;
    assert_eq!(res.status(), StatusCode::OK);
    let detail: Value = res.json().await.expect("detail json");
    assert_eq!(detail["task_counts"]["total"], 2, "所属者は両方を数える");
    assert_eq!(
        detail["task_counts"]["in_progress"], 2,
        "所属者は両方を数える"
    );
    assert_eq!(
        remaining(&detail),
        (2, 2),
        "所属者のバーンダウンは両方を数える: {detail}"
    );

    let detail = anon_json(&app, &path).await;
    assert_eq!(
        detail["task_counts"]["total"], 1,
        "匿名にメンバー限定タスクの件数が漏れた: {detail}"
    );
    assert_eq!(
        detail["task_counts"]["in_progress"], 1,
        "匿名にメンバー限定タスクの件数が漏れた: {detail}"
    );
    assert_eq!(
        remaining(&detail),
        (1, 1),
        "匿名のバーンダウンにメンバー限定タスクが入った: {detail}"
    );
}

/// 「メンバーのみ」の切り替えは、値が変わったときだけ履歴と監査ログに 1 行ずつ残り、
/// 公開読み取りの履歴には出ない（TASK-936）。
#[tokio::test]
async fn visibility_changes_are_recorded_once_and_hidden_from_public_history() {
    use sea_orm::{ColumnTrait, PaginatorTrait, QueryFilter};

    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    enable_public(&mut app, &fx, false).await;
    let (task_id, _) = create_task(
        &mut app,
        &fx,
        json!({ "title": "切り替えの対象", "status_id": fx.status_id }),
    )
    .await;
    let comment_id = create_comment(&mut app, &fx, task_id, "コメント", None, false).await;
    let task_vis = format!("{}/tasks/{task_id}/visibility", base(&fx));
    let comment_vis = format!(
        "{}/tasks/{task_id}/comments/{comment_id}/visibility",
        base(&fx)
    );
    let activities_path = format!("{}/tasks/{task_id}/activities?limit=100", base(&fx));

    async fn changes(app: &TestApp, path: &str) -> (Vec<Value>, i64) {
        let res = app.get_with_session(path).await;
        assert_eq!(res.status(), StatusCode::OK);
        let body: Value = res.json().await.expect("activities json");
        let rows = body["activities"]
            .as_array()
            .expect("activities")
            .iter()
            .filter(|a| a["event_type"] == "visibility_changed")
            .cloned()
            .collect();
        (rows, body["total"].as_i64().expect("total"))
    }
    async fn put(app: &TestApp, path: &str, members_only: bool) -> StatusCode {
        app.put_json_with_session(path, json!({ "members_only": members_only }))
            .await
            .status()
    }
    let audit_db = app.state.db.clone();
    let tenant_id = fx.tp.tenant_id;
    let audit_count = |action: &'static str| {
        let db = audit_db.clone();
        async move {
            entity::audit_logs::Entity::find()
                .filter(entity::audit_logs::Column::Action.eq(action))
                .filter(entity::audit_logs::Column::TenantId.eq(tenant_id))
                .count(&db)
                .await
                .expect("audit count")
        }
    };

    // タスク: 付ける → 同じ値 → 外す
    assert_eq!(put(&app, &task_vis, true).await, StatusCode::OK);
    let (rows, _) = changes(&app, &activities_path).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["payload"], json!({ "members_only": true }));
    assert_eq!(rows[0]["user"]["id"], fx.owner.id.to_string());
    assert_eq!(put(&app, &task_vis, true).await, StatusCode::OK);
    assert_eq!(changes(&app, &activities_path).await.0.len(), 1);
    assert_eq!(audit_count("task.visibility.update").await, 1);
    assert_eq!(put(&app, &task_vis, false).await, StatusCode::OK);
    let (rows, _) = changes(&app, &activities_path).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["payload"], json!({ "members_only": false }));

    // コメント: 付ける → 同じ値 → 外す
    assert_eq!(put(&app, &comment_vis, true).await, StatusCode::OK);
    assert_eq!(put(&app, &comment_vis, true).await, StatusCode::OK);
    assert_eq!(put(&app, &comment_vis, false).await, StatusCode::OK);
    let (rows, owner_total) = changes(&app, &activities_path).await;
    assert_eq!(rows.len(), 4);
    let with_comment = rows
        .iter()
        .filter(|a| a["payload"]["comment_id"] == comment_id.to_string())
        .count();
    assert_eq!(with_comment, 2, "{rows:?}");

    let log = entity::audit_logs::Entity::find()
        .filter(entity::audit_logs::Column::Action.eq("task.comment.visibility.update"))
        .filter(entity::audit_logs::Column::TenantId.eq(fx.tp.tenant_id))
        .all(&app.state.db)
        .await
        .expect("audit rows");
    assert_eq!(log.len(), 2);
    assert!(log.iter().all(|l| l.actor_id == Some(fx.owner.id)
        && l.resource_type == "task_comment"
        && l.resource_id == comment_id.to_string()));
    assert!(log.iter().any(|l| {
        l.metadata.as_ref().is_some_and(|m| {
            m["before"] == json!({ "members_only": false })
                && m["after"] == json!({ "members_only": true })
                && m["task_id"] == task_id.to_string()
        })
    }));
    assert_eq!(audit_count("task.visibility.update").await, 2);

    // 権限の無い所属者は 403 で、記録は増えない
    login(&mut app, &fx.member).await;
    assert_eq!(put(&app, &task_vis, true).await, StatusCode::FORBIDDEN);
    login(&mut app, &fx.owner).await;
    assert_eq!(changes(&app, &activities_path).await.0.len(), 4);
    assert_eq!(audit_count("task.visibility.update").await, 2);

    // 未認証の履歴には 1 行も出ず、件数にも入らない
    let anon = anon_json(&app, &activities_path).await;
    let events: Vec<&str> = anon["activities"]
        .as_array()
        .expect("activities")
        .iter()
        .filter_map(|a| a["event_type"].as_str())
        .collect();
    assert!(events.contains(&"task_created"), "{anon}");
    assert!(!events.contains(&"visibility_changed"), "{anon}");
    assert_eq!(anon["total"].as_i64().expect("total"), owner_total - 4);
}
