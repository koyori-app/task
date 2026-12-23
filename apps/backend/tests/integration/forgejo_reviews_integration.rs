//! Forgejo の PR への要約コメントと、レビュワー本人の名義の承認・変更要求（TASK-667）。
//!
//! 要約コメントはインスタンスの Bot（`Authorization: token`）が書き、承認・変更要求は
//! レビュワーが Forgejo の OAuth で保存したトークン（`Authorization: Bearer`）で出す。
//! mock は資格情報の種別が違う要求に `401` を返すので、取り違えると試験が落ちる。

use crate::common::forgejo::{FORGEJO_USER_TOKEN, ForgejoMock, authorization, bot_auth, user_auth};
use crate::common::{TEST_OAUTH_ENCRYPTION_KEY, TestApp, TestTenantProject};
use crate::forge_commit_links_integration::job_state;
use apalis::prelude::Data;
use axum::http::StatusCode;
use entity::oauth_connections;
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{Value, json};
use uuid::Uuid;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, ResponseTemplate};

const OWNER: &str = "org";
const NAME: &str = "app";
const REPO_ID: i64 = 7001;
const PR: i32 = 10;
const BOT_ID: i64 = 900;
const REVIEWER_FORGEJO_ID: i64 = 501;
const COMMENT_ID: i64 = 55;
/// ラウンドが見た commit。PR の head と揃えると「鮮度あり」になる
const HEAD: &str = "1111111111111111111111111111111111111111";
const LATER_HEAD: &str = "2222222222222222222222222222222222222222";

struct Fixture {
    app: TestApp,
    reviewer: Uuid,
    tp: TestTenantProject,
    host_url: String,
}

fn host_url(app: &TestApp) -> String {
    app.state
        .settings
        .forgejo
        .as_ref()
        .expect("forgejo")
        .instances[0]
        .url
        .clone()
}

fn pr_json(author_id: i64, head: &str) -> Value {
    json!({
        "number": PR,
        "title": "feat: Forgejo の要約",
        "body": "",
        "user": { "id": author_id, "login": format!("user-{author_id}") },
        "state": "open",
        "draft": false,
        "merged": false,
        "merged_at": null,
        "head": { "ref": "feat", "sha": head },
        "base": { "ref": "main", "sha": "0000000000000000000000000000000000000000" },
        "html_url": "https://example.invalid/pulls/10",
        "updated_at": "2026-12-07T00:00:00Z",
    })
}

/// Bot の口（自分の ID・PR・要約コメント）を張る。PR の作者は `author_id`。
async fn mount_bot(fj: &ForgejoMock, author_id: i64) {
    Mock::given(method("GET"))
        .and(path(fj.api("/user")))
        .and(header("authorization", bot_auth().as_str()))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "id": BOT_ID, "login": "task-bot" })),
        )
        .mount(&fj.server)
        .await;
    // 判定に使った後で head が進んでも、送る commit_id は判定した値のまま
    Mock::given(method("GET"))
        .and(path(fj.api(&format!("/repos/{OWNER}/{NAME}/pulls/{PR}"))))
        .and(header("authorization", bot_auth().as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(pr_json(author_id, HEAD)))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&fj.server)
        .await;
    Mock::given(method("GET"))
        .and(path(fj.api(&format!("/repos/{OWNER}/{NAME}/pulls/{PR}"))))
        .and(header("authorization", bot_auth().as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(pr_json(author_id, LATER_HEAD)))
        .mount(&fj.server)
        .await;
    Mock::given(method("GET"))
        .and(path(
            fj.api(&format!("/repos/{OWNER}/{NAME}/issues/{PR}/comments")),
        ))
        .and(header("authorization", bot_auth().as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 1, "body": "koyori-review-summary", "user": { "id": 77, "login": "someone" } }
        ])))
        .mount(&fj.server)
        .await;
    Mock::given(method("POST"))
        .and(path(
            fj.api(&format!("/repos/{OWNER}/{NAME}/issues/{PR}/comments")),
        ))
        .and(header("authorization", bot_auth().as_str()))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": COMMENT_ID, "body": "", "user": { "id": BOT_ID, "login": "task-bot" }
        })))
        .mount(&fj.server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(fj.api(&format!(
            "/repos/{OWNER}/{NAME}/issues/comments/{COMMENT_ID}"
        ))))
        .and(header("authorization", bot_auth().as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": COMMENT_ID, "body": "", "user": { "id": BOT_ID, "login": "task-bot" }
        })))
        .mount(&fj.server)
        .await;
}

fn reviews_path(fj: &ForgejoMock) -> String {
    fj.api(&format!("/repos/{OWNER}/{NAME}/pulls/{PR}/reviews"))
}

