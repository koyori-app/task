//! 公開読み取りのページ継続と検索の境界（TASK-339 / TASK-345）。

use crate::common::{TestApp, TestTenantProject, TestUser, random_test_ip};
use axum::http::StatusCode;
use serde_json::{Value, json};

struct Fixture {
    owner: TestUser,
    tp: TestTenantProject,
    status_id: String,
}

async fn setup(app: &mut TestApp) -> Fixture {
    let owner = app.insert_user(false, false).await;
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
    Fixture {
        owner,
        tp,
        status_id,
    }
}

fn base(fx: &Fixture) -> String {
    format!(
        "/v1/tenants/{}/projects/{}",
        fx.tp.tenant_id, fx.tp.project_id
    )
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

async fn enable_public(app: &mut TestApp, fx: &Fixture) {
    app.reset_session_client();
    app.login_session_no_content(&fx.owner.email, &fx.owner.password)
        .await;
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
                "public_attachments": false,
                "public_reviews": false
            })
        )
        .await
        .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn comment_pages_continue_with_strict_cursor_and_skip_hidden_parents() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    app.reset_session_client();
    app.login_session_no_content(&fx.owner.email, &fx.owner.password)
        .await;
    let task: Value = app
        .post_json_with_session(
            &format!("{}/tasks", base(&fx)),
            json!({ "title": "ページング", "status_id": fx.status_id }),
        )
        .await
        .json()
        .await
        .expect("task json");
    let task_id = task["id"].as_str().expect("task id").to_string();
    let comments_path = format!("{}/tasks/{task_id}/comments", base(&fx));

    let mut parent_ids = Vec::new();
    for index in 0..102 {
        let res = app
            .post_json_with_session(
                &comments_path,
                json!({ "body": format!("親コメント {index}") }),
            )
            .await;
        assert_eq!(res.status(), StatusCode::CREATED);
        let body: Value = res.json().await.expect("comment json");
        parent_ids.push(body["id"].as_str().expect("id").to_string());
    }
    // 2 ページ目に回る側の 1 件を制限する（匿名では 101 件、所属者では 102 件）。
    let hidden = &parent_ids[0];
    assert_eq!(
        app.put_json_with_session(
            &format!("{comments_path}/{hidden}/visibility"),
            json!({ "members_only": true })
        )
        .await
        .status(),
        StatusCode::OK
    );
    enable_public(&mut app, &fx).await;

    // 所属者: 102 件 → 100 + 2
    let first = app.get(&comments_path).await;
    assert_eq!(first.status(), StatusCode::OK);
    let cursor = first
        .headers()
        .get("x-next-cursor")
        .and_then(|v| v.to_str().ok())
        .expect("next cursor")
        .to_string();
    let first_body: Value = first.json().await.expect("first json");
    assert_eq!(
        first_body["comments"].as_array().expect("comments").len(),
        100
    );
    let second = app.get(&format!("{comments_path}?cursor={cursor}")).await;
    assert_eq!(second.status(), StatusCode::OK);
    assert!(second.headers().get("x-next-cursor").is_none());
    let second_body: Value = second.json().await.expect("second json");
    assert_eq!(
        second_body["comments"].as_array().expect("comments").len(),
        2
    );
    let mut seen: Vec<String> = first_body["comments"]
        .as_array()
        .unwrap()
        .iter()
        .chain(second_body["comments"].as_array().unwrap().iter())
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    seen.sort();
    let mut expected = parent_ids.clone();
    expected.sort();
    assert_eq!(seen, expected);

    // 匿名: 101 件 → 100 + 1。制限したコメントは出ない。
    let anon_first = anon_get(&app, &comments_path).await;
    assert_eq!(anon_first.status(), StatusCode::OK);
    let anon_cursor = anon_first
        .headers()
        .get("x-next-cursor")
        .and_then(|v| v.to_str().ok())
        .expect("anon next cursor")
        .to_string();
    let anon_first_body: Value = anon_first.json().await.expect("anon first json");
    assert_eq!(
        anon_first_body["comments"]
            .as_array()
            .expect("comments")
            .len(),
        100
    );
    let anon_second = anon_get(&app, &format!("{comments_path}?cursor={anon_cursor}")).await;
    assert_eq!(anon_second.status(), StatusCode::OK);
    assert!(anon_second.headers().get("x-next-cursor").is_none());
    let anon_second_body: Value = anon_second.json().await.expect("anon second json");
    assert_eq!(
        anon_second_body["comments"]
            .as_array()
            .expect("comments")
            .len(),
        1
    );
    let anon_text = anon_first_body.to_string() + &anon_second_body.to_string();
    assert!(!anon_text.contains(hidden));

    // 壊れた cursor は 400。
    for bad in ["not-a-cursor", "", "eyJ4IjoxfQ"] {
        let res = anon_get(&app, &format!("{comments_path}?cursor={bad}")).await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "cursor={bad}");
    }
}

