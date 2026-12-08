//! 連携の表（`forge_integrations`）を GitHub と Forgejo で共有しても、GitHub の Webhook が
//! 同名のリポジトリと連携した Forgejo のプロジェクトへ入らないこと（TASK-667）。
//!
//! GitHub の連携 API・抜粋の側は `github_http_integration.rs` のシナリオ 19 と
//! `github_snippets_integration.rs` が見る。

use crate::common::{TestApp, insert_forgejo_integration};
use crate::forge_commit_links_integration::{
    REPO_NAME, REPO_OWNER, insert_integration, queued_jobs, sign, unique_installation_id,
};
use uuid::Uuid;

const FORGEJO_URL: &str = "https://code.example.org";

fn payload(event: &str, installation_id: i64, owner: &str, name: &str) -> serde_json::Value {
    let repository = serde_json::json!({ "name": name, "owner": { "login": owner } });
    match event {
        "push" => serde_json::json!({
            "ref": "refs/heads/main",
            "forced": false,
            "created": false,
            "before": "1".repeat(40),
            "after": "2".repeat(40),
            "repository": repository,
            "installation": { "id": installation_id },
            "sender": { "login": "yupix", "id": 20 },
            "commits": [],
        }),
        _ => serde_json::json!({
            "action": "opened",
            "issue": { "number": 1, "title": "t", "state": "open" },
            "repository": repository,
            "installation": { "id": installation_id },
        }),
    }
}

async fn post_webhook(app: &TestApp, event: &str, body: &serde_json::Value) -> u16 {
    let body = serde_json::to_vec(body).expect("serialize body");
    app.client()
        .post(format!("{}/v1/github/webhook", app.base_url()))
        .header("content-type", "application/json")
        .header("X-GitHub-Event", event)
        .header("X-GitHub-Delivery", Uuid::new_v4().to_string())
        .header("X-Hub-Signature-256", sign(&body))
        .body(body)
        .send()
        .await
        .expect("post webhook")
        .status()
        .as_u16()
}

#[tokio::test]
async fn github_webhook_reaches_only_the_github_project_of_the_same_repo() {
    let app = TestApp::new_with_github().await;
    let owner = app.insert_user(false, false).await;
    let forgejo = app.insert_tenant_project(owner.id).await;
    let github = app.insert_tenant_project(owner.id).await;
    insert_forgejo_integration(
        &app.state.db,
        forgejo.project_id,
        FORGEJO_URL,
        REPO_OWNER,
        REPO_NAME,
        1,
        owner.id,
    )
    .await;
    let installation_id = unique_installation_id();
    insert_integration(&app, github.project_id, installation_id, owner.id).await;

    for event in ["push", "issues"] {
        let body = payload(event, installation_id, REPO_OWNER, REPO_NAME);
        assert_eq!(post_webhook(&app, event, &body).await, 200, "{event}");
    }
    let events: Vec<String> = queued_jobs(&app, github.project_id)
        .await
        .into_iter()
        .map(|job| job.event)
        .collect();
    assert_eq!(events, ["push", "issues"]);
    assert!(
        queued_jobs(&app, forgejo.project_id).await.is_empty(),
        "Forgejo のプロジェクトには積まない"
    );
}

#[tokio::test]
async fn github_webhook_for_a_repo_only_forgejo_connects_is_like_no_integration() {
    let app = TestApp::new_with_github().await;
    let owner = app.insert_user(false, false).await;
    let forgejo = app.insert_tenant_project(owner.id).await;
    let name = format!("only-forgejo-{}", Uuid::new_v4().simple());
    insert_forgejo_integration(
        &app.state.db,
        forgejo.project_id,
        FORGEJO_URL,
        REPO_OWNER,
        &name,
        2,
        owner.id,
    )
    .await;
    let installation_id = unique_installation_id();

    for event in ["push", "issues"] {
        // 対照: どこも連携していないリポジトリと同じ応答
        let unknown = payload(event, installation_id, REPO_OWNER, "nobody-connects-this");
        let expected = post_webhook(&app, event, &unknown).await;
        let body = payload(event, installation_id, REPO_OWNER, &name);
        assert_eq!(post_webhook(&app, event, &body).await, expected, "{event}");
    }
    assert!(queued_jobs(&app, forgejo.project_id).await.is_empty());
}
