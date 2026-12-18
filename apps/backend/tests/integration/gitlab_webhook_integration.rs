//! GitLab の Webhook の受け口（`POST /v1/gitlab/webhook/{integration_id}`、TASK-211）。
//!
//! 署名（`webhook-signature`）と `webhook-timestamp` を、本文を読む前に検める。署名は連携ごとの
//! 鍵（`whsec_`）で、試験の中で独立に計算する（受け口の実装とは別に HMAC を組む）。
//! `X-Gitlab-Token` は見ない。

use crate::common::{TEST_OAUTH_ENCRYPTION_KEY, TestApp, TestTenantProject};
use crate::forge_commit_links_integration::{queued_jobs, unique_installation_id};
use base64::{Engine, engine::general_purpose::STANDARD};
use entity::forge_integrations;
use hmac::{Hmac, KeyInit, Mac};
use reqwest::StatusCode;
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use sha2::Sha256;
use uuid::Uuid;

const HOST_URL: &str = "https://gitlab.example.com/gitlab";
const KEY_BYTES: [u8; 32] = [7u8; 32];
/// 連携行の GitLab の project id（配信の `project.id` と合わせる）
const REPO_ID: i64 = 4242;

fn whsec() -> String {
    format!("whsec_{}", STANDARD.encode(KEY_BYTES))
}

/// `v1,{base64(hmac_sha256(key, "{id}.{timestamp}.{body}"))}`
fn sign_with(key: &[u8], id: &str, timestamp: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("hmac key");
    mac.update(id.as_bytes());
    mac.update(b".");
    mac.update(timestamp.as_bytes());
    mac.update(b".");
    mac.update(body);
    format!("v1,{}", STANDARD.encode(mac.finalize().into_bytes()))
}

fn sign(id: &str, timestamp: &str, body: &[u8]) -> String {
    sign_with(&KEY_BYTES, id, timestamp, body)
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

struct Fx {
    app: TestApp,
    tp: TestTenantProject,
    row: forge_integrations::Model,
}

async fn setup() -> Fx {
    let app = TestApp::new_with_gitlab(HOST_URL).await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let row = connect_row(&app, tp.project_id, owner.id).await;
    Fx { app, tp, row }
}

/// GitLab の連携行を入れ、Webhook の署名の token を暗号化して持たせる。
async fn connect_row(app: &TestApp, project_id: Uuid, owner: Uuid) -> forge_integrations::Model {
    let row = crate::common::insert_gitlab_integration(
        &app.state.db,
        project_id,
        HOST_URL,
        "group/sub",
        "app",
        REPO_ID,
        owner,
    )
    .await;
    let mut active: forge_integrations::ActiveModel = row.into();
    active.webhook_secret_enc = Set(Some(
        auth_core::crypto::encrypt_token(TEST_OAUTH_ENCRYPTION_KEY, &whsec()).expect("encrypt"),
    ));
    active.update(&app.state.db).await.expect("set secret")
}

struct Delivery<'a> {
    id: String,
    timestamp: String,
    signature: Option<String>,
    body: Vec<u8>,
    extra: Vec<(&'a str, String)>,
}

impl<'a> Delivery<'a> {
    /// 正しく署名した配信（時刻は今）。
    fn signed(body: &[u8]) -> Self {
        let id = Uuid::new_v4().to_string();
        let timestamp = now().to_string();
        let signature = Some(sign(&id, &timestamp, body));
        Self {
            id,
            timestamp,
            signature,
            body: body.to_vec(),
            extra: vec![("X-Gitlab-Event", "Push Hook".into())],
        }
    }

    fn at(mut self, timestamp: i64) -> Self {
        self.timestamp = timestamp.to_string();
        self.signature = Some(sign(&self.id, &self.timestamp, &self.body));
        self
    }

    fn with_signature(mut self, signature: &str) -> Self {
        self.signature = Some(signature.to_string());
        self
    }

    fn header(mut self, name: &'a str, value: &str) -> Self {
        self.extra.push((name, value.to_string()));
        self
    }
}

async fn send(app: &TestApp, integration_id: Uuid, delivery: &Delivery<'_>) -> reqwest::Response {
    let mut request = app
        .client()
        .post(format!(
            "{}/v1/gitlab/webhook/{integration_id}",
            app.base_url()
        ))
        .header("content-type", "application/json")
        .header("webhook-id", &delivery.id)
        .header("webhook-timestamp", &delivery.timestamp)
        .body(delivery.body.clone());
    if let Some(signature) = &delivery.signature {
        request = request.header("webhook-signature", signature);
    }
    for (name, value) in &delivery.extra {
        request = request.header(*name, value);
    }
    request.send().await.expect("send webhook")
}

/// 取り込まれる配信（コミット 1 件の push）。
const BODY: &[u8] = br#"{"object_kind":"push","ref":"refs/heads/main",
"before":"95790bf891e76fee5e1747ab589903a6a1f80f22","after":"da1560886d4f094c3e6c9ef40349f7d38b5d27d7",
"project":{"id":4242,"path_with_namespace":"group/sub/app"},"total_commits_count":1,
"commits":[{"id":"da1560886d4f094c3e6c9ef40349f7d38b5d27d7","message":"fixed readme",
"timestamp":"2012-01-03T23:36:29+02:00","author":{"name":"GitLab dev user"}}]}"#;

