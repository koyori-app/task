use std::sync::Arc;
use std::time::Duration;

use crate::common::TestApp;
use axum::http::StatusCode;
use entity::scopes::Scope;
use entity::{webhook_deliveries, webhooks};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, TransactionTrait, prelude::Uuid, sea_query::LockType,
};
use tokio::sync::Notify;
use wiremock::matchers::{header, method};
use wiremock::{Mock, MockServer, ResponseTemplate};

// 外部向け Webhook（TASK-227）の統合テスト。仕様は docs/dev/features/tasks/10.webhooks.md。

const SECRET: &str = "0123456789abcdef-secret";

struct Fixture {
    app: TestApp,
    tenant_id: Uuid,
    project_id: Uuid,
    status_id: String,
    owner: crate::common::TestUser,
    member: crate::common::TestUser,
}

impl Fixture {
    fn webhooks_path(&self) -> String {
        format!(
            "/v1/tenants/{}/projects/{}/webhooks",
            self.tenant_id, self.project_id
        )
    }

    async fn login(&mut self, user: &crate::common::TestUser) {
        self.app.reset_session_client();
        self.app
            .login_session_no_content(&user.email, &user.password)
            .await;
    }

    /// いまログインしている利用者として Webhook を作り、ID を返す。
    async fn create_webhook(&self, url: &str, events: &[&str], format: &str) -> Uuid {
        let res = self
            .app
            .post_json_with_session(
                &self.webhooks_path(),
                serde_json::json!({"url": url, "secret": SECRET, "events": events, "format": format}),
            )
            .await;
        assert_eq!(res.status(), StatusCode::CREATED);
        let body: serde_json::Value = res.json().await.expect("json");
        assert_eq!(body["secret"], SECRET, "作成時だけ secret を平文で返す");
        assert_eq!(body["url"], url, "作成者には完全な URL を返す");
        body["id"].as_str().expect("id").parse().expect("uuid")
    }

    async fn create_task(&self, title: &str) {
        let res = self
            .app
            .post_json_with_session(
                &format!(
                    "/v1/tenants/{}/projects/{}/tasks",
                    self.tenant_id, self.project_id
                ),
                serde_json::json!({"title": title, "status_id": self.status_id}),
            )
            .await;
        assert_eq!(res.status(), StatusCode::CREATED);
    }

    async fn deliveries(&self, webhook_id: Uuid) -> Vec<webhook_deliveries::Model> {
        webhook_deliveries::Entity::find()
            .filter(webhook_deliveries::Column::WebhookId.eq(webhook_id))
            .order_by_asc(webhook_deliveries::Column::CreatedAt)
            .all(&self.app.state.db)
            .await
            .expect("load deliveries")
    }

    async fn webhook(&self, id: Uuid) -> webhooks::Model {
        webhooks::Entity::find_by_id(id)
            .one(&self.app.state.db)
            .await
            .expect("load webhook")
            .expect("webhook exists")
    }
}

fn job_state(app: &TestApp) -> job::JobState {
    job::JobState {
        settings: app.state.settings.clone(),
        db: app.state.db.clone(),
        redis_client: app.state.redis_client.clone(),
        smtp_client: app.state.smtp_client.clone(),
        http_client: app.state.http_client.clone(),
        review_summary_storage: app.state.review_summary_storage.clone(),
        github_issue_sync_storage: app.state.github_issue_sync_storage.clone(),
        pg_pool: app.state.pg_pool.clone(),
        oauth_settings: app.state.oauth_settings.clone(),
    }
}

/// オーナー（テナントオーナー）と Member ロールのプロジェクトメンバーがいるプロジェクト。
/// オーナーでログインした状態で返す。
async fn setup() -> Fixture {
    setup_with_loopback(true).await
}

async fn setup_with_loopback(allow: bool) -> Fixture {
    let mut app = TestApp::new_with_webhook_loopback(allow).await;
    let owner = app.insert_user_default().await;
    let member = app.insert_user_default().await;
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    let tp = app.insert_tenant_project(owner.id).await;

    let status_resp = app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/statuses",
                tp.tenant_id, tp.project_id
            ),
            serde_json::json!({"name":"Backlog","color":"#336699","position":0,"is_default":true}),
        )
        .await;
    assert_eq!(status_resp.status(), StatusCode::CREATED);
    let status_id = status_resp.json::<serde_json::Value>().await.expect("json")["id"]
        .as_str()
        .expect("status id")
        .to_string();

    crate::common::ensure_tenant_member_for_project(&app.state.db, tp.project_id, member.id).await;
    let added = app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/members",
                tp.tenant_id, tp.project_id
            ),
            serde_json::json!({"user_id": member.id, "role": "Member"}),
        )
        .await;
    assert_eq!(added.status(), StatusCode::CREATED);

    Fixture {
        app,
        tenant_id: tp.tenant_id,
        project_id: tp.project_id,
        status_id,
        owner,
        member,
    }
}

async fn mock_server(status: u16) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(status))
        .mount(&server)
        .await;
    server
}

/// 変更はプロジェクト Admin / オーナー / 入れるテナント Admin だけ（Member は 403）。一覧の URL は管理者だけに返す。
#[tokio::test]
async fn crud_and_authorization() {
    let mut fx = setup().await;
    let (owner, member) = (fx.owner.clone(), fx.member.clone());
    let url = "https://203.0.113.10/hook?token=json-token";
    let id = fx.create_webhook(url, &["task.created"], "json").await;

    fx.login(&member).await;
    let denied = fx
        .app
        .post_json_with_session(
            &fx.webhooks_path(),
            serde_json::json!({"url": "https://203.0.113.10/x", "secret": SECRET, "events": ["task.created"]}),
        )
        .await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN, "Member は作れない");
    let denied = fx
        .app
        .delete_with_session(&format!("{}/{id}", fx.webhooks_path()))
        .await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN, "Member は消せない");

    let listed = fx.app.get_with_session(&fx.webhooks_path()).await;
    assert_eq!(listed.status(), StatusCode::OK, "Member も一覧は読める");
    let listed: serde_json::Value = listed.json().await.expect("json");
    assert_eq!(listed.as_array().expect("array").len(), 1);
    assert!(
        listed[0].get("secret").is_none(),
        "一覧に secret を出さない"
    );
    assert!(listed[0].get("secret_enc").is_none());
    assert_eq!(listed[0]["url"], "[redacted]");
    assert!(!listed.to_string().contains("json-token"));

    fx.login(&owner).await;
    let listed = fx.app.get_with_session(&fx.webhooks_path()).await;
    assert_eq!(listed.status(), StatusCode::OK);
    let listed: serde_json::Value = listed.json().await.expect("json");
    assert_eq!(listed[0]["url"], url, "管理者は一覧で送信先を識別できる");
    assert!(listed[0].get("secret").is_none());
    let read_only = fx
        .app
        .insert_pat(owner.id, fx.tenant_id, vec![Scope::ReadProject], None)
        .await;
    let listed = fx
        .app
        .get_with_bearer(&fx.webhooks_path(), &read_only)
        .await;
    assert_eq!(listed.status(), StatusCode::OK);
    let listed: serde_json::Value = listed.json().await.expect("json");
    assert_eq!(
        listed[0]["url"], "[redacted]",
        "管理者本人でも読み取り専用 PAT には伏せる"
    );
    let admin = fx
        .app
        .insert_pat(owner.id, fx.tenant_id, vec![Scope::WriteProject], None)
        .await;
    let listed = fx.app.get_with_bearer(&fx.webhooks_path(), &admin).await;
    assert_eq!(listed.status(), StatusCode::OK);
    let listed: serde_json::Value = listed.json().await.expect("json");
    assert_eq!(listed[0]["url"], url);

    let updated = fx
        .app
        .put_json_with_session(
            &format!("{}/{id}", fx.webhooks_path()),
            serde_json::json!({"events": ["task.created", "comment.created"], "format": "discord"}),
        )
        .await;
    assert_eq!(updated.status(), StatusCode::OK);
    let updated: serde_json::Value = updated.json().await.expect("json");
    assert_eq!(
        updated["events"],
        serde_json::json!(["task.created", "comment.created"])
    );
    assert_eq!(updated["format"], "discord");
    assert_eq!(updated["url"], url, "管理者の更新応答は完全な URL を返す");

    let bad_event = fx
        .app
        .put_json_with_session(
            &format!("{}/{id}", fx.webhooks_path()),
            serde_json::json!({"events": ["task.updated"]}),
        )
        .await;
    assert_eq!(
        bad_event.status(),
        StatusCode::BAD_REQUEST,
        "未実装のイベントは 400"
    );

    let deleted = fx
        .app
        .delete_with_session(&format!("{}/{id}", fx.webhooks_path()))
        .await;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    assert!(
        webhooks::Entity::find_by_id(id)
            .one(&fx.app.state.db)
            .await
            .expect("load")
            .is_none()
    );
}

#[tokio::test]
async fn discord_url_is_only_returned_to_admins() {
    let mut fx = setup().await;
    let (owner, member) = (fx.owner.clone(), fx.member.clone());
    let url = "https://203.0.113.10/api/webhooks/123/discord-token?secret=token";
    let id = fx.create_webhook(url, &["task.created"], "discord").await;

    fx.login(&member).await;
    let listed = fx.app.get_with_session(&fx.webhooks_path()).await;
    assert_eq!(listed.status(), StatusCode::OK);
    let listed: serde_json::Value = listed.json().await.expect("json");
    assert_eq!(listed[0]["url"], "[redacted]");
    assert!(!listed.to_string().contains("discord-token"));
    let member_admin_scope = fx
        .app
        .insert_pat(member.id, fx.tenant_id, vec![Scope::WriteProject], None)
        .await;
    let listed = fx
        .app
        .get_with_bearer(&fx.webhooks_path(), &member_admin_scope)
        .await;
    assert_eq!(listed.status(), StatusCode::OK);
    let listed: serde_json::Value = listed.json().await.expect("json");
    assert_eq!(
        listed[0]["url"], "[redacted]",
        "スコープだけでは完全な URL を見せない"
    );
    let denied = fx
        .app
        .put_json_with_session(
            &format!("{}/{id}", fx.webhooks_path()),
            serde_json::json!({}),
        )
        .await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    fx.login(&owner).await;
    let listed = fx.app.get_with_session(&fx.webhooks_path()).await;
    assert_eq!(listed.status(), StatusCode::OK);
    let listed: serde_json::Value = listed.json().await.expect("json");
    assert_eq!(listed[0]["url"], url);
    let updated = fx
        .app
        .put_json_with_session(
            &format!("{}/{id}", fx.webhooks_path()),
            serde_json::json!({}),
        )
        .await;
    assert_eq!(updated.status(), StatusCode::OK);
    assert_eq!(
        updated.json::<serde_json::Value>().await.expect("json")["url"],
        url
    );
    assert_eq!(fx.webhook(id).await.url, url, "保存する送信先は伏せない");
}

