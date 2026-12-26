//! 匿名モード（トークン無しで公開 API を読む）の CLI の契約テスト。

mod common;

use common::parse;
use serde_json::json;
use task_cli::config::ConfigStore;
use wiremock::matchers::{method, path, query_param, query_param_is_missing};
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

fn project_json() -> serde_json::Value {
    json!({
        "id": "11111111-1111-4111-8111-111111111111",
        "name": "Engineering",
        "description": "",
        "tenant_id": "99999999-9999-4999-8999-999999999999",
        "icon_emoji": null,
        "icon_url": null,
        "key": "ENG",
        "is_personal": false,
        "personal_owner_id": null,
        "inherit_tenant_members": true,
    })
}

fn reviewed_pr(number: i32, state: &str, unresolved: u64, author: &str) -> serde_json::Value {
    json!({
        "pr_number": number,
        "rounds": 2,
        "pr_title": format!("PR {number}"),
        "pr_author": author,
        "unresolved": unresolved,
        "blocking": 0,
        "blocking_fixed": 0,
        "unresolved_fixed": 0,
        "repository": "acme/app",
        "host": "github",
        "host_url": "https://github.com",
        "html_url": null,
        "last_reviewed_at": null,
        "state": state,
        "merged_at": null,
        "merge_effects_processed_at": null,
        "pull_request_id": null,
    })
}

#[tokio::test]
async fn review_pull_requests_accepts_explicit_tenant_and_ignores_query_on_project_api() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/public/acme/projects/ENG"))
        .respond_with(ResponseTemplate::new(200).set_body_json(project_json()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/v1/tenants/99999999-9999-4999-8999-999999999999/projects/11111111-1111-4111-8111-111111111111/reviews/pull-requests",
        ))
        .and(query_param_is_missing("state"))
        .and(query_param_is_missing("limit"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            reviewed_pr(1, "open", 1, "alice"),
            reviewed_pr(2, "merged", 0, "bob"),
        ])))
        .expect(1)
        .mount(&server)
        .await;

    let context = anonymous_context(&server, Some("acme"));
    let cli = parse(&[
        "task",
        "--json",
        "review",
        "pull-requests",
        "--tenant",
        "acme",
        "--project",
        "ENG",
        "--state",
        "open",
        "--unresolved",
        "--limit",
        "1",
    ]);
    let code = task_cli::run(cli, &context).await.unwrap();
    assert_eq!(code, 0);
}

#[tokio::test]
async fn an_anonymous_401_after_project_lookup_exits_5() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/public/acme/projects/ENG"))
        .respond_with(ResponseTemplate::new(200).set_body_json(project_json()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/v1/tenants/99999999-9999-4999-8999-999999999999/projects/11111111-1111-4111-8111-111111111111/statuses",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/v1/tenants/99999999-9999-4999-8999-999999999999/projects/11111111-1111-4111-8111-111111111111/tasks",
        ))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({"message": "unauthorized"})))
        .expect(1)
        .mount(&server)
        .await;

    let context = anonymous_context(&server, Some("acme"));
    let cli = parse(&["task", "tasks", "list", "--project", "ENG"]);
    let err = task_cli::run(cli, &context).await.unwrap_err();
    assert_eq!(err.exit_code, 5, "{}", err.message);
}

#[tokio::test]
async fn a_repeated_comment_cursor_fails_instead_of_returning_partial_results() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/public/acme/projects/ENG"))
        .respond_with(ResponseTemplate::new(200).set_body_json(project_json()))
        .expect(1)
        .mount(&server)
        .await;
    let comments_path = "/v1/tenants/99999999-9999-4999-8999-999999999999/projects/11111111-1111-4111-8111-111111111111/tasks/ENG-42/comments";
    Mock::given(method("GET"))
        .and(path(comments_path))
        .and(query_param_is_missing("cursor"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-next-cursor", "same")
                .set_body_json(json!({"comments": [], "mentions": {}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(comments_path))
        .and(query_param("cursor", "same"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-next-cursor", "same")
                .set_body_json(json!({"comments": [], "mentions": {}})),
        )
        .expect(1)
        .mount(&server)
        .await;

    let context = anonymous_context(&server, Some("acme"));
    let cli = parse(&["task", "tasks", "comments", "ENG-42", "--project", "ENG"]);
    let err = task_cli::run(cli, &context).await.unwrap_err();
    assert_eq!(err.exit_code, 1);
    assert!(err.message.contains("repeated cursor"), "{}", err.message);
}