/// レビュー一覧（GET）と投稿（POST）。投稿の応答の `state` は `posted_state` が
/// 決める（`None` なら本物と同じく、`APPROVE` は保留、ほかは送った `event` のまま）。
///
/// 一覧はレビュワー（承認・変更要求の前の走査）と Bot（再レビュー待ち）の両方に答え、
/// 本物と同じく 50 件ずつのページに分けて合計を `X-Total-Count` に載せる。
async fn mount_reviews(fj: &ForgejoMock, existing: Value, posted: Option<(u16, &'static str)>) {
    let all = existing.as_array().cloned().unwrap_or_default();
    let mut pages: Vec<Vec<Value>> = all.chunks(50).map(<[Value]>::to_vec).collect();
    if pages.is_empty() {
        pages.push(Vec::new());
    }
    for auth in [user_auth(), bot_auth()] {
        for (i, items) in pages.iter().enumerate() {
            Mock::given(method("GET"))
                .and(path(reviews_path(fj)))
                .and(query_param("page", (i + 1).to_string()))
                .and(header("authorization", auth.as_str()))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("x-total-count", all.len().to_string())
                        .set_body_json(items),
                )
                .mount(&fj.server)
                .await;
        }
        // 範囲外のページは本物と同じく空配列
        Mock::given(method("GET"))
            .and(path(reviews_path(fj)))
            .and(header("authorization", auth.as_str()))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-total-count", all.len().to_string())
                    .set_body_json(json!([])),
            )
            .with_priority(10)
            .mount(&fj.server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path(reviews_path(fj)))
        .and(header("authorization", user_auth().as_str()))
        .respond_with(move |req: &wiremock::Request| {
            let sent: Value = serde_json::from_slice(&req.body).unwrap_or_default();
            let (status, state) = match posted {
                Some((status, state)) => (status, state.to_string()),
                None => match sent["event"].as_str() {
                    Some("APPROVE") => (200, "PENDING".to_string()),
                    Some(event) => (200, event.to_string()),
                    None => (422, String::new()),
                },
            };
            ResponseTemplate::new(status).set_body_json(json!({
                "id": 3000,
                "state": state,
                "dismissed": false,
                "user": { "id": REVIEWER_FORGEJO_ID, "login": "reviewer" },
                "commit_id": sent["commit_id"],
            }))
        })
        .mount(&fj.server)
        .await;
}

async fn setup(fj: &ForgejoMock) -> Fixture {
    let mut app = TestApp::new_with_forgejo(&fj.url).await;
    let user = app.insert_user_default().await;
    let tp = app.insert_tenant_project(user.id).await;
    let host_url = host_url(&app);
    crate::common::insert_forgejo_integration(
        &app.state.db,
        tp.project_id,
        &host_url,
        OWNER,
        NAME,
        REPO_ID,
        user.id,
    )
    .await;
    app.reset_session_client();
    app.login_session_no_content(&user.email, &user.password)
        .await;
    Fixture {
        app,
        reviewer: user.id,
        tp,
        host_url,
    }
}

/// サインイン・連携で保存されるのと同じ `oauth_connections` の行を入れる。
async fn link_forgejo(fx: &Fixture, access_token: &str, expires_in_secs: i64) {
    let enc = |plain: &str| {
        auth_core::crypto::encrypt_token(TEST_OAUTH_ENCRYPTION_KEY, plain).expect("encrypt")
    };
    oauth_connections::ActiveModel {
        id: Set(Uuid::new_v4()),
        user_id: Set(fx.reviewer),
        provider: Set(service::oauth::FORGEJO_PROVIDER.into()),
        provider_user_id: Set(REVIEWER_FORGEJO_ID.to_string()),
        provider_login: Set(Some("reviewer".into())),
        instance_url: Set(Some(fx.host_url.clone())),
        access_token_enc: Set(Some(enc(access_token))),
        refresh_token_enc: Set(Some(enc("refresh-1"))),
        token_expires_at: Set(Some(
            (chrono::Utc::now() + chrono::Duration::seconds(expires_in_secs)).into(),
        )),
        created_at: Set(chrono::Utc::now().into()),
        updated_at: Set(chrono::Utc::now().into()),
        ..Default::default()
    }
    .insert(&fx.app.state.db)
    .await
    .expect("insert forgejo connection");
}

async fn submit_round(fx: &Fixture, severity: &str) {
    let res = fx
        .app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/reviews",
                fx.tp.tenant_id, fx.tp.project_id
            ),
            json!({
                "pr_number": PR,
                "head_sha": HEAD,
                "summary": "総評 @all @group/sub",
                "findings": [{ "severity": severity, "title": "指摘", "body": "本文" }],
            }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
}

async fn run_job(fx: &Fixture) -> Result<(), apalis::prelude::BoxDynError> {
    job::review_summary::process(
        job::ReviewSummaryJob {
            project_id: fx.tp.project_id,
            pr_number: PR,
            repo_owner: OWNER.into(),
            repo_name: NAME.into(),
            host: "forgejo".into(),
            host_url: fx.host_url.clone(),
        },
        Data::new(job_state(&fx.app)),
    )
    .await
}

/// 投稿されたレビューの (本文, Authorization)。
async fn posted_reviews(fj: &ForgejoMock) -> Vec<(Value, String)> {
    fj.requests("POST", &reviews_path(fj))
        .await
        .iter()
        .map(|r| {
            (
                serde_json::from_slice(&r.body).expect("review json"),
                authorization(r),
            )
        })
        .collect()
}