#[tokio::test]
async fn a_valid_signature_queues_one_normalized_job_without_the_body() {
    let fx = setup().await;
    let delivery = Delivery::signed(BODY);
    let res = send(&fx.app, fx.row.id, &delivery).await;
    assert_eq!(res.status(), StatusCode::OK);

    let jobs = queued_jobs(&fx.app, fx.tp.project_id).await;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].integration_id, fx.row.id);
    assert_eq!(jobs[0].event, "gitlab:Push Hook");
    assert_eq!(jobs[0].delivery_id.as_deref(), Some(delivery.id.as_str()));
    // 本文はジョブに残さず、正規化したイベントだけを積む
    assert!(jobs[0].payload.is_null());
    assert!(matches!(
        jobs[0].forge_event,
        Some(service::forge::events::ForgeEvent::Push { .. })
    ));
}

#[tokio::test]
async fn a_signed_body_that_cannot_be_read_is_answered_200_and_dropped() {
    let fx = setup().await;
    // 4xx を返し続けると GitLab が Webhook を止めるので、読めない本文も 200
    let other_project = String::from_utf8(BODY.to_vec())
        .unwrap()
        .replace("\"id\":4242", "\"id\":4243");
    for body in [
        b"\xff\xfe not json".to_vec(),
        br#"{"object_kind":"push"}"#.to_vec(),
        // 別のプロジェクトの配信は、この連携に取り込まない
        other_project.into_bytes(),
        br#"{"object_kind":"issue","project":{"id":4242,"path_with_namespace":"group/sub/app"}}"#
            .to_vec(),
    ] {
        let res = send(&fx.app, fx.row.id, &Delivery::signed(&body)).await;
        assert_eq!(res.status(), StatusCode::OK);
    }
    assert!(queued_jobs(&fx.app, fx.tp.project_id).await.is_empty());
}

