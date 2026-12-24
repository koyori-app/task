//! 連携の表（`forge_integrations`）を GitHub と Forgejo で共有しても、GitHub の Webhook が
//! 同名のリポジトリと連携した Forgejo のプロジェクトへ入らないこと（TASK-667）。
//!
//! GitHub の連携 API・抜粋の側は `github_http_integration.rs` のシナリオ 19 と
//! `github_snippets_integration.rs` が見る。

use crate::common::{TestApp, insert_forgejo_integration, insert_gitlab_integration};
use crate::forge_commit_links_integration::{
    REPO_NAME, REPO_OWNER, insert_integration, queued_jobs, sign, unique_installation_id,
};
use entity::forge_webhook_deliveries;
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};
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

const GITLAB_COM: &str = "https://gitlab.com";
const GITLAB_SELF_HOSTED: &str = "https://code.example.org/gitlab";

/// GitLab の行は DB に入り、`Integration::Gitlab` として往復する。入れ子の group を含む
/// owner・サブパスの host_url がそのまま残り、GitHub の行としては引かれない（TASK-211）
#[tokio::test]
async fn gitlab_integration_round_trips_through_the_table() {
    let app = TestApp::new_with_github().await;
    let owner = app.insert_user(false, false).await;
    let project = app.insert_tenant_project(owner.id).await;
    let row = insert_gitlab_integration(
        &app.state.db,
        project.project_id,
        GITLAB_SELF_HOSTED,
        "group/sub",
        "app",
        77,
        owner.id,
    )
    .await;

    let found = service::forge::integration::find_for_project(&app.state.db, project.project_id)
        .await
        .expect("find")
        .expect("integration");
    let service::forge::integration::Integration::Gitlab(gitlab) = &found else {
        panic!("GitLab の行になる: {found:?}");
    };
    assert_eq!(gitlab.id, row.id);
    assert_eq!(gitlab.host_url, GITLAB_SELF_HOSTED);
    assert_eq!(
        (gitlab.repo_owner.as_str(), gitlab.repo_name.as_str()),
        ("group/sub", "app")
    );
    assert_eq!((gitlab.repo_id, gitlab.webhook_id), (77, 78));
    assert_eq!(found.host(), "gitlab");

    // GitHub の経路は GitLab の行を引かない
    assert!(
        service::forge::integration::find_github_for_project(&app.state.db, project.project_id)
            .await
            .expect("find github")
            .is_none()
    );

    // RepoRef はホスト・host_url・多段の owner をそのまま持つ
    let repo = service::reviews::RepoRef::from_integration(Some(&found));
    assert_eq!(
        (
            repo.host.as_str(),
            repo.host_url.as_str(),
            repo.owner.as_str(),
            repo.name.as_str()
        ),
        ("gitlab", GITLAB_SELF_HOSTED, "group/sub", "app")
    );
    assert!(repo.is_linked());
}

