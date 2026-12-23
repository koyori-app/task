//! 匿名読み取りの固定窓レート制限（TASK-346、60 秒に 60 要求）と OpenAPI の公開宣言。

use crate::common::{TestApp, TestTenantProject, TestUser, random_test_ip};
use axum::http::StatusCode;
use entity::{projects, scopes::Scope, tenants};
use sea_orm::EntityTrait;
use serde_json::{Value, json};

struct Fixture {
    owner: TestUser,
    tp: TestTenantProject,
    display_id: String,
    project_key: String,
}

async fn setup(app: &mut TestApp) -> Fixture {
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    app.reset_session_client();
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    assert_eq!(
        app.put_json_with_session(
            &format!("/v1/tenants/{}/public-projects", tp.tenant_id),
            json!({ "allow_public_projects": true })
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        app.put_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/public-access",
                tp.tenant_id, tp.project_id
            ),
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
        tp,
        display_id: tenant.display_id,
        project_key: project.key,
    }
}

fn base(fx: &Fixture) -> String {
    format!(
        "/v1/tenants/{}/projects/{}",
        fx.tp.tenant_id, fx.tp.project_id
    )
}

async fn get_with_ip(
    client: &reqwest::Client,
    base_url: &str,
    path: &str,
    ip: &str,
) -> reqwest::Response {
    client
        .get(format!("{base_url}{path}"))
        .header("x-forwarded-for", ip)
        .send()
        .await
        .expect("request")
}

#[tokio::test]
async fn anonymous_limit_is_sixty_per_ip_and_shared_across_public_endpoints() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client");
    let path = base(&fx);
    let ip = random_test_ip();

    for index in 0..60 {
        let res = get_with_ip(&client, app.base_url(), &path, &ip).await;
        assert_eq!(res.status(), StatusCode::OK, "{index} 回目");
        assert_eq!(
            res.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
    }
    let over = get_with_ip(&client, app.base_url(), &path, &ip).await;
    assert_eq!(over.status(), StatusCode::TOO_MANY_REQUESTS);
    let retry_after: u64 = over
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .expect("retry-after")
        .parse()
        .expect("seconds");
    assert!((1..=60).contains(&retry_after), "retry-after={retry_after}");
    assert_eq!(
        over.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let body: Value = over.json().await.expect("429 body");
    assert_eq!(body["message"], "too-many-requests");

    // 別の公開 API でも同じ IP の枠を共有する。
    let lookup = format!("/v1/public/{}/projects/{}", fx.display_id, fx.project_key);
    assert_eq!(
        get_with_ip(&client, app.base_url(), &lookup, &ip)
            .await
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );

    // 別 IP は独立している。
    let other = random_test_ip();
    assert_eq!(
        get_with_ip(&client, app.base_url(), &path, &other)
            .await
            .status(),
        StatusCode::OK
    );

    // 偽装した左側の値では枠をずらせない（右端の 1 段だけを信頼する）。
    let spoofed = format!("{other}, {ip}");
    assert_eq!(
        get_with_ip(&client, app.base_url(), &path, &spoofed)
            .await
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );

    // 認証済みの要求は匿名の枠を使わず、上限にも当たらない。
    let pat = app
        .insert_pat(fx.owner.id, fx.tp.tenant_id, vec![Scope::ReadApi], None)
        .await;
    for _ in 0..65 {
        let res = client
            .get(format!("{}{path}", app.base_url()))
            .header("authorization", format!("Bearer {pat}"))
            .header("x-forwarded-for", &ip)
            .send()
            .await
            .expect("auth request");
        assert_eq!(res.status(), StatusCode::OK);
    }

    // 窓の期限が切れると再び通る（専用キーの TTL を縮めて確かめる）。
    let key = format!("public:read_rl:{ip}");
    let mut conn = app.state.redis_client.conn.acquire().await.expect("redis");
    let ttl: i64 = redis::cmd("TTL")
        .arg(&key)
        .query_async(&mut conn)
        .await
        .expect("ttl");
    assert!((1..=60).contains(&ttl), "ttl={ttl}");
    let _: i64 = redis::cmd("PEXPIRE")
        .arg(&key)
        .arg(50)
        .query_async(&mut conn)
        .await
        .expect("pexpire");
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
    assert_eq!(
        get_with_ip(&client, app.base_url(), &path, &ip)
            .await
            .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn missing_public_lookup_targets_still_count_against_the_anonymous_limit() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client");
    let ip = random_test_ip();

    // 存在しない display_id と、形式の不正なタスク参照も 1 要求として数える。
    for index in 0..30 {
        let path = format!("/v1/public/missing-{index}/projects/NOPE");
        let res = get_with_ip(&client, app.base_url(), &path, &ip).await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "lookup {index}");
    }
    for index in 0..30 {
        let path = format!("/v1/public/{}/tasks/not-a-ref", fx.display_id);
        let res = get_with_ip(&client, app.base_url(), &path, &ip).await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "task ref {index}");
    }
    let over = get_with_ip(
        &client,
        app.base_url(),
        &format!("/v1/public/{}/projects/{}", fx.display_id, fx.project_key),
        &ip,
    )
    .await;
    assert_eq!(over.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        over.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
}

#[tokio::test]
async fn concurrent_requests_stop_exactly_at_the_limit() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let client = reqwest::Client::new();
    let path = base(&fx);
    let ip = random_test_ip();
    let base_url = app.base_url().to_string();

    let mut set = tokio::task::JoinSet::new();
    for _ in 0..70 {
        let client = client.clone();
        let base_url = base_url.clone();
        let path = path.clone();
        let ip = ip.clone();
        set.spawn(async move {
            client
                .get(format!("{base_url}{path}"))
                .header("x-forwarded-for", ip)
                .send()
                .await
                .expect("request")
                .status()
        });
    }
    let mut ok = 0;
    let mut limited = 0;
    while let Some(status) = set.join_next().await {
        match status.expect("join") {
            StatusCode::OK => ok += 1,
            StatusCode::TOO_MANY_REQUESTS => limited += 1,
            other => panic!("unexpected status: {other}"),
        }
    }
    assert_eq!(ok, 60);
    assert_eq!(limited, 10);
}