#[tokio::test(flavor = "multi_thread")]
async fn loopback_is_rejected_on_create_update_and_delivery_by_default() {
    let fx = setup_with_loopback(false).await;
    let id = fx
        .create_webhook("https://203.0.113.10/hook", &["task.created"], "json")
        .await;
    for url in [
        "http://127.0.0.1/hook",
        "https://127.0.0.2/hook",
        "https://127.1/hook",
        "https://2130706433/hook",
        "http://localhost/hook",
        "https://localhost./hook",
        "https://[::1]/hook",
        "https://[::ffff:127.0.0.1]/hook",
    ] {
        let created = fx
            .app
            .post_json_with_session(
                &fx.webhooks_path(),
                serde_json::json!({"url": url, "secret": SECRET, "events": ["task.created"]}),
            )
            .await;
        assert_eq!(created.status(), StatusCode::BAD_REQUEST, "create: {url}");
        let updated = fx
            .app
            .put_json_with_session(
                &format!("{}/{id}", fx.webhooks_path()),
                serde_json::json!({"url": url}),
            )
            .await;
        assert_eq!(updated.status(), StatusCode::BAD_REQUEST, "update: {url}");
    }

    // 以前の設定で保存した loopback の送信先も、送信直前に拒否する。
    let server = mock_server(200).await;
    let mut active: webhooks::ActiveModel = fx.webhook(id).await.into();
    active.url = Set(server.uri());
    active
        .update(&fx.app.state.db)
        .await
        .expect("store old destination");
    fx.create_task("送信しないタスク").await;
    assert_eq!(
        job::webhook_delivery::send_pending_for_project(&job_state(&fx.app), fx.project_id)
            .await
            .expect("sweep"),
        0
    );
    assert!(
        server
            .received_requests()
            .await
            .expect("requests")
            .is_empty()
    );
    let deliveries = fx.deliveries(id).await;
    assert_eq!(deliveries[0].attempt, 1);
    assert!(
        deliveries[0]
            .last_error
            .as_deref()
            .expect("error")
            .contains("loopback")
    );
}

#[tokio::test]
async fn delivery_connection_errors_do_not_expose_discord_urls() {
    let fx = setup().await;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    drop(listener);
    let url = format!("http://{address}/api/webhooks/123/discord-token");
    let id = fx.create_webhook(&url, &["task.created"], "discord").await;
    fx.create_task("接続に失敗するタスク").await;
    assert_eq!(
        job::webhook_delivery::send_pending_for_project(&job_state(&fx.app), fx.project_id)
            .await
            .expect("sweep"),
        0
    );
    let deliveries = fx.deliveries(id).await;
    let error = deliveries[0].last_error.as_deref().expect("error");
    assert!(error.starts_with("send:"), "{error}");
    assert!(!error.contains("discord-token"), "{error}");
    assert!(!error.contains(&url), "{error}");
}

/// private / http の送信先と、短い secret は 400。
#[tokio::test]
async fn rejects_unsafe_url_and_short_secret() {
    let fx = setup().await;
    for url in [
        "https://10.0.0.5/hook",
        "https://169.254.169.254/",
        "http://203.0.113.10/hook",
    ] {
        let res = fx
            .app
            .post_json_with_session(
                &fx.webhooks_path(),
                serde_json::json!({"url": url, "secret": SECRET, "events": ["task.created"]}),
            )
            .await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{url} は拒否する");
    }
    let res = fx
        .app
        .post_json_with_session(
            &fx.webhooks_path(),
            serde_json::json!({"url": "https://203.0.113.10/hook", "secret": "short", "events": ["task.created"]}),
        )
        .await;
    assert_eq!(
        res.status(),
        StatusCode::BAD_REQUEST,
        "短い secret は拒否する"
    );
}

/// 値の外の `format` は本文の読み取りで 400 になり、行を作らない・変えない。
/// 省くと `json`。権限の無い利用者の正しい要求は 403 のまま。
#[tokio::test]
async fn format_outside_the_set_is_rejected_before_writing() {
    let mut fx = setup().await;
    let (owner, member) = (fx.owner.clone(), fx.member.clone());
    let url = "https://203.0.113.10/hook";
    let count = |fx: &Fixture| {
        let db = fx.app.state.db.clone();
        let project_id = fx.project_id;
        async move {
            webhooks::Entity::find()
                .filter(webhooks::Column::ProjectId.eq(project_id))
                .all(&db)
                .await
                .expect("load webhooks")
                .len()
        }
    };

    let res = fx
        .app
        .post_json_with_session(
            &fx.webhooks_path(),
            serde_json::json!({"url": url, "secret": SECRET, "events": ["task.created"], "format": "xml"}),
        )
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(count(&fx).await, 0, "拒否した作成は行を作らない");

    // 対照: discord と、省いたときの json
    let discord = fx.create_webhook(url, &["task.created"], "discord").await;
    let res = fx
        .app
        .post_json_with_session(
            &fx.webhooks_path(),
            serde_json::json!({"url": url, "secret": SECRET, "events": ["task.created"]}),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let omitted: serde_json::Value = res.json().await.expect("json");
    assert_eq!(omitted["format"], "json");

    let res = fx
        .app
        .put_json_with_session(
            &format!("{}/{discord}", fx.webhooks_path()),
            serde_json::json!({"format": "xml"}),
        )
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        fx.webhook(discord).await.format,
        webhooks::WebhookFormat::Discord,
        "拒否した更新は行を変えない"
    );
    let res = fx
        .app
        .put_json_with_session(
            &format!("{}/{discord}", fx.webhooks_path()),
            serde_json::json!({"format": "json"}),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let updated: serde_json::Value = res.json().await.expect("json");
    assert_eq!(updated["format"], "json");

    // 400 が権限の検査を置き換えていない
    fx.login(&member).await;
    let res = fx
        .app
        .post_json_with_session(
            &fx.webhooks_path(),
            serde_json::json!({"url": url, "secret": SECRET, "events": ["task.created"], "format": "discord"}),
        )
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    fx.login(&owner).await;
    assert_eq!(count(&fx).await, 2);
}

/// 他プロジェクトの Webhook ID は 404（存在を漏らさない）。
#[tokio::test]
async fn other_project_webhook_is_not_found() {
    let fx = setup().await;
    let id = fx
        .create_webhook("https://203.0.113.10/hook", &["task.created"], "json")
        .await;
    let other = crate::common::insert_extra_project(&fx.app, fx.tenant_id).await;
    let other_path = format!("/v1/tenants/{}/projects/{other}/webhooks", fx.tenant_id);

    let res = fx
        .app
        .put_json_with_session(
            &format!("{other_path}/{id}"),
            serde_json::json!({"is_active": false}),
        )
        .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let res = fx
        .app
        .get_with_session(&format!("{other_path}/{id}/deliveries"))
        .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let res = fx
        .app
        .delete_with_session(&format!("{other_path}/{id}"))
        .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert!(fx.webhook(id).await.is_active, "対象外の口からは変わらない");
}

/// レビューの起票で、購読している Webhook に配信が 1 行積まれる（購読していないものには積まない）。
#[tokio::test]
async fn review_round_enqueues_one_delivery() {
    let fx = setup().await;
    let subscribed = fx
        .create_webhook(
            "https://203.0.113.10/review",
            &["review.round_created"],
            "json",
        )
        .await;
    let unsubscribed = fx
        .create_webhook("https://203.0.113.10/task", &["task.created"], "json")
        .await;

    let res = fx
        .app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/reviews",
                fx.tenant_id, fx.project_id
            ),
            serde_json::json!({
                "pr_number": 618,
                "head_sha": "60cdd7795f94fa4e4148ce996c2efb4c363e3f5e",
                "summary": "総評",
                "findings": [{"severity": "high", "title": "指摘", "body": "根拠"}],
            }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);

    let deliveries = fx.deliveries(subscribed).await;
    assert_eq!(deliveries.len(), 1);
    let delivery = &deliveries[0];
    assert_eq!(delivery.event, "review.round_created");
    assert_eq!(delivery.attempt, 0);
    assert!(delivery.next_attempt_at.is_some(), "送信待ちで積む");
    assert_eq!(delivery.payload["event"], "review.round_created");
    assert_eq!(delivery.payload["pr_number"], 618);
    assert_eq!(delivery.payload["counts"]["high"], 1);
    assert_eq!(
        delivery.payload["actor"]["id"],
        fx.owner.id.to_string(),
        "actor は id つきの object"
    );
    assert!(delivery.payload["project"]["key"].is_string());
    assert!(fx.deliveries(unsubscribed).await.is_empty());
}

/// 2xx で配信済みになり、旧い署名は本文に、V2 の署名は配信 ID・送信時刻・本文にかかる。
#[tokio::test]
async fn delivers_json_with_signature() {
    let fx = setup().await;
    let server = mock_server(200).await;
    let id = fx
        .create_webhook(&server.uri(), &["task.created"], "json")
        .await;
    fx.create_task("署名を確かめる").await;

    job::webhook_delivery::send_pending_for_project(&job_state(&fx.app), fx.project_id)
        .await
        .expect("sweep");

    let delivery = fx.deliveries(id).await.remove(0);
    assert_eq!(delivery.status_code, Some(200));
    assert_eq!(delivery.attempt, 1);
    assert!(delivery.delivered_at.is_some());
    assert!(
        delivery.next_attempt_at.is_none(),
        "済んだら待ち行列から外れる"
    );

    let requests = server.received_requests().await.expect("recorded");
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    let header = |name: &str| {
        request
            .headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string()
    };
    assert_eq!(
        header("x-task-signature"),
        service::webhooks::sign(SECRET, &request.body)
    );
    assert!(header("x-task-signature").starts_with("sha256="));
    let timestamp: i64 = header("x-task-timestamp").parse().expect("UNIX 秒");
    assert!((chrono::Utc::now().timestamp() - timestamp).abs() <= 60);
    assert_eq!(
        header("x-task-signature-v2"),
        service::webhooks::sign_delivery(
            SECRET,
            &delivery.id.to_string(),
            timestamp,
            &request.body
        )
    );
    assert_eq!(header("x-task-event"), "task.created");
    assert_eq!(header("x-task-delivery"), delivery.id.to_string());
    let body: serde_json::Value = serde_json::from_slice(&request.body).expect("json body");
    assert_eq!(body["task"]["title"], "署名を確かめる");
    assert_eq!(body["project_id"], fx.project_id.to_string());
}

/// 5xx は attempt を進め、30 秒後に再試行する。
#[tokio::test]
async fn failure_schedules_retry_with_backoff() {
    let fx = setup().await;
    let server = mock_server(500).await;
    let id = fx
        .create_webhook(&server.uri(), &["task.created"], "json")
        .await;
    fx.create_task("失敗する").await;

    let before = chrono::Utc::now();
    job::webhook_delivery::send_pending_for_project(&job_state(&fx.app), fx.project_id)
        .await
        .expect("sweep");

    let delivery = fx.deliveries(id).await.remove(0);
    assert_eq!(delivery.status_code, Some(500));
    assert_eq!(delivery.attempt, 1);
    assert!(delivery.delivered_at.is_none());
    assert!(delivery.last_error.is_some());
    let next = delivery.next_attempt_at.expect("再試行が予定される");
    let wait = next.with_timezone(&chrono::Utc) - before;
    assert!(
        wait >= chrono::Duration::seconds(29) && wait <= chrono::Duration::seconds(40),
        "次の試行は約 30 秒後: {wait}"
    );
    assert_eq!(
        fx.webhook(id).await.failure_streak,
        0,
        "打ち止めまでは数えない"
    );
}