/// マージ可の PR は、Bot が要約コメントを書き、レビュワー本人のトークンで判定した head を
/// `APPROVED` で承認する。2 回目は控えたコメントを編集し、作り直さない。
#[tokio::test]
async fn bot_writes_the_summary_and_the_reviewer_approves_the_judged_head() {
    let fj = ForgejoMock::start().await;
    mount_bot(&fj, 9999).await;
    mount_reviews(&fj, json!([]), None).await;
    let fx = setup(&fj).await;
    link_forgejo(&fx, FORGEJO_USER_TOKEN, 3600).await;
    submit_round(&fx, "low").await;
    let marker = service::github::pr_comments::summary_marker(fx.tp.project_id);
    // 第三者が本物のマーカーを書いたコメント。作成者が Bot でないので掴まない
    Mock::given(method("GET"))
        .and(path(
            fj.api(&format!("/repos/{OWNER}/{NAME}/issues/{PR}/comments")),
        ))
        .and(header("authorization", bot_auth().as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 1, "body": format!("{marker}\n偽の要約"), "user": { "id": 77, "login": "someone" } }
        ])))
        .with_priority(1)
        .mount(&fj.server)
        .await;

    run_job(&fx).await.expect("summary job");

    let comments = fj
        .requests(
            "POST",
            &fj.api(&format!("/repos/{OWNER}/{NAME}/issues/{PR}/comments")),
        )
        .await;
    assert_eq!(
        comments.len(),
        1,
        "第三者のマーカーは掴まず、要約を 1 本作る"
    );
    assert_eq!(authorization(&comments[0]), bot_auth());
    let body: Value = serde_json::from_slice(&comments[0].body).expect("comment json");
    assert!(body["body"].as_str().unwrap_or_default().contains(&marker));
    let sent = body["body"].as_str().unwrap_or_default();
    // 総評の @ はそのまま送る（GitLab の note と違い、通知の扱いは変えない）
    assert!(sent.contains("> 総評 @all @group/sub\n"), "{sent:?}");
    assert!(!sent.contains('\u{200B}'));

    let reviews = posted_reviews(&fj).await;
    assert_eq!(reviews.len(), 1);
    assert_eq!(reviews[0].0["event"], "APPROVED");
    assert_eq!(
        reviews[0].0["commit_id"], HEAD,
        "判定の後に head が進んでも、判定した commit を承認する"
    );
    assert_eq!(
        reviews[0].1,
        user_auth(),
        "Bot ではなくレビュワーのトークンで承認する"
    );

    // 2 回目: 控えたコメントを編集する。承認は済んでいるので重ねない
    fj.reset().await;
    mount_bot(&fj, 9999).await;
    mount_reviews(
        &fj,
        json!([{ "id": 3000, "state": "APPROVED", "dismissed": false,
                 "user": { "id": REVIEWER_FORGEJO_ID, "login": "reviewer" }, "commit_id": HEAD }]),
        None,
    )
    .await;
    run_job(&fx).await.expect("summary job again");
    let path = fj.api(&format!(
        "/repos/{OWNER}/{NAME}/issues/comments/{COMMENT_ID}"
    ));
    assert_eq!(fj.requests("PATCH", &path).await.len(), 1);
    assert!(
        fj.requests(
            "POST",
            &fj.api(&format!("/repos/{OWNER}/{NAME}/issues/{PR}/comments"))
        )
        .await
        .is_empty()
    );
    assert!(posted_reviews(&fj).await.is_empty());

    let reviewer = fx.reviewer;
    fx.app.cleanup_user(reviewer).await;
}

/// 期限の近いトークンは、リフレッシュトークンで更新してから承認し、回転したトークンを保存し直す。
#[tokio::test]
async fn an_expiring_reviewer_token_is_refreshed_and_rotated() {
    let fj = ForgejoMock::start().await;
    mount_bot(&fj, 9999).await;
    mount_reviews(&fj, json!([]), None).await;
    Mock::given(method("POST"))
        .and(path("/git/login/oauth/access_token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": FORGEJO_USER_TOKEN,
            "token_type": "bearer",
            "refresh_token": "refresh-2",
            "expires_in": 3600,
        })))
        .mount(&fj.server)
        .await;
    let fx = setup(&fj).await;
    link_forgejo(&fx, "stale-token", 10).await;
    submit_round(&fx, "low").await;

    run_job(&fx).await.expect("summary job");

    let token_requests = fj.requests("POST", "/git/login/oauth/access_token").await;
    assert_eq!(token_requests.len(), 1);
    let form = String::from_utf8_lossy(&token_requests[0].body).to_string();
    assert!(form.contains("grant_type=refresh_token"), "{form}");
    assert!(form.contains("refresh_token=refresh-1"), "{form}");

    let reviews = posted_reviews(&fj).await;
    assert_eq!(reviews.len(), 1);
    assert_eq!(reviews[0].1, user_auth(), "更新後のトークンで承認する");

    let row = oauth_connections::Entity::find()
        .filter(oauth_connections::Column::UserId.eq(fx.reviewer))
        .filter(oauth_connections::Column::Provider.eq(service::oauth::FORGEJO_PROVIDER))
        .one(&fx.app.state.db)
        .await
        .expect("load connection")
        .expect("connection");
    let dec = |enc: Option<String>| {
        auth_core::crypto::decrypt_token(TEST_OAUTH_ENCRYPTION_KEY, &enc.expect("token"))
            .expect("decrypt")
    };
    assert_eq!(dec(row.access_token_enc), FORGEJO_USER_TOKEN);
    assert_eq!(dec(row.refresh_token_enc), "refresh-2");

    let reviewer = fx.reviewer;
    fx.app.cleanup_user(reviewer).await;
}

