//! タスクの作成の経路（`created_via`）と条件式 `is:automated` の統合テスト（TASK-930）。

use std::collections::BTreeSet;

use axum::http::StatusCode;
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::common::TestApp;
use crate::mcp_integration::{Fixture, api_pat, call, fixture};
use entity::tasks;

fn base(fx: &Fixture) -> String {
    format!(
        "/v1/tenants/{}/projects/{}/tasks",
        fx.tp.tenant_id, fx.tp.project_id
    )
}

async fn stored_via(app: &TestApp, id: &str) -> Option<tasks::TaskCreatedVia> {
    tasks::Entity::find_by_id(Uuid::parse_str(id).unwrap())
        .one(&app.state.db)
        .await
        .expect("find task")
        .expect("task")
        .created_via
}

/// 応答と DB の両方で経路が `want` であることを確かめ、タスクの id を返す。
async fn assert_via(app: &TestApp, task: &Value, want: &str) -> String {
    assert_eq!(task["created_via"], want, "応答の経路: {task}");
    let id = task["id"].as_str().expect("id").to_string();
    let stored = serde_json::to_value(stored_via(app, &id).await).unwrap();
    assert_eq!(stored, want, "DB の経路");
    id
}

async fn list_titles(app: &TestApp, fx: &Fixture, q: &str) -> (BTreeSet<String>, Vec<Value>) {
    let response = app
        .get_with_session(&format!("{}?q={}", base(fx), urlencoding::encode(q)))
        .await;
    assert_eq!(response.status(), StatusCode::OK, "{q}");
    let body: Value = response.json().await.unwrap();
    let tasks = body["tasks"].as_array().expect("tasks").clone();
    assert_eq!(body["total"], tasks.len(), "{q}");
    let titles = tasks
        .iter()
        .map(|t| t["title"].as_str().unwrap().to_string())
        .collect();
    (titles, tasks)
}

fn set(titles: &[&str]) -> BTreeSet<String> {
    titles.iter().map(|t| t.to_string()).collect()
}

#[tokio::test]
async fn created_via_is_recorded_from_the_request_and_filters_with_is_automated() {
    let mut app = TestApp::new().await;
    let fx = fixture(&mut app).await;
    let token = api_pat(&app, &fx).await;

    // 1. セッション（画面）は user
    let res = app
        .post_json_with_session(&base(&fx), json!({ "title": "画面", "status_id": fx.todo }))
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    assert_via(&app, &res.json().await.unwrap(), "user").await;

    // 2. PAT で REST を直接呼ぶと api。一括作成も全件 api
    let res = app
        .post_json_with_bearer(
            &base(&fx),
            json!({ "title": "API", "status_id": fx.todo }),
            &token,
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    assert_via(&app, &res.json().await.unwrap(), "api").await;
    let res = app
        .post_json_with_bearer(
            &format!("{}/bulk-create", base(&fx)),
            json!({ "tasks": [
                { "title": "API一括1", "status_id": fx.todo },
                { "title": "API一括2", "status_id": fx.todo },
            ] }),
            &token,
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let body: Value = res.json().await.unwrap();
    for task in body["tasks"].as_array().expect("tasks") {
        assert_via(&app, task, "api").await;
    }

    // 3. MCP のツールは mcp（同じ PAT でも）
    let created = call(
        &app,
        &token,
        "create_task",
        json!({ "project": fx.project_key, "title": "MCP" }),
    )
    .await
    .json();
    assert_via(&app, &created, "mcp").await;
    let created = call(
        &app,
        &token,
        "bulk_create_tasks",
        json!({
            "project": fx.project_key,
            "tasks": [{ "title": "MCP一括1" }, { "title": "MCP一括2" }],
        }),
    )
    .await
    .json();
    for task in created["tasks"].as_array().expect("tasks") {
        assert_via(&app, task, "mcp").await;
    }

    // 4. 本文に created_via を入れても受け取らない
    let res = app
        .post_json_with_bearer(
            &base(&fx),
            json!({ "title": "偽装", "status_id": fx.todo, "created_via": "user" }),
            &token,
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    assert_via(&app, &res.json().await.unwrap(), "api").await;

    // 5. 記録の無い（列を足す前の）タスクは NULL として -is:automated の側に残る
    let res = app
        .post_json_with_session(
            &base(&fx),
            json!({ "title": "記録なし", "status_id": fx.todo }),
        )
        .await;
    let legacy = assert_via(&app, &res.json().await.unwrap(), "user").await;
    tasks::ActiveModel {
        id: Set(Uuid::parse_str(&legacy).unwrap()),
        created_via: Set(None),
        ..Default::default()
    }
    .update(&app.state.db)
    .await
    .expect("clear created_via");

    let (all, _) = list_titles(&app, &fx, "").await;
    let (automated, _) = list_titles(&app, &fx, "is:automated").await;
    assert_eq!(
        automated,
        set(&[
            "API",
            "API一括1",
            "API一括2",
            "MCP",
            "MCP一括1",
            "MCP一括2",
            "偽装"
        ])
    );
    let (manual, manual_tasks) = list_titles(&app, &fx, "-is:automated").await;
    assert_eq!(manual, set(&["画面", "記録なし"]));
    let legacy_task = manual_tasks
        .iter()
        .find(|t| t["title"] == "記録なし")
        .unwrap();
    assert_eq!(legacy_task["created_via"], Value::Null);
    assert_eq!(automated.len() + manual.len(), all.len());

    // 6. 両立しない条件は 0 件、綴りの誤りは 400
    let (none, _) = list_titles(&app, &fx, "is:automated -is:automated").await;
    assert!(none.is_empty());
    let res = app
        .get_with_session(&format!(
            "{}?q={}",
            base(&fx),
            urlencoding::encode("is:automatd")
        ))
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["message"], "invalid-task-query");
    assert_eq!(body["errors"][0]["code"], "invalid-value");
}