/// 5 回失敗した配信が 5 本続くと Webhook が止まり、以降の配信は積まれない。
#[tokio::test]
async fn five_exhausted_deliveries_deactivate_webhook() {
    let fx = setup().await;
    let server = mock_server(500).await;
    let id = fx
        .create_webhook(&server.uri(), &["task.created"], "json")
        .await;
    for n in 0..5 {
        fx.create_task(&format!("失敗 {n}")).await;
    }

    let state = job_state(&fx.app);
    for _ in 0..5 {
        // バックオフを待たずに次の試行へ進める
        for delivery in fx.deliveries(id).await {
            if delivery.next_attempt_at.is_some() {
                let mut active: webhook_deliveries::ActiveModel = delivery.into();
                active.next_attempt_at = Set(Some(chrono::Utc::now().into()));
                active.update(&fx.app.state.db).await.expect("advance");
            }
        }
        job::webhook_delivery::send_pending_for_project(&state, fx.project_id)
            .await
            .expect("sweep");
    }

    for delivery in fx.deliveries(id).await {
        assert_eq!(delivery.attempt, 5);
        assert!(delivery.next_attempt_at.is_none(), "5 回で打ち止め");
    }
    let webhook = fx.webhook(id).await;
    assert_eq!(webhook.failure_streak, 5);
    assert!(!webhook.is_active, "5 連続の打ち止めで止まる");
    assert_eq!(
        server.received_requests().await.expect("recorded").len(),
        25
    );

    fx.create_task("止まった後").await;
    assert_eq!(
        fx.deliveries(id).await.len(),
        5,
        "止まった Webhook には積まない"
    );

    // 有効に戻すと数え直す
    let res = fx
        .app
        .put_json_with_session(
            &format!("{}/{id}", fx.webhooks_path()),
            serde_json::json!({"is_active": true}),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let webhook = fx.webhook(id).await;
    assert!(webhook.is_active);
    assert_eq!(webhook.failure_streak, 0);
}

#[tokio::test]
async fn concurrent_success_and_fifth_failure_keep_webhook_active() {
    let fx = setup().await;
    let server = MockServer::start().await;
    let id = fx
        .create_webhook(&server.uri(), &["task.created"], "json")
        .await;
    fx.create_task("成功").await;
    fx.create_task("失敗").await;
    let deliveries = fx.deliveries(id).await;
    let (success, failure) = (&deliveries[0], &deliveries[1]);
    for (delivery, offset) in [(success, 2), (failure, 1)] {
        let mut active: webhook_deliveries::ActiveModel = delivery.clone().into();
        active.next_attempt_at = Set(Some(
            (chrono::Utc::now() - chrono::Duration::seconds(offset)).into(),
        ));
        if delivery.id == failure.id {
            active.attempt = Set(4);
        }
        active
            .update(&fx.app.state.db)
            .await
            .expect("prepare delivery");
    }
    let mut active: webhooks::ActiveModel = fx.webhook(id).await.into();
    active.failure_streak = Set(4);
    active
        .update(&fx.app.state.db)
        .await
        .expect("prepare streak");

    let ready = Arc::new(Notify::new());
    let signal = ready.clone();
    Mock::given(method("POST"))
        .and(header("x-task-delivery", success.id.to_string()))
        .respond_with(move |_: &wiremock::Request| {
            signal.notify_one();
            ResponseTemplate::new(200).set_delay(Duration::from_millis(500))
        })
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(header("x-task-delivery", failure.id.to_string()))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;

    let project_id = fx.project_id;
    let first_state = job_state(&fx.app);
    let first = tokio::spawn(async move {
        job::webhook_delivery::send_pending_for_project(&first_state, project_id).await
    });
    tokio::time::timeout(Duration::from_secs(5), ready.notified())
        .await
        .expect("first delivery started");
    let second_state = job_state(&fx.app);
    let second = tokio::spawn(async move {
        job::webhook_delivery::send_pending_for_project(&second_state, project_id).await
    });
    first.await.expect("first worker").expect("first sweep");
    second.await.expect("second worker").expect("second sweep");

    let rows = fx.deliveries(id).await;
    assert!(
        rows.iter()
            .find(|row| row.id == success.id)
            .unwrap()
            .delivered_at
            .is_some()
    );
    assert_eq!(
        rows.iter()
            .find(|row| row.id == failure.id)
            .unwrap()
            .attempt,
        5
    );
    let webhook = fx.webhook(id).await;
    assert!(webhook.is_active, "成功後の 1 回の打ち止めでは停止しない");
    assert_eq!(webhook.failure_streak, 1);
}

#[tokio::test]
async fn webhook_delete_releases_pending_delivery_without_deadlock() {
    let fx = setup().await;
    let id = fx
        .create_webhook("https://203.0.113.10/hook", &["task.created"], "json")
        .await;
    fx.create_task("削除中の配信").await;

    let txn = fx.app.state.db.begin().await.expect("begin delete");
    webhooks::Entity::find_by_id(id)
        .lock(LockType::Update)
        .one(&txn)
        .await
        .expect("lock webhook")
        .expect("webhook exists");
    // DELETE が親行を掴んだ後、ワーカーが子行を拾う順を再現する。
    tokio::time::timeout(
        Duration::from_secs(5),
        job::webhook_delivery::send_pending_for_project(&job_state(&fx.app), fx.project_id),
    )
    .await
    .expect("worker must skip locked webhook")
    .expect("sweep");
    assert_eq!(fx.deliveries(id).await[0].attempt, 0);

    webhooks::Entity::delete_by_id(id)
        .exec(&txn)
        .await
        .expect("delete webhook and pending delivery");
    txn.commit().await.expect("commit delete");
    assert!(fx.deliveries(id).await.is_empty());
}

#[tokio::test]
async fn purge_keeps_old_pending_deliveries() {
    let fx = setup().await;
    let id = fx
        .create_webhook("https://203.0.113.10/hook", &["task.created"], "json")
        .await;
    for n in 0..3 {
        fx.create_task(&format!("古い配信 {n}")).await;
    }
    let rows = fx.deliveries(id).await;
    let old = chrono::Utc::now() - chrono::Duration::days(91);
    for (index, row) in rows.iter().enumerate() {
        let mut active: webhook_deliveries::ActiveModel = row.clone().into();
        active.created_at = Set(old.into());
        active.next_attempt_at = Set(match index {
            0 => Some(old.into()),
            1 => Some((chrono::Utc::now() + chrono::Duration::days(1)).into()),
            _ => None,
        });
        active.update(&fx.app.state.db).await.expect("age delivery");
    }
    // 1 回の掃き出し上限 50 件を越えて送信待ちが残った場合を再現する。
    for _ in 0..49 {
        let mut active: webhook_deliveries::ActiveModel = rows[2].clone().into();
        active.id = Set(Uuid::new_v4());
        active.created_at = Set(old.into());
        active.next_attempt_at = Set(None);
        active
            .insert(&fx.app.state.db)
            .await
            .expect("add old history");
    }

    assert_eq!(
        job::webhook_delivery::purge_old(&job_state(&fx.app))
            .await
            .expect("purge"),
        50
    );
    let remaining = fx.deliveries(id).await;
    assert_eq!(remaining.len(), 2);
    assert!(remaining.iter().all(|row| row.next_attempt_at.is_some()));
}

/// discord 形式は content / embeds を送り、署名ヘッダを付けない。
#[tokio::test]
async fn discord_format_sends_content_and_embeds_without_signature() {
    let fx = setup().await;
    let server = mock_server(204).await;
    let id = fx
        .create_webhook(&server.uri(), &["task.created"], "discord")
        .await;
    fx.create_task("Discord に流す").await;

    job::webhook_delivery::send_pending_for_project(&job_state(&fx.app), fx.project_id)
        .await
        .expect("sweep");

    assert_eq!(fx.deliveries(id).await[0].status_code, Some(204));
    let requests = server.received_requests().await.expect("recorded");
    assert_eq!(requests.len(), 1);
    for name in [
        "x-task-signature",
        "x-task-signature-v2",
        "x-task-timestamp",
    ] {
        assert!(requests[0].headers.get(name).is_none(), "{name}");
    }
    let body: serde_json::Value = serde_json::from_slice(&requests[0].body).expect("json body");
    assert!(
        body["content"]
            .as_str()
            .expect("content")
            .contains("Discord に流す")
    );
    assert_eq!(body["embeds"][0]["title"], "タスクの作成");
    assert_eq!(body["embeds"][0]["color"], 0x2ecc71);
}

/// 再送は同じ payload で新しい配信を作り、元の行は変えない。Member は履歴も再送も読めない。
#[tokio::test]
async fn redeliver_creates_new_delivery() {
    let mut fx = setup().await;
    let (owner, member) = (fx.owner.clone(), fx.member.clone());
    let server = mock_server(200).await;
    let id = fx
        .create_webhook(&server.uri(), &["task.created"], "json")
        .await;
    fx.create_task("再送する").await;
    job::webhook_delivery::send_pending_for_project(&job_state(&fx.app), fx.project_id)
        .await
        .expect("sweep");
    let original = fx.deliveries(id).await.remove(0);
    let redeliver_path = format!(
        "{}/{id}/deliveries/{}/redeliver",
        fx.webhooks_path(),
        original.id
    );

    fx.login(&member).await;
    let denied = fx
        .app
        .post_json_with_session(&redeliver_path, serde_json::json!({}))
        .await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let history = fx
        .app
        .get_with_session(&format!("{}/{id}/deliveries", fx.webhooks_path()))
        .await;
    assert_eq!(history.status(), StatusCode::FORBIDDEN);

    let read_only = fx
        .app
        .insert_pat(owner.id, fx.tenant_id, vec![Scope::ReadProject], None)
        .await;
    let history_path = format!("{}/{id}/deliveries", fx.webhooks_path());
    assert_eq!(
        fx.app
            .get_with_bearer(&history_path, &read_only)
            .await
            .status(),
        StatusCode::FORBIDDEN,
        "read:project だけの PAT は payload を読めない"
    );
    let admin = fx
        .app
        .insert_pat(owner.id, fx.tenant_id, vec![Scope::WriteProject], None)
        .await;
    assert_eq!(
        fx.app.get_with_bearer(&history_path, &admin).await.status(),
        StatusCode::OK,
        "管理者の PAT は履歴を読める"
    );

    fx.login(&owner).await;
    let res = fx
        .app
        .post_json_with_session(&redeliver_path, serde_json::json!({}))
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let created: serde_json::Value = res.json().await.expect("json");
    assert_ne!(created["id"], original.id.to_string());
    assert_eq!(created["payload"], original.payload);
    assert_eq!(created["attempt"], 0);

    let deliveries = fx.deliveries(id).await;
    assert_eq!(deliveries.len(), 2);
    let unchanged = deliveries
        .iter()
        .find(|d| d.id == original.id)
        .expect("original");
    assert_eq!(unchanged, &original, "元の行は変えない");

    let history = fx
        .app
        .get_with_session(&format!("{}/{id}/deliveries?limit=1", fx.webhooks_path()))
        .await;
    let history: serde_json::Value = history.json().await.expect("json");
    assert_eq!(history.as_array().expect("array").len(), 1);
    assert_eq!(history[0]["id"], created["id"], "新しい順");
}

/// テナント `Admin` はプロジェクト Admin の ACE が無くても Webhook を作れる（TASK-372。
/// `require_project_admin` 経由の対照）。
#[tokio::test]
async fn tenant_admin_can_create_webhooks() {
    let mut fx = setup().await;
    let admin = fx.app.insert_user_default().await;
    let added = fx
        .app
        .post_json_with_session(
            &format!("/v1/tenants/{}/members", fx.tenant_id),
            serde_json::json!({ "user_id": admin.id, "role": "Admin" }),
        )
        .await;
    assert_eq!(added.status(), StatusCode::CREATED);
    // fixture のプロジェクトは `member` の ACE で閉じているので、入れるように Viewer の ACE を置く
    let ace = fx
        .app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/members",
                fx.tenant_id, fx.project_id
            ),
            serde_json::json!({ "user_id": admin.id, "role": "Viewer" }),
        )
        .await;
    assert_eq!(ace.status(), StatusCode::CREATED);

    fx.login(&admin).await;
    let created = fx
        .app
        .post_json_with_session(
            &fx.webhooks_path(),
            serde_json::json!({"url": "https://203.0.113.10/x", "secret": SECRET, "events": ["task.created"]}),
        )
        .await;
    assert_eq!(
        created.status(),
        StatusCode::CREATED,
        "テナント Admin は作れる"
    );
}