/// 承認済みの head に High の指摘が出ると、本人の名義で `REQUEST_CHANGES` を出して取り消す
/// （本文に目印）。人が取り下げた承認（`dismissed: true`）は取り消さない。
#[tokio::test]
async fn a_blocking_finding_revokes_the_approval_but_not_a_dismissed_one() {
    for (dismissed, expected) in [(false, 1), (true, 0)] {
        let fj = ForgejoMock::start().await;
        mount_bot(&fj, 9999).await;
        mount_reviews(
            &fj,
            json!([{ "id": 3000, "state": "APPROVED", "dismissed": dismissed,
                     "user": { "id": REVIEWER_FORGEJO_ID, "login": "reviewer" }, "commit_id": HEAD }]),
            None,
        )
        .await;
        let fx = setup(&fj).await;
        link_forgejo(&fx, FORGEJO_USER_TOKEN, 3600).await;
        submit_round(&fx, "high").await;

        run_job(&fx).await.expect("summary job");

        let reviews = posted_reviews(&fj).await;
        assert_eq!(reviews.len(), expected, "dismissed = {dismissed}");
        if let Some((sent, auth)) = reviews.first() {
            assert_eq!(sent["event"], "REQUEST_CHANGES");
            assert_eq!(sent["commit_id"], HEAD);
            let marker = service::github::pr_comments::revoke_marker(fx.tp.project_id);
            assert!(sent["body"].as_str().unwrap_or_default().contains(&marker));
            assert_eq!(*auth, user_auth());
        }

        let reviewer = fx.reviewer;
        fx.app.cleanup_user(reviewer).await;
    }
}

/// 承認していない人でも、自分のラウンドに High が残っていれば変更を求める。
#[tokio::test]
async fn a_reviewer_with_blocking_findings_requests_changes() {
    let fj = ForgejoMock::start().await;
    mount_bot(&fj, 9999).await;
    mount_reviews(&fj, json!([]), None).await;
    let fx = setup(&fj).await;
    link_forgejo(&fx, FORGEJO_USER_TOKEN, 3600).await;
    submit_round(&fx, "high").await;

    run_job(&fx).await.expect("summary job");

    let reviews = posted_reviews(&fj).await;
    assert_eq!(reviews.len(), 1);
    assert_eq!(reviews[0].0["event"], "REQUEST_CHANGES");

    let reviewer = fx.reviewer;
    fx.app.cleanup_user(reviewer).await;
}