#[test]
fn openapi_declares_anonymous_security_only_for_public_reads() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../frontend/openapi.json");
    let doc: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read openapi.json"))
            .expect("parse openapi.json");
    let paths = doc["paths"].as_object().expect("paths");

    let public_task = &paths["/v1/public/{display_id}/tasks/{task_ref}"]["get"];
    assert_eq!(public_task["operationId"], "get_public_task");
    let security = public_task["security"].as_array().expect("security");
    assert!(
        security
            .iter()
            .any(|s| s.as_object().is_some_and(|m| m.is_empty())),
        "匿名の空要件がある"
    );
    assert!(security.iter().any(|s| s["bearerAuth"].is_array()));
    assert!(public_task["responses"]["429"].is_object());
    let headers = public_task["responses"]["429"]["headers"]
        .as_object()
        .expect("429 headers");
    assert!(headers.contains_key("Retry-After"));

    // 公開対象でない GET には匿名の要件を付けない。
    let mut checked = 0;
    for (route, item) in paths {
        for (method, op) in item.as_object().expect("path item") {
            if method != "get" {
                continue;
            }
            let id = op["operationId"].as_str().unwrap_or("");
            if id == "list_assignable_users" || id == "list_project_members" {
                let has_empty = op["security"].as_array().is_some_and(|s| {
                    s.iter()
                        .any(|v| v.as_object().is_some_and(|m| m.is_empty()))
                });
                assert!(!has_empty, "{route} {id} は公開しない");
                checked += 1;
            }
        }
    }
    assert_eq!(checked, 2, "非公開の GET を確認した");
}
