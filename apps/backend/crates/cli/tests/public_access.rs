//! 匿名モード（トークン無しで公開 API を読む）の CLI の契約テスト。

mod common;

use common::parse;
use serde_json::json;
use task_cli::config::ConfigStore;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn anonymous_context(server: &MockServer, tenant: Option<&str>) -> task_cli::Context {
    let home = std::env::temp_dir().join(format!("task-anon-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let uri = server.uri();
    let tenant = tenant.map(str::to_owned);
    task_cli::Context::new(ConfigStore::from_home(&home), move |key| match key {
        "TASK_API_URL" => Some(uri.clone()),
        "TASK_TENANT" => tenant.clone(),
        _ => None,
    })
}

fn task_json() -> serde_json::Value {
    json!({
        "tenant_id": "99999999-9999-4999-8999-999999999999",
        "id": "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
        "project_id": "11111111-1111-4111-8111-111111111111",
        "seq_id": 42,
        "title": "Public task",
        "description": "hello",
        "status_id": "33333333-3333-4333-8333-333333333333",
        "priority": "Medium",
        "progress_pct": 0,
        "is_archived": false,
        "assignees": [],
        "labels": [],
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-01T00:00:00Z",
        "custom_field_values": [],
        "mentions": {},
        "reactions": [],
        "attachments": []
    })
}

#[tokio::test]
async fn show_key_reads_the_public_endpoint_without_a_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/public/acme/tasks/ENG-42"))
        .respond_with(ResponseTemplate::new(200).set_body_json(task_json()))
        .expect(1)
        .mount(&server)
        .await;

    let context = anonymous_context(&server, Some("acme"));
    let cli = parse(&["task", "--json", "tasks", "show", "ENG-42"]);
    let code = task_cli::run(cli, &context).await.unwrap();
    assert_eq!(code, 0);
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].headers.get("authorization").is_none());
}

#[tokio::test]
async fn writes_are_rejected_before_sending() {
    let server = MockServer::start().await;
    let context = anonymous_context(&server, Some("acme"));
    let cli = parse(&[
        "task",
        "tasks",
        "create",
        "--project",
        "ENG",
        "--title",
        "new",
    ]);
    let err = task_cli::run(cli, &context).await.unwrap_err();
    assert_eq!(err.exit_code, 2);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn anonymous_needs_a_tenant_display_id() {
    let server = MockServer::start().await;
    let context = anonymous_context(&server, None);
    let cli = parse(&["task", "tasks", "show", "ENG-42"]);
    let err = task_cli::run(cli, &context).await.unwrap_err();
    assert_eq!(err.exit_code, 2);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn an_invalid_token_does_not_fall_back_to_anonymous() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(
            "/v1/tenants/99999999-9999-4999-8999-999999999999/projects",
        ))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({"message": "unauthorized"})))
        .mount(&server)
        .await;
    let home = std::env::temp_dir().join(format!("task-badtoken-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    let uri = server.uri();
    let context = task_cli::Context::new(ConfigStore::from_home(&home), move |key| match key {
        "TASK_API_URL" => Some(uri.clone()),
        "TASK_TOKEN" => Some("bad-token".into()),
        "TASK_TENANT" => Some("99999999-9999-4999-8999-999999999999".into()),
        _ => None,
    });
    let cli = parse(&["task", "tasks", "show", "ENG-42"]);
    let err = task_cli::run(cli, &context).await.unwrap_err();
    assert_eq!(err.exit_code, 3);
}