/// 本人の自動レビュー設定を PATCH で変える。
async fn set_review_automation(fx: &Fixture, auto_approve: bool, auto_request_changes: bool) {
    let res = fx
        .app
        .patch_json_with_session(
            "/v1/auth/me",
            json!({
                "review_auto_approve": auto_approve,
                "review_auto_request_changes": auto_request_changes,
            }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
}

/// Forgejo でも 2 つのスイッチが本人の承認・変更要求をそれぞれ止める。
/// 両方 OFF でも Bot の要約コメントは残る。
#[tokio::test]
async fn review_automation_switches_apply_to_forgejo() {
    for (case, auto_approve, auto_request_changes, severity, expected_event) in [
        ("承認だけ OFF・マージ可", false, true, "low", None),
        (
            "承認だけ OFF・High",
            false,
            true,
            "high",
            Some("REQUEST_CHANGES"),
        ),
        (
            "変更要求だけ OFF・マージ可",
            true,
            false,
            "low",
            Some("APPROVED"),
        ),
        ("変更要求だけ OFF・High", true, false, "high", None),
        ("両方 OFF・マージ可", false, false, "low", None),
        ("両方 OFF・High", false, false, "high", None),
    ] {
        let fj = ForgejoMock::start().await;
        mount_bot(&fj, 9999).await;
        mount_reviews(&fj, json!([]), None).await;
        let fx = setup(&fj).await;
        link_forgejo(&fx, FORGEJO_USER_TOKEN, 3600).await;
        set_review_automation(&fx, auto_approve, auto_request_changes).await;
        submit_round(&fx, severity).await;

        run_job(&fx).await.expect("summary job");

        let reviews = posted_reviews(&fj).await;
        match expected_event {
            Some(event) => {
                assert_eq!(reviews.len(), 1, "{case}");
                assert_eq!(reviews[0].0["event"], event, "{case}");
                assert_eq!(reviews[0].1, user_auth(), "{case}");
            }
            None => assert!(reviews.is_empty(), "{case}"),
        }
        let comments = fj
            .requests(
                "POST",
                &fj.api(&format!("/repos/{OWNER}/{NAME}/issues/{PR}/comments")),
            )
            .await;
        assert_eq!(comments.len(), 1, "{case}: 要約コメントは残る");

        let reviewer = fx.reviewer;
        fx.app.cleanup_user(reviewer).await;
    }
}

/// 投稿したレビューが承認として記録されなかった（保留になった）ら、ジョブを失敗にして再試行させる。
#[tokio::test]
async fn an_approval_recorded_as_pending_fails_the_job() {
    let fj = ForgejoMock::start().await;
    mount_bot(&fj, 9999).await;
    mount_reviews(&fj, json!([]), Some((200, "PENDING"))).await;
    let fx = setup(&fj).await;
    link_forgejo(&fx, FORGEJO_USER_TOKEN, 3600).await;
    submit_round(&fx, "low").await;

    let result = run_job(&fx).await;
    assert!(result.is_err(), "保留のレビューは失敗として再試行する");
    // 要約コメントは先に出ている
    assert_eq!(
        fj.requests(
            "POST",
            &fj.api(&format!("/repos/{OWNER}/{NAME}/issues/{PR}/comments"))
        )
        .await
        .len(),
        1
    );

    let reviewer = fx.reviewer;
    fx.app.cleanup_user(reviewer).await;
}

/// Forgejo が `422` で拒む（PR 作者本人など）のは仕組みどおりなのでスキップし、ジョブは成功する。
/// 作者が本人と分かっていれば、承認も変更要求も試みない。
#[tokio::test]
async fn an_author_reviewer_and_a_422_are_skipped() {
    for (author, severity, posted) in [
        (9999, "low", 1),
        (9999, "high", 1),
        (REVIEWER_FORGEJO_ID, "low", 0),
        (REVIEWER_FORGEJO_ID, "high", 0),
    ] {
        let fj = ForgejoMock::start().await;
        mount_bot(&fj, author).await;
        mount_reviews(&fj, json!([]), Some((422, ""))).await;
        let fx = setup(&fj).await;
        link_forgejo(&fx, FORGEJO_USER_TOKEN, 3600).await;
        submit_round(&fx, severity).await;

        run_job(&fx).await.expect("422 でもジョブは成功する");
        assert_eq!(
            posted_reviews(&fj).await.len(),
            posted,
            "author = {author}, severity = {severity}"
        );

        let reviewer = fx.reviewer;
        fx.app.cleanup_user(reviewer).await;
    }
}

/// Forgejo を連携していないレビュワーの承認はスキップし、要約コメントは出る。
#[tokio::test]
async fn a_reviewer_without_forgejo_is_skipped() {
    let fj = ForgejoMock::start().await;
    mount_bot(&fj, 9999).await;
    mount_reviews(&fj, json!([]), None).await;
    let fx = setup(&fj).await;
    submit_round(&fx, "low").await;

    run_job(&fx).await.expect("summary job");

    assert!(posted_reviews(&fj).await.is_empty());
    assert_eq!(
        fj.requests(
            "POST",
            &fj.api(&format!("/repos/{OWNER}/{NAME}/issues/{PR}/comments"))
        )
        .await
        .len(),
        1
    );

    let reviewer = fx.reviewer;
    fx.app.cleanup_user(reviewer).await;
}

fn review_json(id: i64, user_id: i64, state: &str, body: &str) -> Value {
    json!({ "id": id, "state": state, "dismissed": false, "body": body,
            "user": { "id": user_id, "login": format!("user-{user_id}") }, "commit_id": HEAD })
}

/// 要約コメントの本文（最初の POST）。
async fn posted_summary(fj: &ForgejoMock) -> String {
    let comments = fj
        .requests(
            "POST",
            &fj.api(&format!("/repos/{OWNER}/{NAME}/issues/{PR}/comments")),
        )
        .await;
    let body: Value = serde_json::from_slice(&comments[0].body).expect("comment json");
    body["body"].as_str().unwrap_or_default().to_string()
}

/// task が取り消した承認は、マージ可に戻れば本人の名義で承認し直す。人が出した変更要求は
/// 上書きしない。本人の最後の決定は 50 件を越えた 2 ページ目にあり、そこまで読んで決める。
#[tokio::test]
async fn an_approval_revoked_by_task_is_restored_but_not_a_human_change_request() {
    for (by_task, expected) in [(true, 1), (false, 0)] {
        let fj = ForgejoMock::start().await;
        mount_bot(&fj, 9999).await;
        let fx = setup(&fj).await;
        link_forgejo(&fx, FORGEJO_USER_TOKEN, 3600).await;
        submit_round(&fx, "low").await;

        let marker = service::github::pr_comments::revoke_marker(fx.tp.project_id);
        let change_body = if by_task {
            format!("High の指摘があります\n{marker}")
        } else {
            "ここを直してください".to_string()
        };
        let mut reviews = vec![review_json(1, REVIEWER_FORGEJO_ID, "APPROVED", "")];
        reviews.extend((0..50).map(|i| review_json(100 + i, 600 + i, "COMMENT", "")));
        reviews.push(review_json(
            2,
            REVIEWER_FORGEJO_ID,
            "REQUEST_CHANGES",
            &change_body,
        ));
        mount_reviews(&fj, json!(reviews), None).await;

        run_job(&fx).await.expect("summary job");

        let posted = posted_reviews(&fj).await;
        assert_eq!(posted.len(), expected, "by_task = {by_task}");
        if let Some((sent, auth)) = posted.first() {
            assert_eq!(sent["event"], "APPROVED");
            assert_eq!(sent["commit_id"], HEAD);
            assert_eq!(*auth, user_auth());
        }

        let reviewer = fx.reviewer;
        fx.app.cleanup_user(reviewer).await;
    }
}

/// task が変更を求めた人が今の head にラウンドを出していなければ、要約は再レビュー待ちを出し、
/// 承認しない。人が出した変更要求では待たない（対照）。
#[tokio::test]
async fn a_reviewer_whose_approval_task_revoked_is_awaited() {
    for by_task in [true, false] {
        let fj = ForgejoMock::start().await;
        mount_bot(&fj, 9999).await;
        let fx = setup(&fj).await;
        link_forgejo(&fx, FORGEJO_USER_TOKEN, 3600).await;
        submit_round(&fx, "low").await;

        let marker = service::github::pr_comments::revoke_marker(fx.tp.project_id);
        let body = if by_task {
            marker
        } else {
            "ここを直してください".to_string()
        };
        mount_reviews(
            &fj,
            json!([review_json(1, 777, "REQUEST_CHANGES", &body)]),
            None,
        )
        .await;

        run_job(&fx).await.expect("summary job");

        let summary = posted_summary(&fj).await;
        assert_eq!(
            summary.contains("`user-777`"),
            by_task,
            "by_task = {by_task}: {summary}"
        );
        assert_eq!(
            posted_reviews(&fj).await.len(),
            usize::from(!by_task),
            "再レビュー待ちの間は承認しない"
        );

        let reviewer = fx.reviewer;
        fx.app.cleanup_user(reviewer).await;
    }
}

/// Forgejo の一時的な失敗（投稿の 503・トークン更新の 503）はジョブを失敗にして再試行させ、
/// 再実行では要約コメントを作り直さずに承認を出す。恒久的な失敗（403・更新の 400）はスキップする。
#[tokio::test]
async fn a_temporary_forgejo_failure_fails_the_job_but_a_permanent_one_does_not() {
    // (承認の投稿の状態, トークン更新の状態, 失敗するか)
    for (post_status, refresh_status, fails) in [
        (Some(503), None, true),
        (None, Some(503), true),
        (Some(403), None, false),
        (None, Some(400), false),
    ] {
        let fj = ForgejoMock::start().await;
        mount_bot(&fj, 9999).await;
        mount_reviews(&fj, json!([]), post_status.map(|s| (s, ""))).await;
        Mock::given(method("POST"))
            .and(path("/git/login/oauth/access_token"))
            .respond_with(ResponseTemplate::new(refresh_status.unwrap_or(500)))
            .mount(&fj.server)
            .await;
        let fx = setup(&fj).await;
        // トークン更新を試す場合だけ期限を近くする
        let expires_in = if refresh_status.is_some() { 10 } else { 3600 };
        link_forgejo(&fx, FORGEJO_USER_TOKEN, expires_in).await;
        submit_round(&fx, "low").await;

        let result = run_job(&fx).await;
        assert_eq!(
            result.is_err(),
            fails,
            "post = {post_status:?}, refresh = {refresh_status:?}"
        );

        if fails && post_status.is_some() {
            // 再実行: 控えたコメントを編集し、承認を出す
            fj.reset().await;
            mount_bot(&fj, 9999).await;
            mount_reviews(&fj, json!([]), None).await;
            run_job(&fx).await.expect("retried summary job");
            let comments = fj.api(&format!("/repos/{OWNER}/{NAME}/issues/{PR}/comments"));
            assert!(fj.requests("POST", &comments).await.is_empty());
            assert_eq!(posted_reviews(&fj).await.len(), 1);
        }

        let reviewer = fx.reviewer;
        fx.app.cleanup_user(reviewer).await;
    }
}

// ── 同じリポジトリを連携した、task の別のプロジェクト（TASK-756） ─────────────────────
//
// 承認・変更要求はレビュワー本人の名義で、ホストでは人ごとに最後の一件が効く。同じ人が二つの
// プロジェクトのレビュワーだと、プロジェクト A が出した変更要求を、指摘の無いプロジェクト B の
// 要約が承認で上書きしうる。承認する前に、他のプロジェクトの未解決の指摘の有無を確かめる。

mod other_projects {
    use super::*;
    use std::sync::{Arc, Mutex};

    type Store = Arc<Mutex<Vec<Value>>>;

    /// 本人の名義で出したレビューを控え、一覧にそのまま返す（一覧は Bot と本人の両方に答える）。
    async fn mount_stateful_reviews(fj: &ForgejoMock) -> Store {
        let store: Store = Arc::default();
        for auth in [user_auth(), bot_auth()] {
            let listed = store.clone();
            Mock::given(method("GET"))
                .and(path(reviews_path(fj)))
                .and(header("authorization", auth.as_str()))
                .respond_with(move |req: &wiremock::Request| {
                    let page = req
                        .url
                        .query_pairs()
                        .find(|(k, _)| k == "page")
                        .and_then(|(_, v)| v.parse::<usize>().ok())
                        .unwrap_or(1);
                    let all = listed.lock().expect("lock").clone();
                    let items = if page == 1 { all.clone() } else { Vec::new() };
                    ResponseTemplate::new(200)
                        .insert_header("x-total-count", all.len().to_string())
                        .set_body_json(items)
                })
                .mount(&fj.server)
                .await;
        }
        let posted = store.clone();
        Mock::given(method("POST"))
            .and(path(reviews_path(fj)))
            .and(header("authorization", user_auth().as_str()))
            .respond_with(move |req: &wiremock::Request| {
                let sent: Value = serde_json::from_slice(&req.body).unwrap_or_default();
                let state = match sent["event"].as_str() {
                    Some("APPROVED") => "APPROVED",
                    Some("REQUEST_CHANGES") => "REQUEST_CHANGES",
                    _ => return ResponseTemplate::new(422),
                };
                let mut reviews = posted.lock().expect("lock");
                let id = reviews.len() as i64 + 1;
                let review = json!({
                    "id": id, "state": state, "dismissed": false, "body": sent["body"],
                    "user": { "id": REVIEWER_FORGEJO_ID, "login": "reviewer" },
                    "commit_id": sent["commit_id"],
                });
                reviews.push(review.clone());
                ResponseTemplate::new(200).set_body_json(review)
            })
            .mount(&fj.server)
            .await;
        store
    }

    struct Two {
        fx: Fixture,
        a: TestTenantProject,
        store: Store,
    }

    /// 同じ人 U が所有する二つのプロジェクト。B（`fx.tp`）は `OWNER/NAME`、A は `other` の連携先
    /// （既定は同じリポジトリ）。U は Forgejo に連携済み。
    async fn setup_two(fj: &ForgejoMock, other: Option<(&str, &str, i64, Option<&str>)>) -> Two {
        // 要約のジョブを何度回しても PR の head は変わらない（`mount_bot` の既定は 2 回目から head が進む）
        Mock::given(method("GET"))
            .and(path(fj.api(&format!("/repos/{OWNER}/{NAME}/pulls/{PR}"))))
            .and(header("authorization", bot_auth().as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(pr_json(9999, HEAD)))
            .with_priority(1)
            .mount(&fj.server)
            .await;
        mount_bot(fj, 9999).await;
        let store = mount_stateful_reviews(fj).await;
        let fx = setup(fj).await;
        link_forgejo(&fx, FORGEJO_USER_TOKEN, 3600).await;
        let a = fx.app.insert_tenant_project(fx.reviewer).await;
        let (owner, name, repo_id, host) = other.unwrap_or((OWNER, NAME, REPO_ID, None));
        crate::common::insert_forgejo_integration(
            &fx.app.state.db,
            a.project_id,
            host.unwrap_or(&fx.host_url),
            owner,
            name,
            repo_id,
            fx.reviewer,
        )
        .await;
        Two { fx, a, store }
    }

    impl Two {
        async fn round(&self, tp: &TestTenantProject, pr: i32, head: &str, severity: &str) {
            let res = self
                .fx
                .app
                .post_json_with_session(
                    &format!(
                        "/v1/tenants/{}/projects/{}/reviews",
                        tp.tenant_id, tp.project_id
                    ),
                    json!({
                        "pr_number": pr,
                        "head_sha": head,
                        "summary": "総評",
                        "findings": [{ "severity": severity, "title": "指摘", "body": "本文" }],
                    }),
                )
                .await;
            assert_eq!(res.status(), StatusCode::CREATED);
        }

        async fn run(&self, tp: &TestTenantProject) {
            job::review_summary::process(
                job::ReviewSummaryJob {
                    project_id: tp.project_id,
                    pr_number: PR,
                    repo_owner: OWNER.into(),
                    repo_name: NAME.into(),
                    host: "forgejo".into(),
                    host_url: self.fx.host_url.clone(),
                },
                Data::new(job_state(&self.fx.app)),
            )
            .await
            .expect("summary job");
        }

        fn states(&self) -> Vec<String> {
            self.store
                .lock()
                .expect("lock")
                .iter()
                .map(|r| r["state"].as_str().unwrap_or_default().to_string())
                .collect()
        }

        async fn resolve_findings(&self, project_id: Uuid) {
            let ids: Vec<Uuid> = entity::reviews::Entity::find()
                .filter(entity::reviews::Column::ProjectId.eq(project_id))
                .all(&self.fx.app.state.db)
                .await
                .expect("reviews")
                .into_iter()
                .map(|r| r.id)
                .collect();
            entity::review_findings::Entity::update_many()
                .col_expr(
                    entity::review_findings::Column::State,
                    sea_orm::sea_query::Expr::value(
                        entity::review_findings::FindingState::Verified,
                    ),
                )
                .filter(entity::review_findings::Column::ReviewId.is_in(ids))
                .exec(&self.fx.app.state.db)
                .await
                .expect("resolve findings");
        }

        async fn finish(self) {
            let reviewer = self.fx.reviewer;
            self.fx.app.cleanup_user(reviewer).await;
        }
    }

    impl Two {
        /// B の連携の PR の区間のロックを握る（もう一方のプロジェクトの区間の最中を演じる）
        async fn hold(&self) -> sea_orm::DatabaseTransaction {
            let integration = service::forge::integration::find_for_project(
                &self.fx.app.state.db,
                self.fx.tp.project_id,
            )
            .await
            .expect("integration")
            .expect("linked");
            let key = service::reviews::pull_request_key(&integration, PR);
            service::reviews::lock_review_state(
                &self.fx.app.state.db,
                &key,
                std::time::Duration::from_secs(30),
            )
            .await
            .expect("hold the lock")
        }

        async fn waiters(&self) -> i64 {
            use sea_orm::ConnectionTrait;
            let row = self
                .fx
                .app
                .state
                .db
                .query_one_raw(sea_orm::Statement::from_string(
                    sea_orm::DatabaseBackend::Postgres,
                    "SELECT COUNT(*) AS count FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
                     AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
                ))
                .await
                .expect("count waiters")
                .expect("row");
            row.try_get::<i64>("", "count").expect("count column")
        }
    }

    /// B が「他に未解決は無い」と読んだ後に、A が High を入れて変更要求を付ける順が成り立たない。
    /// 他方の区間の最中（ロックを握っている間）に B のジョブは着き、ロックを待つ（待ちは `pg_locks` の
    /// 待ち手で確かめ、時間には頼らない）。A の指摘が入った後で読み直すので、B は承認しない。
    #[tokio::test]
    async fn an_approval_rereads_the_other_project_after_taking_the_lock() {
        let fj = ForgejoMock::start().await;
        let two = setup_two(&fj, None).await;
        two.round(&two.fx.tp, PR, HEAD, "low").await;
        let held = two.hold().await;
        let before = two.waiters().await;
        let state = job_state(&two.fx.app);
        let b_job = job::ReviewSummaryJob {
            project_id: two.fx.tp.project_id,
            pr_number: PR,
            repo_owner: OWNER.into(),
            repo_name: NAME.into(),
            host: "forgejo".into(),
            host_url: two.fx.host_url.clone(),
        };
        let b = tokio::spawn(async move {
            job::review_summary::process(b_job, Data::new(state))
                .await
                .map_err(|e| e.to_string())
        });
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            while two.waiters().await < before + 1 {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the job never waited on the review state lock");
        assert!(two.states().is_empty(), "ロックを待つ間は何も出さない");

        two.round(&two.a, PR, HEAD, "high").await;
        held.commit().await.expect("release");
        b.await.expect("join").expect("job B");
        assert!(
            two.states().is_empty(),
            "ロックの後に読み直し、A の High を見て承認しない: {:?}",
            two.states()
        );
        two.run(&two.a).await;
        assert_eq!(two.states(), ["REQUEST_CHANGES"]);
        two.finish().await;
    }

    /// A が U の名義で出した変更要求を、指摘の無い B の要約が承認で上書きしない。A が片付けば承認される。
    #[tokio::test]
    async fn another_projects_change_request_is_not_overridden_by_an_approval() {
        let fj = ForgejoMock::start().await;
        let two = setup_two(&fj, None).await;
        two.round(&two.a, PR, HEAD, "high").await;
        two.round(&two.fx.tp, PR, HEAD, "low").await;

        two.run(&two.a).await;
        assert_eq!(two.states(), ["REQUEST_CHANGES"], "A が変更を求める");

        two.run(&two.fx.tp).await;
        two.run(&two.fx.tp).await;
        assert_eq!(
            two.states(),
            ["REQUEST_CHANGES"],
            "A の High が残る間、B の要約は承認で上書きしない"
        );

        two.resolve_findings(two.a.project_id).await;
        two.run(&two.fx.tp).await;
        assert_eq!(
            two.states(),
            ["REQUEST_CHANGES", "APPROVED"],
            "A が片付けば承認される"
        );
        two.finish().await;
    }

    /// 他のプロジェクトの指摘が数えられるのは、同じホスト・リポジトリ・PR・head で High / Medium が未解決の時だけ。
    async fn other_project_case(
        other: Option<(&str, &str, i64, Option<&str>)>,
        pr: i32,
        head: &str,
        severity: &str,
        approved: bool,
    ) {
        let fj = ForgejoMock::start().await;
        let two = setup_two(&fj, other).await;
        two.round(&two.a, pr, head, severity).await;
        two.round(&two.fx.tp, PR, HEAD, "low").await;
        two.run(&two.fx.tp).await;
        let expected: &[&str] = if approved { &["APPROVED"] } else { &[] };
        assert_eq!(two.states(), expected);
        two.finish().await;
    }

    macro_rules! cases {
        ($($name:ident($($arg:expr),* $(,)?);)*) => {
            $(
                #[tokio::test]
                async fn $name() {
                    other_project_case($($arg),*).await
                }
            )*
        };
    }

    cases! {
        a_high_on_the_same_head_blocks_the_approval(None, PR, HEAD, "high", false);
        a_medium_on_the_same_head_blocks_the_approval(None, PR, HEAD, "medium", false);
        a_low_does_not_block(None, PR, HEAD, "low", true);
        another_repository_is_not_counted(Some(("org", "other", REPO_ID + 10, None)), PR, HEAD, "high", true);
        another_host_is_not_counted(Some((OWNER, NAME, REPO_ID, Some("https://other-forgejo.example.com"))), PR, HEAD, "high", true);
        another_pull_request_is_not_counted(None, PR + 1, HEAD, "high", true);
        another_head_is_not_counted(None, PR, LATER_HEAD, "high", true);
    }
}