/// プロジェクトに絞った掃き出しは、他のプロジェクトの配信に触れない（TASK-487）。
/// 共有 DB では、他の試験が残した届かない宛先の配信がこれに当たる。
#[tokio::test]
async fn sweep_for_a_project_leaves_other_projects_deliveries() {
    let other = setup().await;
    // 閉じたポート。送れば接続の拒否で attempt が進む
    let unreachable = other
        .create_webhook("http://127.0.0.1:1/hook", &["task.created"], "json")
        .await;
    other.create_task("残す配信").await;

    let fx = setup().await;
    let server = mock_server(200).await;
    let id = fx
        .create_webhook(&server.uri(), &["task.created"], "json")
        .await;
    fx.create_task("届く配信").await;

    let sent = job::webhook_delivery::send_pending_for_project(&job_state(&fx.app), fx.project_id)
        .await
        .expect("sweep");
    assert_eq!(sent, 1);
    assert!(fx.deliveries(id).await[0].delivered_at.is_some());
    assert_eq!(server.received_requests().await.expect("requests").len(), 1);
    let left = other.deliveries(unreachable).await;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].attempt, 0, "他のプロジェクトの配信は拾わない");
    assert!(left[0].next_attempt_at.is_some());

    // 対照: 自分のプロジェクトとして掃き出せば拾う
    let sent =
        job::webhook_delivery::send_pending_for_project(&job_state(&other.app), other.project_id)
            .await
            .expect("sweep other");
    assert_eq!(sent, 0);
    assert_eq!(other.deliveries(unreachable).await[0].attempt, 1);
}

async fn link_discord(db: &sea_orm::DatabaseConnection, user_id: Uuid, discord_id: &str) {
    link_account(
        db,
        user_id,
        "discord",
        discord_id,
        &format!("u_{discord_id}"),
    )
    .await;
}

async fn link_account(
    db: &sea_orm::DatabaseConnection,
    user_id: Uuid,
    provider: &str,
    provider_user_id: &str,
    login: &str,
) {
    let now = chrono::Utc::now().into();
    entity::oauth_connections::ActiveModel {
        id: Set(Uuid::new_v4()),
        user_id: Set(user_id),
        provider: Set(provider.into()),
        provider_user_id: Set(provider_user_id.into()),
        provider_email: Set(None),
        instance_url: Set(None),
        access_token_enc: Set(None),
        refresh_token_enc: Set(None),
        token_expires_at: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
        provider_login: Set(Some(login.into())),
    }
    .insert(db)
    .await
    .expect("insert oauth connection");
}

/// レビューイベントの Discord Webhook は、連携済みで通知設定の `discord_mention` が有効な
/// 関係者（操作者を除く）だけをメンションし、`format=json` の payload には Discord ID を混ぜない。
#[tokio::test]
async fn discord_review_webhooks_mention_opted_in_participants_excluding_actor() {
    let mut fx = setup().await;
    let (owner, member) = (fx.owner.clone(), fx.member.clone());
    let subscriber = fx.app.insert_user_default().await;
    let unlinked = fx.app.insert_user_default().await;
    for extra in [&subscriber, &unlinked] {
        crate::common::ensure_tenant_member_for_project(&fx.app.state.db, fx.project_id, extra.id)
            .await;
        let added = fx
            .app
            .post_json_with_session(
                &format!(
                    "/v1/tenants/{}/projects/{}/members",
                    fx.tenant_id, fx.project_id
                ),
                serde_json::json!({"user_id": extra.id, "role": "Member"}),
            )
            .await;
        assert_eq!(added.status(), StatusCode::CREATED);
    }

    let owner_discord = format!(
        "1111111111{:08}",
        Uuid::new_v4().as_fields().0 % 100_000_000
    );
    let member_discord = format!(
        "2222222222{:08}",
        Uuid::new_v4().as_fields().0 % 100_000_000
    );
    let sub_discord = format!(
        "3333333333{:08}",
        Uuid::new_v4().as_fields().0 % 100_000_000
    );
    link_discord(&fx.app.state.db, owner.id, &owner_discord).await;
    link_discord(&fx.app.state.db, member.id, &member_discord).await;
    link_discord(&fx.app.state.db, subscriber.id, &sub_discord).await;

    let settings_path = format!("/v1/users/me/notification-settings/{}", fx.project_id);
    for user in [&subscriber, &unlinked] {
        fx.login(user).await;
        let res = fx
            .app
            .put_json_with_session(
                &settings_path,
                serde_json::json!({
                    "email_events": [],
                    "in_app_events": ["review_round_any"],
                }),
            )
            .await;
        assert_eq!(res.status(), StatusCode::OK);
    }

    fx.login(&owner).await;
    let discord_server = mock_server(204).await;
    let json_server = mock_server(200).await;
    let events = ["review.round_created", "review.finding_changed"];
    let discord_hook = fx
        .create_webhook(&discord_server.uri(), &events, "discord")
        .await;
    let _json_hook = fx.create_webhook(&json_server.uri(), &events, "json").await;

    let reviews_path = format!(
        "/v1/tenants/{}/projects/{}/reviews",
        fx.tenant_id, fx.project_id
    );
    let findings_path = format!(
        "/v1/tenants/{}/projects/{}/review-findings",
        fx.tenant_id, fx.project_id
    );

    // 1. owner が R1 を起票 → 購読者（subscriber）だけメンションされ、起票者（owner）と未連携（unlinked）は入らない
    let created = fx
        .app
        .post_json_with_session(
            &reviews_path,
            serde_json::json!({
                "pr_number": 619,
                "head_sha": "60cdd7795f94fa4e4148ce996c2efb4c363e3f5e",
                "summary": "R1 総評",
                "findings": [{"severity": "high", "title": "指摘 1", "body": "詳細"}],
            }),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let finding_id = created.json::<serde_json::Value>().await.expect("json")["findings"][0]["id"]
        .as_str()
        .expect("finding id")
        .to_string();

    job::webhook_delivery::send_pending_for_project(&job_state(&fx.app), fx.project_id)
        .await
        .expect("sweep r1");

    let discord_reqs = discord_server.received_requests().await.expect("discord");
    assert_eq!(discord_reqs.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&discord_reqs[0].body).expect("json");
    assert!(
        body["content"]
            .as_str()
            .unwrap()
            .starts_with(&format!("<@{sub_discord}> [Koyori] PR #619")),
        "{body}"
    );
    assert!(!body["content"].as_str().unwrap().contains(&owner_discord));
    assert_eq!(
        body["allowed_mentions"],
        serde_json::json!({"parse": [], "users": [sub_discord]})
    );

    // format=json の送信本文と保存された payload には Discord の利用者 ID を出さない
    let json_reqs = json_server.received_requests().await.expect("json reqs");
    assert_eq!(json_reqs.len(), 1);
    let raw_json = String::from_utf8_lossy(&json_reqs[0].body);
    assert!(!raw_json.contains(&sub_discord), "{raw_json}");
    assert!(
        !fx.deliveries(discord_hook).await[0]
            .payload
            .to_string()
            .contains(&sub_discord)
    );

    // 2. member が指摘を fixed に更新 → レビュワー（owner）だけメンションされ、操作者（member）と購読者（subscriber）は入らない
    fx.login(&member).await;
    let patched = fx
        .app
        .patch_json_with_session(
            &format!("{findings_path}/{finding_id}"),
            serde_json::json!({"state": "fixed"}),
        )
        .await;
    assert_eq!(patched.status(), StatusCode::OK);

    // 配信までに操作者（member）が名前を変え、レビュワー（owner）がその旧名を使っても、
    // 操作者はユーザー名ではなく配信に積んだ利用者 ID で除く（users.username は一意でない）
    let rename = |id: Uuid, name: String| {
        let db = fx.app.state.db.clone();
        async move {
            entity::users::ActiveModel {
                id: Set(id),
                username: Set(name),
                ..Default::default()
            }
            .update(&db)
            .await
            .expect("rename");
        }
    };
    let username = |id: Uuid| {
        let db = fx.app.state.db.clone();
        async move {
            entity::users::Entity::find_by_id(id)
                .one(&db)
                .await
                .expect("user")
                .expect("user")
                .username
        }
    };
    let (owner_name, member_name) = (username(owner.id).await, username(member.id).await);
    rename(member.id, format!("renamed-{member_name}")).await;
    rename(owner.id, member_name.clone()).await;

    job::webhook_delivery::send_pending_for_project(&job_state(&fx.app), fx.project_id)
        .await
        .expect("sweep fixed");
    rename(owner.id, owner_name).await;
    rename(member.id, member_name.clone()).await;

    let json_reqs = json_server.received_requests().await.expect("json reqs");
    assert_eq!(json_reqs.len(), 2);
    let json_body: serde_json::Value = serde_json::from_slice(&json_reqs[1].body).expect("json");
    assert_eq!(json_body["event"], "review.finding_changed");
    assert_eq!(
        json_body["actor"],
        serde_json::json!({"id": member.id, "username": member_name})
    );

    let discord_reqs = discord_server.received_requests().await.expect("discord");
    assert_eq!(discord_reqs.len(), 2);
    let body: serde_json::Value = serde_json::from_slice(&discord_reqs[1].body).expect("json");
    assert!(
        body["content"]
            .as_str()
            .unwrap()
            .starts_with(&format!("<@{owner_discord}> [Koyori]")),
        "{body}"
    );
    assert!(!body["content"].as_str().unwrap().contains(&member_discord));
    assert_eq!(
        body["allowed_mentions"],
        serde_json::json!({"parse": [], "users": [owner_discord]})
    );
    let embed = &body["embeds"][0];
    assert!(
        embed["description"]
            .as_str()
            .expect("description")
            .starts_with(&format!("{member_name} が")),
        "{embed}"
    );
    assert!(
        embed["fields"]
            .as_array()
            .expect("fields")
            .iter()
            .any(|field| field["name"] == "実行者" && field["value"] == member_name),
        "{embed}"
    );

    // 3. subscriber が discord_mention を OFF にし、owner が R2 を起票 →
    //    関係者になった member（既定 ON）はメンションされ、OFF にした subscriber は除外される
    fx.login(&subscriber).await;
    let off = fx
        .app
        .put_json_with_session(
            &settings_path,
            serde_json::json!({
                "email_events": [],
                "in_app_events": ["review_round_any"],
                "discord_mention": false,
            }),
        )
        .await;
    assert_eq!(off.status(), StatusCode::OK);

    fx.login(&owner).await;
    let created_r2 = fx
        .app
        .post_json_with_session(
            &reviews_path,
            serde_json::json!({
                "pr_number": 619,
                "head_sha": "60cdd7795f94fa4e4148ce996c2efb4c363e3f5e",
                "summary": "R2 総評",
                "findings": [{"severity": "low", "title": "指摘 2", "body": "詳細"}],
            }),
        )
        .await;
    assert_eq!(created_r2.status(), StatusCode::CREATED);

    job::webhook_delivery::send_pending_for_project(&job_state(&fx.app), fx.project_id)
        .await
        .expect("sweep r2");

    let discord_reqs = discord_server.received_requests().await.expect("discord");
    assert_eq!(discord_reqs.len(), 3);
    let body: serde_json::Value = serde_json::from_slice(&discord_reqs[2].body).expect("json");
    assert!(
        body["content"]
            .as_str()
            .unwrap()
            .starts_with(&format!("<@{member_discord}> [Koyori] PR #619")),
        "{body}"
    );
    assert!(!body["content"].as_str().unwrap().contains(&sub_discord));
    assert_eq!(
        body["allowed_mentions"],
        serde_json::json!({"parse": [], "users": [member_discord]})
    );

    // 4. member も discord_mention を OFF にしたあと owner が指摘を verified に更新 → 誰もメンションされない
    fx.login(&member).await;
    let off_member = fx
        .app
        .put_json_with_session(
            &settings_path,
            serde_json::json!({
                "email_events": [],
                "in_app_events": ["review_finding_changed"],
                "discord_mention": false,
            }),
        )
        .await;
    assert_eq!(off_member.status(), StatusCode::OK);

    fx.login(&owner).await;
    let verified = fx
        .app
        .patch_json_with_session(
            &format!("{findings_path}/{finding_id}"),
            serde_json::json!({"state": "verified"}),
        )
        .await;
    assert_eq!(verified.status(), StatusCode::OK);

    job::webhook_delivery::send_pending_for_project(&job_state(&fx.app), fx.project_id)
        .await
        .expect("sweep verified");

    let discord_reqs = discord_server.received_requests().await.expect("discord");
    assert_eq!(discord_reqs.len(), 4);
    let body: serde_json::Value = serde_json::from_slice(&discord_reqs[3].body).expect("json");
    assert!(
        body["content"].as_str().unwrap().starts_with("[Koyori]"),
        "{body}"
    );
    assert_eq!(
        body["allowed_mentions"],
        serde_json::json!({"parse": [], "users": []})
    );
}

// --- 配信の掃き出しは、送る間に行ロックもトランザクションも持たない（TASK-783） ---

/// 応答を `delay` 遅らせる偽の送信先。最初の要求が来たら `started` に知らせ、
/// 来た要求の数を `count` に数える。2 回目以降は遅らせない。
async fn slow_first_target(
    delay: Duration,
) -> (MockServer, Arc<Notify>, Arc<std::sync::atomic::AtomicUsize>) {
    let server = MockServer::start().await;
    let started = Arc::new(Notify::new());
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (signal, seen) = (started.clone(), count.clone());
    Mock::given(method("POST"))
        .respond_with(move |_: &wiremock::Request| {
            let nth = seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            signal.notify_one();
            if nth == 0 {
                ResponseTemplate::new(200).set_delay(delay)
            } else {
                ResponseTemplate::new(200)
            }
        })
        .mount(&server)
        .await;
    (server, started, count)
}

fn spawn_sweep(fx: &Fixture) -> tokio::task::JoinHandle<Result<usize, anyhow::Error>> {
    let state = job_state(&fx.app);
    let project_id = fx.project_id;
    tokio::spawn(async move {
        job::webhook_delivery::send_pending_for_project(&state, project_id).await
    })
}

async fn set_next_attempt(fx: &Fixture, delivery_id: Uuid, at: chrono::DateTime<chrono::Utc>) {
    webhook_deliveries::Entity::update_many()
        .col_expr(
            webhook_deliveries::Column::NextAttemptAt,
            sea_orm::sea_query::Expr::value(Some(at.fixed_offset())),
        )
        .filter(webhook_deliveries::Column::Id.eq(delivery_id))
        .exec(&fx.app.state.db)
        .await
        .expect("set next attempt");
}

/// 遅い送信先へ送っている間も、同じ Webhook の更新は待たされない。
#[tokio::test]
async fn updating_a_webhook_is_not_blocked_by_a_slow_delivery() {
    let fx = setup().await;
    let (server, started, _) = slow_first_target(Duration::from_secs(4)).await;
    let id = fx
        .create_webhook(&server.uri(), &["task.created"], "json")
        .await;
    fx.create_task("遅い相手").await;

    let sweep = spawn_sweep(&fx);
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("delivery started");

    let path = format!("{}/{id}", fx.webhooks_path());
    let update = fx
        .app
        .put_json_with_session(&path, serde_json::json!({"is_active": true}));
    let res = tokio::time::timeout(Duration::from_secs(2), update)
        .await
        .expect("送信中でも、Webhook の更新は待たされない");
    assert_eq!(res.status(), StatusCode::OK);
    assert!(!sweep.is_finished(), "更新の時点では、まだ送信の途中");

    assert_eq!(sweep.await.expect("sweep task").expect("sweep"), 1);
    assert!(fx.deliveries(id).await[0].delivered_at.is_some());
}

/// 二つの掃き出しが同じ配信を二重に送らない（片方が送っている間、もう片方は拾わない）。
#[tokio::test]
async fn two_sweeps_do_not_send_the_same_delivery_twice() {
    let fx = setup().await;
    let (server, started, count) = slow_first_target(Duration::from_secs(2)).await;
    let id = fx
        .create_webhook(&server.uri(), &["task.created"], "json")
        .await;
    fx.create_task("二重に送らない").await;

    let first = spawn_sweep(&fx);
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("first delivery started");
    let second = spawn_sweep(&fx);
    assert_eq!(second.await.expect("second task").expect("second sweep"), 0);
    assert_eq!(first.await.expect("first task").expect("first sweep"), 1);

    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(fx.deliveries(id).await[0].delivered_at.is_some());
}

/// 送る途中で掃き出しが落ちても配信は失われない。リースの間は拾い直さず（送信中かもしれない）、
/// 期限が来たら再び拾って再送する。
#[tokio::test]
async fn a_delivery_interrupted_mid_send_is_resent_after_the_lease() {
    let fx = setup().await;
    let (server, started, count) = slow_first_target(Duration::from_secs(8)).await;
    let id = fx
        .create_webhook(&server.uri(), &["task.created"], "json")
        .await;
    fx.create_task("途中で落ちる").await;

    let sweep = spawn_sweep(&fx);
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("delivery started");
    sweep.abort(); // 送信の途中で落ちる
    let _ = sweep.await;

    let row = fx.deliveries(id).await.remove(0);
    assert!(row.delivered_at.is_none());
    assert_eq!(
        row.attempt, 0,
        "結果を書く前に落ちたので、試行は数えていない"
    );
    let lease = row.next_attempt_at.expect("リースが残っている");
    assert!(
        lease.with_timezone(&chrono::Utc) > chrono::Utc::now() + chrono::Duration::seconds(60),
        "送信権の期限が先に書かれている: {lease}"
    );

    // リースの間は拾い直さない
    assert_eq!(
        job::webhook_delivery::send_pending_for_project(&job_state(&fx.app), fx.project_id)
            .await
            .expect("sweep"),
        0
    );
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);

    // 期限が来たら再び拾って再送する
    let past = chrono::Utc::now() - chrono::Duration::seconds(1);
    set_webhook_lease(&fx, id, Some(past)).await;
    set_next_attempt(&fx, row.id, past).await;
    assert_eq!(
        job::webhook_delivery::send_pending_for_project(&job_state(&fx.app), fx.project_id)
            .await
            .expect("sweep"),
        1
    );
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 2);
    let after = fx.deliveries(id).await.remove(0);
    assert!(after.delivered_at.is_some());
    assert_eq!(after.attempt, 1);
}