/// gitlab.com と self-hosted に同じ `owner/name` の PR #N があると、host を省いた読みは
/// 曖昧（409 の規則）で、host_url を渡せば決まる。現在の連携先が GitLab ならそれが先に決める
#[tokio::test]
async fn same_gitlab_repo_on_two_instances_is_ambiguous_without_the_host_url() {
    use entity::reviews;
    use sea_orm::{ActiveModelTrait, ActiveValue::Set};
    use service::reviews::{ReviewError, resolve_historical_repo_scope};

    let app = TestApp::new_with_github().await;
    let owner = app.insert_user(false, false).await;
    let project = app.insert_tenant_project(owner.id).await;
    for host_url in [GITLAB_COM, GITLAB_SELF_HOSTED] {
        let pull_request_id = crate::common::review_pull_request(
            &app.state.db,
            project.project_id,
            "gitlab",
            host_url,
            "group/sub",
            "app",
            7,
        )
        .await;
        reviews::ActiveModel {
            id: Set(Uuid::new_v4()),
            project_id: Set(project.project_id),
            pull_request_id: Set(pull_request_id),
            reviewer_id: Set(owner.id),
            round: Set(1),
            head_sha: Set("1".repeat(40)),
            summary: Set(String::new()),
            created_at: Set(chrono::Utc::now().into()),
            ..Default::default()
        }
        .insert(&app.state.db)
        .await
        .expect("insert round");
    }
    let resolve = |host: Option<&'static str>, host_url: Option<&'static str>| {
        resolve_historical_repo_scope(
            &app.state.db,
            project.project_id,
            7,
            "group/sub",
            "app",
            host,
            host_url,
        )
    };

    // 連携が無く、ホストも host_url も省くと決められない。host だけでは gitlab が 2 つ残る
    assert!(matches!(
        resolve(None, None).await,
        Err(ReviewError::AmbiguousPullRequestHost)
    ));
    assert!(matches!(
        resolve(Some("gitlab"), None).await,
        Err(ReviewError::AmbiguousPullRequestHost)
    ));
    // host_url まで渡せば決まる
    for host_url in [GITLAB_COM, GITLAB_SELF_HOSTED] {
        let repo = resolve(Some("gitlab"), Some(host_url))
            .await
            .expect("resolved");
        assert_eq!(
            (repo.host.as_str(), repo.host_url.as_str()),
            ("gitlab", host_url)
        );
        assert_eq!(repo.owner, "group/sub");
    }
    // 同じ名前の GitHub のラウンドは混ざらない（host が違えば候補に入らない）
    assert!(matches!(
        resolve(Some("github"), None).await,
        Ok(repo) if repo.host == "github"
    ));

    // 現在の連携先が self-hosted の GitLab なら、host を省いた読みはそれに決まる
    insert_gitlab_integration(
        &app.state.db,
        project.project_id,
        GITLAB_SELF_HOSTED,
        "group/sub",
        "app",
        5,
        owner.id,
    )
    .await;
    let repo = resolve(None, None).await.expect("current integration");
    assert_eq!(repo.host_url, GITLAB_SELF_HOSTED);
}

/// 署名は本文だけにかかるので、配信 ID とイベント名のヘッダーは署名が合っていても検査する
#[tokio::test]
async fn github_webhook_checks_the_delivery_id_and_event_headers() {
    let app = TestApp::new_with_github().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let installation_id = unique_installation_id();
    insert_integration(&app, tp.project_id, installation_id, owner.id).await;
    let body = serde_json::to_vec(&payload("issues", installation_id, REPO_OWNER, REPO_NAME))
        .expect("serialize body");
    let post = |event: String, delivery: Vec<u8>, signature: String| {
        app.client()
            .post(format!("{}/v1/github/webhook", app.base_url()))
            .header("content-type", "application/json")
            .header("X-GitHub-Event", event)
            .header("X-GitHub-Delivery", delivery)
            .header("X-Hub-Signature-256", signature)
            .body(body.clone())
            .send()
    };
    let unique = || Uuid::new_v4().simple().to_string();
    let issues = || "issues".to_owned();

    for bad in [
        unique().repeat(4) + "a",
        String::new(),
        // 繰り返しだと圧縮されて索引の行の上限（約 2.7 KB）を超えないので、乱数を並べる
        (0..94).map(|_| unique()).collect(),
        "配信".to_owned(),
    ] {
        let bad = bad.into_bytes();
        let res = post(issues(), bad.clone(), sign(&body))
            .await
            .expect("post");
        assert_eq!(res.status(), 400, "{} バイト", bad.len());
        // 署名を先に見る
        let res = post(issues(), bad.clone(), format!("sha256={}", "0".repeat(64)))
            .await
            .expect("post");
        assert_eq!(res.status(), 403, "{} バイト", bad.len());
        let rows = forge_webhook_deliveries::Entity::find()
            .filter(
                forge_webhook_deliveries::Column::DeliveryId
                    .eq(String::from_utf8(bad).expect("utf8")),
            )
            .count(&app.state.db)
            .await
            .expect("count deliveries");
        assert_eq!(rows, 0);
    }
    assert!(queued_jobs(&app, tp.project_id).await.is_empty());

    // 対照: 上限ちょうどの配信 ID は積む。長すぎるイベント名は unknown として積む
    let longest = unique().repeat(4).into_bytes();
    let res = post(issues(), longest, sign(&body)).await.expect("post");
    assert_eq!(res.status(), 200);
    let res = post("e".repeat(65), unique().into_bytes(), sign(&body))
        .await
        .expect("post");
    assert_eq!(res.status(), 200);
    let events: Vec<String> = queued_jobs(&app, tp.project_id)
        .await
        .into_iter()
        .map(|job| job.event)
        .collect();
    assert_eq!(events, ["issues", "unknown"]);
}