#[tokio::test]
async fn comments_return_all_replies_of_a_thread_without_paging() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    app.reset_session_client();
    app.login_session_no_content(&fx.owner.email, &fx.owner.password)
        .await;
    let task: Value = app
        .post_json_with_session(
            &format!("{}/tasks", base(&fx)),
            json!({ "title": "返信", "status_id": fx.status_id }),
        )
        .await
        .json()
        .await
        .expect("task json");
    let task_id = task["id"].as_str().expect("task id").to_string();
    let comments_path = format!("{}/tasks/{task_id}/comments", base(&fx));
    let parent: Value = app
        .post_json_with_session(&comments_path, json!({ "body": "親" }))
        .await
        .json()
        .await
        .expect("parent json");
    let parent_id = parent["id"].as_str().expect("parent id").to_string();
    for index in 0..101 {
        let res = app
            .post_json_with_session(
                &comments_path,
                json!({ "body": format!("返信 {index}"), "parent_comment_id": parent_id }),
            )
            .await;
        assert_eq!(res.status(), StatusCode::CREATED);
    }
    let list: Value = app
        .get(&comments_path)
        .await
        .json()
        .await
        .expect("list json");
    let threads = list["comments"].as_array().expect("threads");
    assert_eq!(threads.len(), 1);
    assert_eq!(
        threads[0]["replies"].as_array().expect("replies").len(),
        101
    );
}

#[tokio::test]
async fn search_limits_and_empty_query_are_rejected() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    enable_public(&mut app, &fx).await;
    let search = format!("{}/tasks/search", base(&fx));

    // 空・空白は 400。
    for q in ["", "%20", "%20%20%09"] {
        assert_eq!(
            anon_get(&app, &format!("{search}?q={q}")).await.status(),
            StatusCode::BAD_REQUEST,
            "q={q}"
        );
    }
    // 長さは 200 文字まで（日本語で数える）。
    let q200 = "あ".repeat(200);
    let q201 = "あ".repeat(201);
    assert_eq!(
        anon_get(&app, &format!("{search}?q={q200}")).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        anon_get(&app, &format!("{search}?q={q201}")).await.status(),
        StatusCode::BAD_REQUEST
    );
    // offset は 10000 まで。
    assert_eq!(
        anon_get(&app, &format!("{search}?q=abc&offset=10000"))
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        anon_get(&app, &format!("{search}?q=abc&offset=10001"))
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn public_task_list_offset_is_capped_but_members_are_not() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    enable_public(&mut app, &fx).await;
    let list = format!("{}/tasks", base(&fx));

    // 匿名は search_tasks と同じく 10000 まで。深いページは cursor で読む
    for (offset, expected) in [(10_000, StatusCode::OK), (10_001, StatusCode::BAD_REQUEST)] {
        assert_eq!(
            anon_get(&app, &format!("{list}?offset={offset}&q=abc"))
                .await
                .status(),
            expected,
            "anonymous offset={offset}"
        );
    }
    // 所属者の表形式のページ送りは塞がない
    app.reset_session_client();
    app.login_session_no_content(&fx.owner.email, &fx.owner.password)
        .await;
    assert_eq!(
        app.get(&format!("{list}?offset=10001")).await.status(),
        StatusCode::OK
    );
}