/// リースが他へ移った（世代が変わった）後に戻った結果は書かない。
#[tokio::test]
async fn a_result_after_the_lease_changed_hands_is_not_written() {
    let fx = setup().await;
    let (server, started, _) = slow_first_target(Duration::from_secs(2)).await;
    let id = fx
        .create_webhook(&server.uri(), &["task.created"], "json")
        .await;
    fx.create_task("リースを奪われる").await;
    let delivery_id = fx.deliveries(id).await[0].id;

    let sweep = spawn_sweep(&fx);
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("delivery started");
    // 別の掃き出しが拾い直した（世代が変わった）状態を作る
    let other = chrono::Utc::now() + chrono::Duration::seconds(500);
    set_next_attempt(&fx, delivery_id, other).await;

    assert_eq!(sweep.await.expect("sweep task").expect("sweep"), 0);
    let row = fx.deliveries(id).await.remove(0);
    assert!(row.delivered_at.is_none(), "古い世代の結果は書かない");
    assert_eq!(row.attempt, 0);
    assert!(row.next_attempt_at.is_some());
    assert_eq!(fx.webhook(id).await.failure_streak, 0);
}

// --- 同じ Webhook の配信は 1 件ずつ、別の Webhook の配信は並んで送る（TASK-783） ---

/// 呼ばれた順（0 から）に `delays` だけ応答を遅らせる偽の送信先。要求が来るたびに `started` に知らせる。
async fn delayed_target(
    delays: Vec<Duration>,
) -> (MockServer, Arc<Notify>, Arc<std::sync::atomic::AtomicUsize>) {
    let server = MockServer::start().await;
    let started = Arc::new(Notify::new());
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (signal, seen) = (started.clone(), count.clone());
    Mock::given(method("POST"))
        .respond_with(move |_: &wiremock::Request| {
            let nth = seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            signal.notify_one();
            match delays.get(nth) {
                Some(delay) => ResponseTemplate::new(200).set_delay(*delay),
                None => ResponseTemplate::new(200),
            }
        })
        .mount(&server)
        .await;
    (server, started, count)
}

async fn set_webhook_lease(
    fx: &Fixture,
    webhook_id: Uuid,
    at: Option<chrono::DateTime<chrono::Utc>>,
) {
    webhooks::Entity::update_many()
        .col_expr(
            webhooks::Column::SendingUntil,
            sea_orm::sea_query::Expr::value(at.map(|t| t.fixed_offset())),
        )
        .filter(webhooks::Column::Id.eq(webhook_id))
        .exec(&fx.app.state.db)
        .await
        .expect("set webhook lease");
}

/// 同じ Webhook の二つの配信は、二つの掃き出しから同時に送られない。後から来た掃き出しは、
/// 相手が送っている間は取らず、相手が終わった後の周回で送る。
#[tokio::test]
async fn deliveries_of_one_webhook_are_not_sent_at_the_same_time() {
    let fx = setup().await;
    let (server, started, count) = delayed_target(vec![Duration::from_secs(2)]).await;
    let id = fx
        .create_webhook(&server.uri(), &["task.created"], "json")
        .await;
    fx.create_task("一つ目").await;
    fx.create_task("二つ目").await;

    let first = spawn_sweep(&fx);
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("first delivery started");
    let second = spawn_sweep(&fx);
    assert_eq!(
        second.await.expect("second task").expect("second sweep"),
        0,
        "同じ Webhook の別の配信は、相手のリースが切れるまで取らない"
    );
    assert_eq!(
        count.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "送られている配信は 1 件だけ"
    );
    assert!(
        webhook_lease(&fx, id).await.is_some(),
        "Webhook のリースが残っている"
    );

    // 先の掃き出しは、自分の周回で続けて二つ目も送る。結果は取り出した順に書かれる
    assert_eq!(first.await.expect("first task").expect("first sweep"), 2);
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert!(
        fx.deliveries(id)
            .await
            .iter()
            .all(|row| row.delivered_at.is_some())
    );
    assert!(
        webhook_lease(&fx, id).await.is_none(),
        "終われば Webhook のリースは空く"
    );
}

async fn webhook_lease(fx: &Fixture, id: Uuid) -> Option<chrono::DateTime<chrono::Utc>> {
    fx.webhook(id)
        .await
        .sending_until
        .map(|t| t.with_timezone(&chrono::Utc))
}

/// 別の Webhook の配信は、並んで送れる（一方の送信中に、もう一方が取れる）。
#[tokio::test]
async fn deliveries_of_different_webhooks_are_sent_in_parallel() {
    let fx = setup().await;
    let (server_a, started_a, _) = delayed_target(vec![Duration::from_secs(3)]).await;
    let (server_b, started_b, _) = delayed_target(vec![Duration::from_secs(3)]).await;
    let a = fx
        .create_webhook(&server_a.uri(), &["task.created"], "json")
        .await;
    let b = fx
        .create_webhook(&server_b.uri(), &["task.created"], "json")
        .await;
    fx.create_task("並んで送る").await;

    let first = spawn_sweep(&fx);
    // 先の掃き出しが、どちらの Webhook を先に取るかは決まっていない。どちらかの要求が出るのを待つ
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::select! {
            _ = started_a.notified() => {}
            _ = started_b.notified() => {}
        }
    })
    .await
    .expect("first send started");
    let second = spawn_sweep(&fx);
    // 二つの要求が、どちらの応答（3 秒後）も返る前に出揃えばよい。1 件ずつ直列なら、二つ目は
    // 一つ目が済んだ後になる
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let at_start = (
        server_a.received_requests().await.expect("requests").len(),
        server_b.received_requests().await.expect("requests").len(),
    );
    assert_eq!(at_start, (1, 1), "別の Webhook の配信は並んで送られる");
    assert!(
        !first.is_finished() && !second.is_finished(),
        "どちらもまだ送信の途中"
    );
    let (x, y) = (
        first.await.expect("first task").expect("first sweep"),
        second.await.expect("second task").expect("second sweep"),
    );
    assert_eq!(x + y, 2);
    assert!(fx.deliveries(a).await[0].delivered_at.is_some());
    assert!(fx.deliveries(b).await[0].delivered_at.is_some());
}