#[tokio::test]
async fn an_unsigned_or_wrongly_signed_body_is_refused_before_it_is_read() {
    let fx = setup().await;
    // 壊れた JSON でも 400 でなく 401（署名より先に parse していない）
    let bad = b"{ this is not json";
    let wrong_key = sign_with(&[9u8; 32], "x", "1", bad);
    let cases: Vec<(&str, Delivery<'_>)> = vec![
        (
            "署名が別の鍵",
            Delivery::signed(bad).with_signature(&wrong_key),
        ),
        (
            "署名の本文が違う",
            Delivery::signed(bad).with_signature(&sign("x", "1", BODY)),
        ),
        (
            "v1 でない版",
            Delivery::signed(bad).with_signature("v2,AAAA"),
        ),
        (
            "base64 でない",
            Delivery::signed(bad).with_signature("v1,***"),
        ),
    ];
    for (name, delivery) in cases {
        let res = send(&fx.app, fx.row.id, &delivery).await;
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{name}");
    }
    // 署名のヘッダーが無い
    let mut unsigned = Delivery::signed(BODY);
    unsigned.signature = None;
    assert_eq!(
        send(&fx.app, fx.row.id, &unsigned).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert!(queued_jobs(&fx.app, fx.tp.project_id).await.is_empty());
}

#[tokio::test]
async fn any_one_of_several_space_separated_signatures_is_enough() {
    let fx = setup().await;
    let d = Delivery::signed(BODY);
    let good = d.signature.clone().expect("signature");
    let stale = sign_with(&[1u8; 32], &d.id, &d.timestamp, BODY);

    // 鍵の更新の間は、古い鍵と新しい鍵の署名が並ぶ。合うものが後ろにあっても通る
    let both = format!("{stale} {good}");
    assert_eq!(
        send(&fx.app, fx.row.id, &d.with_signature(&both))
            .await
            .status(),
        StatusCode::OK
    );
    // どれも合わなければ通らない
    let d = Delivery::signed(BODY);
    let none = format!("{stale} {stale}");
    assert_eq!(
        send(&fx.app, fx.row.id, &d.with_signature(&none))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn the_timestamp_tolerance_is_300_seconds_in_both_directions() {
    let fx = setup().await;
    for (offset, expected) in [
        (-290i64, StatusCode::OK),
        (290, StatusCode::OK),
        (-310, StatusCode::UNAUTHORIZED),
        (310, StatusCode::UNAUTHORIZED),
        (-86_400, StatusCode::UNAUTHORIZED),
    ] {
        let d = Delivery::signed(BODY).at(now() + offset);
        assert_eq!(
            send(&fx.app, fx.row.id, &d).await.status(),
            expected,
            "offset {offset}"
        );
    }
    // 秒の整数でない時刻
    for bad in ["abc", "-1", "1.5", "+5"] {
        let mut d = Delivery::signed(BODY);
        d.timestamp = bad.into();
        d.signature = Some(sign(&d.id, bad, BODY));
        assert_eq!(
            send(&fx.app, fx.row.id, &d).await.status(),
            StatusCode::UNAUTHORIZED,
            "timestamp {bad}"
        );
    }
    assert_eq!(queued_jobs(&fx.app, fx.tp.project_id).await.len(), 2);
}

#[tokio::test]
async fn a_duplicate_webhook_id_is_answered_200_and_queued_once() {
    let fx = setup().await;
    let d = Delivery::signed(BODY);
    assert_eq!(send(&fx.app, fx.row.id, &d).await.status(), StatusCode::OK);
    assert_eq!(send(&fx.app, fx.row.id, &d).await.status(), StatusCode::OK);
    assert_eq!(queued_jobs(&fx.app, fx.tp.project_id).await.len(), 1);

    // 別の配信（別の webhook-id）は積まれる
    let other = Delivery::signed(BODY);
    assert_eq!(
        send(&fx.app, fx.row.id, &other).await.status(),
        StatusCode::OK
    );
    assert_eq!(queued_jobs(&fx.app, fx.tp.project_id).await.len(), 2);

    // 鍵は `{integration_id}:{webhook-id}`。同じ webhook-id でも別の連携なら別の配信
    let owner2 = fx.app.insert_user(false, false).await;
    let tp2 = fx.app.insert_tenant_project(owner2.id).await;
    let row2 = connect_row(&fx.app, tp2.project_id, owner2.id).await;
    assert_eq!(send(&fx.app, row2.id, &d).await.status(), StatusCode::OK);
    assert_eq!(queued_jobs(&fx.app, tp2.project_id).await.len(), 1);
}

#[tokio::test]
async fn x_gitlab_token_is_ignored() {
    let fx = setup().await;
    // 合う署名があれば、旧い X-Gitlab-Token が何でも通る
    let d = Delivery::signed(BODY).header("X-Gitlab-Token", "wrong-secret");
    assert_eq!(send(&fx.app, fx.row.id, &d).await.status(), StatusCode::OK);
    // 署名が合わなければ、X-Gitlab-Token が何であっても通らない（鍵の `whsec_` を送っても）
    let d = Delivery::signed(BODY)
        .header("X-Gitlab-Token", &whsec())
        .with_signature("v1,AAAA");
    assert_eq!(
        send(&fx.app, fx.row.id, &d).await.status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn header_sizes_are_limited() {
    let fx = setup().await;
    // 署名のヘッダーは 512 バイトまで（候補を並べて HMAC を何十回も走らせる入力を通さない）
    let mut d = Delivery::signed(BODY);
    let good = d.signature.clone().expect("signature");
    let padding = vec![good.clone(); 20].join(" ");
    assert!(padding.len() > 512);
    d.signature = Some(padding);
    assert_eq!(
        send(&fx.app, fx.row.id, &d).await.status(),
        StatusCode::BAD_REQUEST
    );
    // 10 個ほど並ぶ余裕は通る
    let mut d = Delivery::signed(BODY);
    let good = d.signature.clone().expect("signature");
    let wrong = sign_with(&[3u8; 32], "x", "1", b"");
    d.signature = Some(format!("{} {good}", vec![wrong; 5].join(" ")));
    assert!(d.signature.as_ref().unwrap().len() <= 512);
    assert_eq!(send(&fx.app, fx.row.id, &d).await.status(), StatusCode::OK);

    // webhook-id は 128 バイトまで、webhook-timestamp は 20 バイトまで
    let mut d = Delivery::signed(BODY);
    d.id = "i".repeat(129);
    d.signature = Some(sign(&d.id, &d.timestamp, BODY));
    assert_eq!(
        send(&fx.app, fx.row.id, &d).await.status(),
        StatusCode::BAD_REQUEST
    );
    let mut d = Delivery::signed(BODY);
    d.timestamp = "1".repeat(21);
    d.signature = Some(sign(&d.id, &d.timestamp, BODY));
    assert_eq!(
        send(&fx.app, fx.row.id, &d).await.status(),
        StatusCode::BAD_REQUEST
    );
    // 空の値
    let mut d = Delivery::signed(BODY);
    d.signature = Some(String::new());
    assert_eq!(
        send(&fx.app, fx.row.id, &d).await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(queued_jobs(&fx.app, fx.tp.project_id).await.len(), 1);
}

#[tokio::test]
async fn the_body_is_limited_to_2_mib_before_anything_else() {
    let fx = setup().await;
    // 上限ちょうどは通る
    let mut at_limit = BODY.to_vec();
    at_limit.resize(2 * 1024 * 1024, b' ');
    assert_eq!(
        send(&fx.app, fx.row.id, &Delivery::signed(&at_limit))
            .await
            .status(),
        StatusCode::OK
    );
    // 超えれば、署名が合っていても 413
    let mut over = BODY.to_vec();
    over.resize(2 * 1024 * 1024 + 1, b' ');
    assert_eq!(
        send(&fx.app, fx.row.id, &Delivery::signed(&over))
            .await
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(queued_jobs(&fx.app, fx.tp.project_id).await.len(), 1);
}

#[tokio::test]
async fn an_unknown_or_non_gitlab_integration_is_404() {
    let fx = setup().await;
    let d = Delivery::signed(BODY);
    assert_eq!(
        send(&fx.app, Uuid::new_v4(), &d).await.status(),
        StatusCode::NOT_FOUND
    );

    // GitHub・Forgejo の連携行の id へ送っても 404（署名の検めまで進まない）
    let gh_project = fx.app.insert_tenant_project(fx.row.created_by).await;
    let github = crate::common::insert_github_integration(
        &fx.app.state.db,
        gh_project.project_id,
        unique_installation_id(),
        "o",
        "n",
        fx.row.created_by,
    )
    .await;
    assert_eq!(
        send(&fx.app, github.id, &d).await.status(),
        StatusCode::NOT_FOUND
    );
    let owner = fx.app.insert_user(false, false).await;
    let other = fx.app.insert_tenant_project(owner.id).await;
    let forgejo = crate::common::insert_forgejo_integration(
        &fx.app.state.db,
        other.project_id,
        "https://code.example.com",
        "o",
        "n",
        5,
        owner.id,
    )
    .await;
    assert_eq!(
        send(&fx.app, forgejo.id, &d).await.status(),
        StatusCode::NOT_FOUND
    );
    // 連携を解除した後の配信も 404
    let gone = fx.row.id;
    forge_integrations::Entity::delete_by_id(gone)
        .exec(&fx.app.state.db)
        .await
        .expect("delete row");
    assert_eq!(
        send(&fx.app, gone, &d).await.status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn the_receiver_is_404_when_gitlab_is_not_configured() {
    let app = TestApp::new().await;
    let d = Delivery::signed(BODY);
    assert_eq!(
        send(&app, Uuid::new_v4(), &d).await.status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn refusals_say_nothing_about_why() {
    let fx = setup().await;
    let a = send(&fx.app, fx.row.id, &Delivery::signed(BODY).at(now() - 3600)).await;
    let b = send(
        &fx.app,
        fx.row.id,
        &Delivery::signed(BODY).with_signature("v1,AAAA"),
    )
    .await;
    assert_eq!(a.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(b.status(), StatusCode::UNAUTHORIZED);
    // 時刻の誤りと署名の誤りは、応答では区別できない
    let (ta, tb) = (a.text().await.unwrap(), b.text().await.unwrap());
    assert_eq!(ta, tb);
    assert!(!ta.contains("whsec_"));
}