/// 落ちた配信の Webhook のリースは、期限が来れば切れて、次の掃き出しが取れる。
#[tokio::test]
async fn the_webhook_lease_of_a_crashed_sweep_expires() {
    let fx = setup().await;
    let (server, started, count) = delayed_target(vec![Duration::from_secs(8)]).await;
    let id = fx
        .create_webhook(&server.uri(), &["task.created"], "json")
        .await;
    fx.create_task("落ちる").await;
    fx.create_task("後ろの配信").await;

    let sweep = spawn_sweep(&fx);
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("delivery started");
    sweep.abort(); // 送信の途中で落ちる
    let _ = sweep.await;

    let lease = webhook_lease(&fx, id)
        .await
        .expect("Webhook のリースが残っている");
    assert!(lease > chrono::Utc::now() + chrono::Duration::seconds(60));
    // リースの間は、同じ Webhook の配信を（別の配信も）取らない
    assert_eq!(
        job::webhook_delivery::send_pending_for_project(&job_state(&fx.app), fx.project_id)
            .await
            .expect("sweep"),
        0
    );
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);

    // 期限が来たら、次の掃き出しが取れて、二つとも送る
    let past = chrono::Utc::now() - chrono::Duration::seconds(1);
    set_webhook_lease(&fx, id, Some(past)).await;
    for row in fx.deliveries(id).await {
        set_next_attempt(&fx, row.id, past).await;
    }
    assert_eq!(
        job::webhook_delivery::send_pending_for_project(&job_state(&fx.app), fx.project_id)
            .await
            .expect("sweep"),
        2
    );
    assert!(
        fx.deliveries(id)
            .await
            .iter()
            .all(|row| row.delivered_at.is_some())
    );
    assert!(webhook_lease(&fx, id).await.is_none());
}

/// リースが切れた後に遅れて戻った結果は、新しく取り出した側のリースを壊さない。
#[tokio::test]
async fn a_late_result_does_not_clear_a_newer_webhook_lease() {
    let fx = setup().await;
    let (server, started, _) =
        delayed_target(vec![Duration::from_secs(2), Duration::from_secs(5)]).await;
    let id = fx
        .create_webhook(&server.uri(), &["task.created"], "json")
        .await;
    fx.create_task("遅れて戻る").await;
    let delivery_id = fx.deliveries(id).await[0].id;

    let old = spawn_sweep(&fx);
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("first send started");
    // リースが切れたことにして、別の掃き出しが取り直す（2 回目の送信は 5 秒かかる）
    let past = chrono::Utc::now() - chrono::Duration::seconds(1);
    set_webhook_lease(&fx, id, Some(past)).await;
    set_next_attempt(&fx, delivery_id, past).await;
    let newer = spawn_sweep(&fx);
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("second send started");
    let newer_lease = webhook_lease(&fx, id).await.expect("新しいリース");

    // 古い側の結果が戻る（2 秒後）。世代が違うので何も書かず、新しいリースも壊さない
    assert_eq!(old.await.expect("old task").expect("old sweep"), 0);
    assert_eq!(
        webhook_lease(&fx, id).await,
        Some(newer_lease),
        "新しいリースは残る"
    );
    let row = fx.deliveries(id).await.remove(0);
    assert!(row.delivered_at.is_none());
    // 新しいリースが続く間は、同じ Webhook の配信は取れない
    assert_eq!(
        job::webhook_delivery::send_pending_for_project(&job_state(&fx.app), fx.project_id)
            .await
            .expect("sweep"),
        0
    );

    assert_eq!(newer.await.expect("newer task").expect("newer sweep"), 1);
    assert!(fx.deliveries(id).await[0].delivered_at.is_some());
    assert!(webhook_lease(&fx, id).await.is_none());
}

/// レビュー待ちの通知（TASK-821）。基準版では未知の値として 400 になるよう、定数ではなく値で書く
const READY: &str = "review.ready_for_recheck";
const CHANGED: &str = "review.finding_changed";

impl Fixture {
    /// レビューを読み書きする PAT。操作者を切り替えるたびにログインし直さずに済ませる
    async fn review_token(&self, user_id: Uuid) -> String {
        self.app
            .insert_pat(
                user_id,
                self.tenant_id,
                vec![Scope::ReadReview, Scope::WriteReview, Scope::ReadProject],
                None,
            )
            .await
    }

    async fn add_project_member(&self) -> crate::common::TestUser {
        let user = self.app.insert_user_default().await;
        crate::common::ensure_tenant_member_for_project(
            &self.app.state.db,
            self.project_id,
            user.id,
        )
        .await;
        let added = self
            .app
            .post_json_with_session(
                &format!(
                    "/v1/tenants/{}/projects/{}/members",
                    self.tenant_id, self.project_id
                ),
                serde_json::json!({"user_id": user.id, "role": "Member"}),
            )
            .await;
        assert_eq!(added.status(), StatusCode::CREATED);
        user
    }

    async fn submit_round_in(
        &self,
        project_id: Uuid,
        token: &str,
        pr: i32,
        severities: &[&str],
    ) -> (Uuid, Vec<Uuid>) {
        let findings: Vec<_> = severities
            .iter()
            .map(|s| serde_json::json!({"severity": s, "title": "指摘", "body": "根拠"}))
            .collect();
        let res = self
            .app
            .post_json_with_bearer(
                &format!(
                    "/v1/tenants/{}/projects/{project_id}/reviews",
                    self.tenant_id
                ),
                serde_json::json!({
                    "pr_number": pr,
                    "head_sha": "60cdd7795f94fa4e4148ce996c2efb4c363e3f5e",
                    "summary": "総評",
                    "findings": findings,
                }),
                token,
            )
            .await;
        assert_eq!(res.status(), StatusCode::CREATED);
        let body: serde_json::Value = res.json().await.expect("json");
        let review_id: Uuid = body["id"].as_str().expect("id").parse().expect("uuid");
        // 応答の並びに頼らず、起票した重大度の順に ID を返す
        let mut rows = body["findings"].as_array().expect("findings").clone();
        let ids = severities
            .iter()
            .map(|severity| {
                let at = rows
                    .iter()
                    .position(|f| f["severity"] == *severity)
                    .expect("finding");
                let id = rows.remove(at)["id"].as_str().expect("id").to_string();
                id.parse().expect("uuid")
            })
            .collect();
        (review_id, ids)
    }

    async fn submit_round(&self, token: &str, pr: i32, severities: &[&str]) -> (Uuid, Vec<Uuid>) {
        self.submit_round_in(self.project_id, token, pr, severities)
            .await
    }

    async fn patch_finding_in(
        &self,
        project_id: Uuid,
        token: &str,
        finding: Uuid,
        state: &str,
    ) -> StatusCode {
        self.app
            .patch_json_with_bearer(
                &format!(
                    "/v1/tenants/{}/projects/{project_id}/review-findings/{finding}",
                    self.tenant_id
                ),
                serde_json::json!({"state": state}),
                token,
            )
            .await
            .status()
    }

    async fn patch_finding(&self, token: &str, finding: Uuid, state: &str) -> StatusCode {
        self.patch_finding_in(self.project_id, token, finding, state)
            .await
    }

    async fn set_finding(&self, token: &str, finding: Uuid, state: &str) {
        assert_eq!(
            self.patch_finding(token, finding, state).await,
            StatusCode::OK,
            "{state}"
        );
    }

    /// 送信先に積まれた配信の `fixed_count`（積まれた順）
    async fn fixed_counts(&self, webhook_id: Uuid) -> Vec<i64> {
        self.deliveries(webhook_id)
            .await
            .iter()
            .map(|d| {
                assert_eq!(d.event, READY);
                d.payload["fixed_count"].as_i64().expect("fixed_count")
            })
            .collect()
    }
}

/// 通知のタイミングは送信先ごとに選べ、両方式の同時指定は拒む。変えられるのは管理者だけ。
#[tokio::test]
async fn ready_for_recheck_subscription_round_trips_and_excludes_finding_changed() {
    let mut fx = setup().await;
    let (owner, member) = (fx.owner.clone(), fx.member.clone());
    let url = "https://203.0.113.10/hook";
    let id = fx
        .create_webhook(url, &["task.created", READY], "json")
        .await;
    let path = format!("{}/{id}", fx.webhooks_path());

    let expect_events = async |fx: &Fixture, events: serde_json::Value| {
        let listed: serde_json::Value = fx
            .app
            .get_with_session(&fx.webhooks_path())
            .await
            .json()
            .await
            .expect("json");
        assert_eq!(listed.as_array().expect("array").len(), 1);
        assert_eq!(listed[0]["events"], events);
    };
    expect_events(&fx, serde_json::json!(["task.created", READY])).await;

    // events を省いた更新では変わらない
    let res = fx
        .app
        .put_json_with_session(&path, serde_json::json!({"is_active": false}))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    expect_events(&fx, serde_json::json!(["task.created", READY])).await;

    for events in [
        serde_json::json!([CHANGED, READY]),
        serde_json::json!([]),
        serde_json::json!(["review.unknown"]),
    ] {
        let res = fx
            .app
            .put_json_with_session(&path, serde_json::json!({"events": events}))
            .await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{events}");
        let res = fx
            .app
            .post_json_with_session(
                &fx.webhooks_path(),
                serde_json::json!({"url": url, "secret": SECRET, "events": events}),
            )
            .await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{events}");
        expect_events(&fx, serde_json::json!(["task.created", READY])).await;
    }

    let only_changed = serde_json::json!({"events": [CHANGED]});
    fx.login(&member).await;
    let res = fx
        .app
        .put_json_with_session(&path, only_changed.clone())
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    expect_events(&fx, serde_json::json!(["task.created", READY])).await;

    fx.login(&owner).await;
    let res = fx.app.put_json_with_session(&path, only_changed).await;
    assert_eq!(res.status(), StatusCode::OK);
    expect_events(&fx, serde_json::json!([CHANGED])).await;
    let res = fx
        .app
        .put_json_with_session(&path, serde_json::json!({"events": [READY]}))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    expect_events(&fx, serde_json::json!([READY])).await;
}

/// 同じ PR の全ラウンドの未対応がなくなったときだけ 1 行積み、差し戻しの後は再び積む。
/// 従来の購読とアプリ内通知は遷移ごとのまま。
#[tokio::test]
async fn ready_for_recheck_fires_once_when_no_finding_of_the_pr_is_left() {
    let fx = setup().await;
    let reviewer = fx.review_token(fx.owner.id).await;
    let developer = fx.review_token(fx.member.id).await;
    let url = "https://203.0.113.10/hook";
    let changed = fx.create_webhook(url, &[CHANGED], "json").await;
    let ready = fx.create_webhook(url, &[READY], "json").await;
    let ready_discord = fx
        .create_webhook(url, &["comment.created", READY], "discord")
        .await;
    let unrelated = fx.create_webhook(url, &["task.created"], "json").await;
    let stopped = fx.create_webhook(url, &[READY], "json").await;
    let res = fx
        .app
        .put_json_with_session(
            &format!("{}/{stopped}", fx.webhooks_path()),
            serde_json::json!({"is_active": false}),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    let (_, r1) = fx.submit_round(&reviewer, 618, &["high"]).await;
    let (r2_id, r2) = fx.submit_round(&reviewer, 618, &["nit"]).await;
    let (high, nit) = (r1[0], r2[0]);
    assert!(fx.deliveries(ready).await.is_empty(), "起票では積まない");

    let steps = [
        (&developer, high, "fixing", 0),
        (&developer, high, "fixed", 0),
        (&developer, nit, "fixed", 1),
        (&reviewer, high, "verified", 1),
        (&reviewer, nit, "open", 1),
        (&developer, nit, "fixed", 2),
    ];
    for (done, (token, finding, state, expected)) in steps.into_iter().enumerate() {
        fx.set_finding(token, finding, state).await;
        assert_eq!(fx.deliveries(ready).await.len(), expected, "{done} {state}");
        assert_eq!(fx.deliveries(changed).await.len(), done + 1, "{state}");
    }
    assert_eq!(fx.fixed_counts(ready).await, [2, 1]);
    assert_eq!(fx.fixed_counts(ready_discord).await, [2, 1]);
    assert!(fx.deliveries(unrelated).await.is_empty());
    assert!(fx.deliveries(stopped).await.is_empty());

    let first = fx.deliveries(ready).await.remove(0);
    assert_eq!(first.actor_id, Some(fx.member.id));
    let mut payload = first.payload;
    let common = payload.as_object_mut().expect("object");
    assert!(common.remove("timestamp").is_some_and(|t| t.is_string()));
    assert_eq!(common.remove("project").expect("project")["name"], {
        entity::projects::Entity::find_by_id(fx.project_id)
            .one(&fx.app.state.db)
            .await
            .expect("project")
            .expect("project")
            .name
    });
    assert_eq!(
        common.remove("actor").expect("actor")["id"],
        fx.member.id.to_string()
    );
    assert_eq!(
        payload,
        serde_json::json!({
            "event": READY,
            "project_id": fx.project_id,
            "review_id": r2_id,
            "round": 2,
            "repo": "",
            "pr_number": 618,
            "fixed_count": 2,
        }),
        "指摘 1 件の中身は載せない"
    );

    let notified = entity::notifications::Entity::find()
        .filter(entity::notifications::Column::UserId.eq(fx.owner.id))
        .filter(entity::notifications::Column::NotificationType.eq("review_finding_changed"))
        .all(&fx.app.state.db)
        .await
        .expect("notifications");
    assert_eq!(
        notified.len(),
        4,
        "アプリ内通知は修正側の遷移ごとに届いたまま"
    );
}

/// 集計は同じ PR だけを見る。別の PR・同じ番号の別リポジトリ・別プロジェクトは混ざらず、
/// 引き継いだ写しは引き継ぎ先に数える。
#[tokio::test]
async fn ready_for_recheck_counts_only_the_same_pull_request() {
    let fx = setup().await;
    let reviewer = fx.review_token(fx.owner.id).await;
    let developer = fx.review_token(fx.member.id).await;
    let url = "https://203.0.113.10/hook";
    let ready = fx.create_webhook(url, &[READY], "json").await;
    let other_project = crate::common::insert_extra_project(&fx.app, fx.tenant_id).await;
    let res = fx
        .app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{other_project}/webhooks",
                fx.tenant_id
            ),
            serde_json::json!({"url": url, "secret": SECRET, "events": [READY]}),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let other_hook: Uuid = res.json::<serde_json::Value>().await.expect("json")["id"]
        .as_str()
        .expect("id")
        .parse()
        .expect("uuid");

    // 別の PR と別プロジェクトの同じ番号に未対応が残っていても、この PR だけで決まる
    let (_, target) = fx.submit_round(&reviewer, 700, &["high"]).await;
    fx.submit_round(&reviewer, 701, &["high"]).await;
    fx.submit_round_in(other_project, &reviewer, 700, &["high"])
        .await;
    fx.set_finding(&developer, target[0], "fixed").await;
    assert_eq!(fx.fixed_counts(ready).await, [1]);
    assert!(fx.deliveries(other_hook).await.is_empty());

    // 引き継いだ写し（fixed 1 件・open 1 件）は、引き継ぎ先の集計に入る
    let (_, source) = fx.submit_round(&reviewer, 710, &["high", "nit"]).await;
    fx.set_finding(&developer, source[0], "fixed").await;
    let carried = fx
        .app
        .post_json_with_bearer(
            &format!(
                "/v1/tenants/{}/projects/{}/reviews/carry-over",
                fx.tenant_id, fx.project_id
            ),
            serde_json::json!({"from_pr_number": 710, "from_repo": null, "to_pr_number": 711}),
            &reviewer,
        )
        .await;
    assert_eq!(carried.status(), StatusCode::CREATED);
    assert_eq!(
        fx.fixed_counts(ready).await,
        [1],
        "引き継ぎだけでは積まない"
    );
    let copy = entity::review_findings::Entity::find()
        .filter(entity::review_findings::Column::CarriedFromFindingId.eq(source[1]))
        .one(&fx.app.state.db)
        .await
        .expect("copy")
        .expect("copy");
    fx.set_finding(&developer, copy.id, "fixed").await;
    assert_eq!(fx.fixed_counts(ready).await, [1, 2]);
    assert_eq!(fx.deliveries(ready).await[1].payload["pr_number"], 711);

    // 連携先を付けると同じ番号でも別の PR になる。連携前のラウンドの未対応は数えない
    let (_, before_link) = fx.submit_round(&reviewer, 720, &["high"]).await;
    crate::common::insert_github_integration(
        &fx.app.state.db,
        fx.project_id,
        crate::common::unique_installation_id(),
        "acme",
        "app",
        fx.owner.id,
    )
    .await;
    let (_, after_link) = fx.submit_round(&reviewer, 720, &["high"]).await;
    fx.set_finding(&developer, after_link[0], "fixed").await;
    assert_eq!(fx.fixed_counts(ready).await, [1, 2, 1]);
    assert_eq!(fx.deliveries(ready).await[2].payload["repo"], "acme/app");
    fx.set_finding(&developer, before_link[0], "fixed").await;
    assert_eq!(fx.fixed_counts(ready).await, [1, 2, 1, 1]);
    assert_eq!(fx.deliveries(ready).await[3].payload["repo"], "");
}

/// 最後の未対応が繰り延べ・取り下げでも、確認待ちの修正が残るときだけ積む。
/// 起票・内容の直し・拒まれた遷移では積まない。
#[tokio::test]
async fn ready_for_recheck_needs_a_fix_waiting_for_confirmation() {
    let fx = setup().await;
    let reviewer = fx.review_token(fx.owner.id).await;
    let developer = fx.review_token(fx.member.id).await;
    let ready = fx
        .create_webhook("https://203.0.113.10/hook", &[READY], "json")
        .await;

    let mut expected = Vec::new();
    for (pr, last) in [(800, "deferred"), (801, "rejected")] {
        let (_, findings) = fx.submit_round(&reviewer, pr, &["high", "nit"]).await;
        fx.set_finding(&developer, findings[0], "fixed").await;
        assert_eq!(fx.fixed_counts(ready).await, expected);
        fx.set_finding(&reviewer, findings[1], last).await;
        expected.push(1);
        assert_eq!(fx.fixed_counts(ready).await, expected, "{last}");
    }

    // 確認待ちの修正が 1 件も無ければ、再レビューするものが無い
    for (pr, last) in [(810, "deferred"), (811, "rejected")] {
        let (_, only) = fx.submit_round(&reviewer, pr, &["nit"]).await;
        fx.set_finding(&reviewer, only[0], last).await;
        let (_, findings) = fx.submit_round(&reviewer, pr + 10, &["high", "nit"]).await;
        fx.set_finding(&developer, findings[0], "fixed").await;
        fx.set_finding(&reviewer, findings[0], "verified").await;
        fx.set_finding(&reviewer, findings[1], last).await;
        assert_eq!(fx.fixed_counts(ready).await, expected, "{last}");
    }

    // 着手の取り消しは未対応のまま
    let (_, findings) = fx.submit_round(&reviewer, 830, &["high", "low"]).await;
    fx.set_finding(&developer, findings[0], "fixed").await;
    fx.set_finding(&developer, findings[1], "fixing").await;
    fx.set_finding(&developer, findings[1], "open").await;
    fx.submit_round(&reviewer, 830, &[]).await;
    let edited = fx
        .app
        .patch_json_with_bearer(
            &format!(
                "/v1/tenants/{}/projects/{}/review-findings/{}/content",
                fx.tenant_id, fx.project_id, findings[1]
            ),
            serde_json::json!({"title": "直した題"}),
            &reviewer,
        )
        .await;
    assert_eq!(edited.status(), StatusCode::OK);
    assert_eq!(fx.fixed_counts(ready).await, expected);

    // 拒まれた遷移では積まない
    let other = crate::common::insert_extra_project(&fx.app, fx.tenant_id).await;
    assert_eq!(
        fx.patch_finding(&developer, findings[0], "verified").await,
        StatusCode::FORBIDDEN,
        "修正した本人は確認できない"
    );
    assert_eq!(
        fx.patch_finding(&developer, findings[1], "verified").await,
        StatusCode::CONFLICT
    );
    assert_eq!(
        fx.patch_finding_in(other, &reviewer, findings[1], "fixed")
            .await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(fx.fixed_counts(ready).await, expected);

    // 後から起票した未対応も含めて待つ
    let (_, later) = fx.submit_round(&reviewer, 830, &["medium"]).await;
    fx.set_finding(&developer, findings[1], "fixed").await;
    assert_eq!(fx.fixed_counts(ready).await, expected);
    fx.set_finding(&developer, later[0], "fixed").await;
    expected.push(3);
    assert_eq!(fx.fixed_counts(ready).await, expected);
}

/// 助けを求めている指摘は直っていないので、残っている間は送らず、直った時点で送る
#[tokio::test]
async fn ready_for_recheck_counts_help_wanted_as_not_yet_addressed() {
    let fx = setup().await;
    let reviewer = fx.review_token(fx.owner.id).await;
    let developer = fx.review_token(fx.member.id).await;
    let ready = fx
        .create_webhook("https://203.0.113.10/hook", &[READY], "json")
        .await;

    let (_, findings) = fx.submit_round(&reviewer, 840, &["high", "low"]).await;
    fx.set_finding(&developer, findings[0], "help_wanted").await;
    fx.set_finding(&developer, findings[1], "fixed").await;
    assert_eq!(fx.fixed_counts(ready).await, Vec::<i64>::new());
    fx.set_finding(&developer, findings[0], "fixed").await;
    assert_eq!(fx.fixed_counts(ready).await, vec![2]);

    // 着手を経た help_wanted と、その取り消しも未対応のまま
    let (_, findings) = fx.submit_round(&reviewer, 841, &["medium", "nit"]).await;
    fx.set_finding(&developer, findings[0], "fixed").await;
    for state in ["fixing", "help_wanted", "open", "help_wanted"] {
        fx.set_finding(&developer, findings[1], state).await;
        assert_eq!(fx.fixed_counts(ready).await, vec![2], "{state}");
    }
    fx.set_finding(&developer, findings[1], "fixed").await;
    assert_eq!(fx.fixed_counts(ready).await, vec![2, 2]);
}

/// 指摘の追加と遷移を PR 単位で直列にするロックを外から持つ
async fn hold_review_lock(
    db: &sea_orm::DatabaseConnection,
    review_id: Uuid,
) -> (sea_orm::DatabaseTransaction, String) {
    use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
    let pull_request_id = entity::reviews::Entity::find_by_id(review_id)
        .one(db)
        .await
        .expect("review")
        .expect("review")
        .pull_request_id
        .to_string();
    let holder = db.begin().await.expect("begin");
    holder
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT pg_advisory_xact_lock(821, hashtext($1))",
            [pull_request_id.clone().into()],
        ))
        .await
        .expect("lock");
    (holder, pull_request_id)
}

/// そのロックの待ち手が `expected` 本になるまで待つ
async fn wait_for_review_lock_waiters(
    db: &sea_orm::DatabaseConnection,
    pull_request_id: &str,
    expected: i64,
) -> Result<(), tokio::time::error::Elapsed> {
    use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let waiting: i64 = db
                .query_one_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "SELECT count(*) AS n FROM pg_locks WHERE locktype = 'advisory' \
                     AND NOT granted AND classid = 821 \
                     AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
                     AND objid::bigint = (hashtext($1)::bigint & 4294967295)",
                    [pull_request_id.into()],
                ))
                .await
                .expect("pg_locks")
                .expect("row")
                .try_get("", "n")
                .expect("n");
            if waiting == expected {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
}

/// 残り 2 件が同時に直っても、後から確定した側だけが 1 行積む。
/// PR 単位のロックを外から持ち、両方が待っていることを確かめてから放す。
#[tokio::test]
async fn concurrent_last_fixes_enqueue_ready_for_recheck_once() {
    let fx = setup().await;
    let reviewer = fx.review_token(fx.owner.id).await;
    let developer = fx.review_token(fx.member.id).await;
    let ready = fx
        .create_webhook("https://203.0.113.10/hook", &[READY], "json")
        .await;
    let (review_id, findings) = fx.submit_round(&reviewer, 900, &["high", "nit"]).await;
    let db = &fx.app.state.db;

    let (holder, pull_request_id) = hold_review_lock(db, review_id).await;
    let (a, b, waited) = tokio::join!(
        fx.patch_finding(&developer, findings[0], "fixed"),
        fx.patch_finding(&developer, findings[1], "fixed"),
        async {
            let waited = wait_for_review_lock_waiters(db, &pull_request_id, 2).await;
            holder.rollback().await.expect("release");
            waited
        }
    );
    waited.expect("2 件とも PR 単位のロックを待つ");
    assert_eq!((a, b), (StatusCode::OK, StatusCode::OK));
    assert_eq!(fx.fixed_counts(ready).await, [2]);

    // 同じ指摘への競合は、行のロックと遷移表で 1 件だけ通る
    let (_, single) = fx.submit_round(&reviewer, 901, &["high"]).await;
    let (a, b) = tokio::join!(
        fx.patch_finding(&developer, single[0], "fixed"),
        fx.patch_finding(&developer, single[0], "fixed")
    );
    let mut statuses = [a, b];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    assert_eq!(fx.fixed_counts(ready).await, [2, 1]);
}

/// 先に確定する起票の指摘は、重なった最後の修正の集計に入る（未対応が残るので積まない）。
#[tokio::test]
async fn round_submitted_before_the_last_fix_keeps_ready_for_recheck_waiting() {
    let fx = setup().await;
    let reviewer = fx.review_token(fx.owner.id).await;
    let developer = fx.review_token(fx.member.id).await;
    let ready = fx
        .create_webhook("https://203.0.113.10/hook", &[READY], "json")
        .await;
    let (review_id, findings) = fx.submit_round(&reviewer, 902, &["high"]).await;
    let db = &fx.app.state.db;

    let (holder, pull_request_id) = hold_review_lock(db, review_id).await;
    let ((_, later), fixed, waited) = tokio::join!(
        fx.submit_round(&reviewer, 902, &["low"]),
        async {
            // 起票が先に待ち行列へ入ってから直す（ロックは待った順に渡る）
            wait_for_review_lock_waiters(db, &pull_request_id, 1).await?;
            Ok::<_, tokio::time::error::Elapsed>(
                fx.patch_finding(&developer, findings[0], "fixed").await,
            )
        },
        async {
            let waited = wait_for_review_lock_waiters(db, &pull_request_id, 2).await;
            holder.rollback().await.expect("release");
            waited
        }
    );
    waited.expect("起票と遷移が PR 単位のロックを待つ");
    assert_eq!(fixed.expect("起票が先に待つ"), StatusCode::OK);
    assert!(fx.deliveries(ready).await.is_empty());
    fx.set_finding(&developer, later[0], "fixed").await;
    assert_eq!(fx.fixed_counts(ready).await, [2]);
}

/// 配信の登録に失敗したら、指摘の状態・履歴・両方式の配信がまとめて巻き戻り、やり直せる。
#[tokio::test]
async fn ready_for_recheck_enqueue_failure_rolls_back_the_transition() {
    use sea_orm::ConnectionTrait;
    let fx = setup().await;
    let reviewer = fx.review_token(fx.owner.id).await;
    let developer = fx.review_token(fx.member.id).await;
    let url = "https://203.0.113.10/hook";
    let changed = fx.create_webhook(url, &[CHANGED], "json").await;
    let ready = fx.create_webhook(url, &[READY], "json").await;
    let (_, findings) = fx.submit_round(&reviewer, 910, &["high"]).await;
    let db = &fx.app.state.db;
    let history = async || {
        entity::review_finding_transitions::Entity::find()
            .filter(entity::review_finding_transitions::Column::FindingId.eq(findings[0]))
            .all(db)
            .await
            .expect("transitions")
            .len()
    };
    let before = history().await;

    db.execute_unprepared(&format!(
        "ALTER TABLE webhook_deliveries ADD CONSTRAINT tmp_task_821 \
         CHECK (event <> 'review.ready_for_recheck' OR webhook_id <> '{ready}') NOT VALID"
    ))
    .await
    .expect("add constraint");
    let failed = fx.patch_finding(&developer, findings[0], "fixed").await;
    db.execute_unprepared("ALTER TABLE webhook_deliveries DROP CONSTRAINT tmp_task_821")
        .await
        .expect("drop constraint");

    assert_eq!(failed, StatusCode::INTERNAL_SERVER_ERROR);
    let finding = entity::review_findings::Entity::find_by_id(findings[0])
        .one(db)
        .await
        .expect("finding")
        .expect("finding");
    assert_eq!(finding.state, entity::review_findings::FindingState::Open);
    assert_eq!(history().await, before);
    assert!(fx.deliveries(changed).await.is_empty());
    assert!(fx.deliveries(ready).await.is_empty());

    fx.set_finding(&developer, findings[0], "fixed").await;
    assert_eq!(history().await, before + 1);
    assert_eq!(fx.deliveries(changed).await.len(), 1);
    assert_eq!(fx.fixed_counts(ready).await, [1]);
}

/// Discord はラウンドの作成者だけをメンションする（操作者・途中の修正者・PR の作者・起票だけの
/// 購読者・メンションを切った作成者には付けない）。JSON には Discord の ID を出さない。積んだ後に購読を変えても、再試行と手動再送は元の event で届く。
#[tokio::test]
async fn ready_for_recheck_is_delivered_to_discord_and_json() {
    let mut fx = setup().await;
    let (owner, member) = (fx.owner.clone(), fx.member.clone());
    let subscriber = fx.add_project_member().await;
    let muted = fx.add_project_member().await;
    let fixer = fx.add_project_member().await;
    let author = fx.add_project_member().await;
    let discord_id =
        |prefix: u32| format!("{prefix}{:08}", Uuid::new_v4().as_fields().0 % 100_000_000);
    let owner_discord = discord_id(444_444_444);
    let others = [&member, &subscriber, &muted, &fixer, &author]
        .map(|user| (user.id, discord_id(555_555_555)));
    link_discord(&fx.app.state.db, owner.id, &owner_discord).await;
    for (user_id, id) in &others {
        link_discord(&fx.app.state.db, *user_id, id).await;
    }
    let settings_path = format!("/v1/users/me/notification-settings/{}", fx.project_id);
    for (user, events, mention) in [
        (&subscriber, "review_round_any", true),
        (&muted, "review_finding_changed", false),
    ] {
        fx.login(user).await;
        let res = fx
            .app
            .put_json_with_session(
                &settings_path,
                serde_json::json!({
                    "email_events": [],
                    "in_app_events": [events],
                    "discord_mention": mention,
                }),
            )
            .await;
        assert_eq!(res.status(), StatusCode::OK);
    }
    fx.login(&owner).await;

    let discord_server = mock_server(204).await;
    let json_server = MockServer::start().await;
    // 1 回目だけ失敗させ、再試行の本文も見る
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(1)
        .mount(&json_server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .with_priority(10)
        .mount(&json_server)
        .await;
    fx.create_webhook(&discord_server.uri(), &[READY], "discord")
        .await;
    let json_hook = fx
        .create_webhook(&json_server.uri(), &[READY], "json")
        .await;

    let reviewer = fx.review_token(owner.id).await;
    let muted_reviewer = fx.review_token(muted.id).await;
    let developer = fx.review_token(member.id).await;
    let (review_id, r1) = fx.submit_round(&reviewer, 618, &["high", "low"]).await;
    let (_, r2) = fx.submit_round(&muted_reviewer, 618, &["nit"]).await;
    let db = &fx.app.state.db;
    let author_login = format!("author-{}", author.id.simple());
    link_account(
        db,
        author.id,
        "github",
        &format!("gh-{}", author.id),
        &author_login,
    )
    .await;
    let review = entity::reviews::Entity::find_by_id(review_id)
        .one(db)
        .await
        .expect("review")
        .expect("review");
    entity::forge_pull_requests::ActiveModel {
        id: Set(review.pull_request_id),
        author_handle: Set(author_login),
        ..Default::default()
    }
    .update(db)
    .await
    .expect("set author");
    // 対照: 指摘ごとの通知では、修正者も PR の作者も関係者に入る
    fx.set_finding(&fx.review_token(fixer.id).await, r1[0], "fixed")
        .await;
    let participants = service::reviews::review_participants(db, &review)
        .await
        .expect("participants");
    assert!(participants.contains(&fixer.id) && participants.contains(&author.id));
    for finding in [r1[1], r2[0]] {
        fx.set_finding(&developer, finding, "fixed").await;
    }
    let sweep = async |fx: &Fixture| {
        job::webhook_delivery::send_pending_for_project(&job_state(&fx.app), fx.project_id)
            .await
            .expect("sweep")
    };
    sweep(&fx).await;

    let requests = discord_server.received_requests().await.expect("discord");
    assert_eq!(requests.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&requests[0].body).expect("json");
    assert_eq!(
        body["content"],
        format!("<@{owner_discord}> [Koyori] PR #618 が再レビュー待ちです")
    );
    assert_eq!(
        body["allowed_mentions"],
        serde_json::json!({"parse": [], "users": [owner_discord]})
    );
    assert_eq!(body["embeds"][0]["title"], "再レビュー待ち");
    assert_eq!(
        body["embeds"][0]["description"],
        "未対応の指摘がなくなりました。修正済みの 3 件を確認してください。"
    );

    // 積んだ後に購読を変えても、再試行は積んだときの event のまま
    let res = fx
        .app
        .put_json_with_session(
            &format!("{}/{json_hook}", fx.webhooks_path()),
            serde_json::json!({"events": [CHANGED]}),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let failed = fx.deliveries(json_hook).await.remove(0);
    assert_eq!((failed.attempt, failed.status_code), (1, Some(500)));
    let (delivery_id, stored) = (failed.id, failed.payload.clone());
    let mut due: webhook_deliveries::ActiveModel = failed.into();
    due.next_attempt_at = Set(Some(chrono::Utc::now().into()));
    due.update(&fx.app.state.db).await.expect("make due");
    sweep(&fx).await;
    let res = fx
        .app
        .post_json_with_session(
            &format!(
                "{}/{json_hook}/deliveries/{delivery_id}/redeliver",
                fx.webhooks_path()
            ),
            serde_json::json!({}),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    sweep(&fx).await;

    let rows = fx.deliveries(json_hook).await;
    assert_eq!(rows.len(), 2, "手動再送は別の行");
    assert!(
        rows.iter().all(|row| {
            row.event == READY && row.payload == stored && row.delivered_at.is_some()
        })
    );
    let requests = json_server.received_requests().await.expect("json");
    assert_eq!(requests.len(), 3);
    for request in &requests {
        assert_eq!(request.headers["x-task-event"], READY);
        assert_eq!(
            request.headers["x-task-signature"],
            service::webhooks::sign(SECRET, &request.body).as_str()
        );
        let body: serde_json::Value = serde_json::from_slice(&request.body).expect("json");
        assert_eq!(body, stored);
        assert_eq!(body["event"], READY);
        assert_eq!(body["fixed_count"], 3);
        assert_eq!(
            body["actor"]["id"],
            member.id.to_string(),
            "共通の actor は id つきの object"
        );
        let raw = body.to_string();
        assert!(!raw.contains(&owner_discord));
        assert!(others.iter().all(|(_, id)| !raw.contains(id)));
    }
}
