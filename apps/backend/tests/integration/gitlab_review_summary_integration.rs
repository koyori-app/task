//! GitLab の MR への要約の note（TASK-211）。承認も取り消しもしない。GitLab は偽の server だけ。

use apalis::prelude::Data;
use entity::forge_integrations;
use sea_orm::EntityTrait;
use serde_json::{Value, json};
use uuid::Uuid;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, ResponseTemplate};

use crate::common::gitlab::{GITLAB_BOT_TOKEN, GitlabMock};
use crate::common::{TestApp, TestTenantProject};
use crate::forge_commit_links_integration::job_state;

const REPO_ID: i64 = 737;
const MR: i32 = 12;
const BOT_ID: i64 = 900;
const NOTE_ID: i64 = 55;
const OWNER: &str = "group/sub";
const HEAD: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

struct Fx {
    app: TestApp,
    gitlab: GitlabMock,
    tp: TestTenantProject,
    row: forge_integrations::Model,
}

async fn setup() -> Fx {
    let gitlab = GitlabMock::start().await;
    let mut app = TestApp::new_with_gitlab(&gitlab.url).await;
    let user = app.insert_user_default().await;
    let tp = app.insert_tenant_project(user.id).await;
    let row = crate::common::insert_gitlab_integration(
        &app.state.db,
        tp.project_id,
        &gitlab.url,
        OWNER,
        "app",
        REPO_ID,
        user.id,
    )
    .await;
    app.reset_session_client();
    app.login_session_no_content(&user.email, &user.password)
        .await;
    Fx {
        app,
        gitlab,
        tp,
        row,
    }
}

fn note(id: i64, author: i64, system: bool, body: &str) -> Value {
    json!({
        "id": id, "body": body, "system": system,
        "author": { "id": author, "username": format!("user-{author}"), "name": "n" },
        "created_at": "2026-12-01T00:00:00Z", "updated_at": "2026-12-01T00:00:00Z",
    })
}

impl Fx {
    fn mr_path(&self, rest: &str) -> String {
        self.gitlab
            .api(&format!("/projects/{REPO_ID}/merge_requests/{MR}{rest}"))
    }

    fn marker(&self) -> String {
        service::github::pr_comments::summary_marker(self.tp.project_id)
    }

    async fn mount(&self, verb: &str, at: String, response: ResponseTemplate) {
        Mock::given(method(verb))
            .and(path(at))
            .and(header("private-token", GITLAB_BOT_TOKEN))
            .respond_with(response)
            .mount(&self.gitlab.server)
            .await;
    }

    async fn mount_user(&self) {
        self.mount(
            "GET",
            self.gitlab.api("/user"),
            ResponseTemplate::new(200)
                .set_body_json(json!({ "id": BOT_ID, "username": "task-bot", "name": "b" })),
        )
        .await;
    }

    async fn mount_mr(&self) {
        self.mount_mr_as("opened", HEAD).await;
    }

    async fn mount_mr_as(&self, state: &str, sha: &str) {
        self.mount(
            "GET",
            self.mr_path(""),
            ResponseTemplate::new(200).set_body_json(json!({
                "id": 9001, "iid": MR, "project_id": REPO_ID, "title": "feat: 要約",
                "description": null, "state": state, "draft": false, "sha": sha,
                "source_branch": "feat", "target_branch": "main",
                "web_url": "https://gitlab.example.org/x",
                "author": { "id": 5, "username": "author", "name": "a" },
                "updated_at": "2026-12-01T00:00:00Z", "merged_at": null,
            })),
        )
        .await;
    }

    /// note の一覧（空）と投稿・編集。
    async fn mount_notes(&self, existing: Value) {
        self.mount(
            "GET",
            self.mr_path("/notes"),
            ResponseTemplate::new(200).set_body_json(existing),
        )
        .await;
        self.mount(
            "POST",
            self.mr_path("/notes"),
            ResponseTemplate::new(201).set_body_json(note(NOTE_ID, BOT_ID, false, "")),
        )
        .await;
        self.mount(
            "PUT",
            self.mr_path(&format!("/notes/{NOTE_ID}")),
            ResponseTemplate::new(200).set_body_json(note(NOTE_ID, BOT_ID, false, "")),
        )
        .await;
    }

    async fn mount_all(&self) {
        self.mount_user().await;
        self.mount_mr().await;
        self.mount_notes(json!([])).await;
    }

    async fn submit_round(&self, severity: &str, summary: &str) {
        let res = self
            .app
            .post_json_with_session(
                &format!(
                    "/v1/tenants/{}/projects/{}/reviews",
                    self.tp.tenant_id, self.tp.project_id
                ),
                json!({
                    "pr_number": MR,
                    "head_sha": HEAD,
                    "summary": summary,
                    "findings": [{ "severity": severity, "title": "指摘の題は出さない",
                                   "body": "指摘の本文は出さない" }],
                }),
            )
            .await;
        assert_eq!(res.status(), axum::http::StatusCode::CREATED);
    }

    async fn run(&self) -> Result<(), String> {
        job::review_summary::process(
            job::ReviewSummaryJob {
                project_id: self.tp.project_id,
                pr_number: MR,
                repo_owner: OWNER.into(),
                repo_name: "app".into(),
                host: "gitlab".into(),
                host_url: self.gitlab.url.clone(),
            },
            Data::new(job_state(&self.app)),
        )
        .await
        .map_err(|e| e.to_string())
    }

    /// 届いた要求の「メソッド パス」。
    async fn calls(&self) -> Vec<String> {
        self.gitlab
            .server
            .received_requests()
            .await
            .expect("requests")
            .iter()
            .map(|r| format!("{} {}", r.method, r.url.path()))
            .collect()
    }

    async fn written(&self, verb: &str) -> Vec<String> {
        self.gitlab
            .server
            .received_requests()
            .await
            .expect("requests")
            .iter()
            .filter(|r| r.method.as_str() == verb && r.url.path().contains("/notes"))
            .map(|r| {
                let body: Value = serde_json::from_slice(&r.body).expect("json body");
                body["body"].as_str().expect("note body").to_string()
            })
            .collect()
    }

    async fn mount_reviewers(&self, reviewers: Value) {
        self.mount(
            "GET",
            self.mr_path("/reviewers"),
            ResponseTemplate::new(200).set_body_json(reviewers),
        )
        .await;
    }

    async fn mount_publish(&self) {
        self.mount(
            "POST",
            self.mr_path("/draft_notes/bulk_publish"),
            ResponseTemplate::new(204),
        )
        .await;
    }

    /// `bulk_publish` に届いた本文。
    async fn publishes(&self) -> Vec<Value> {
        self.gitlab
            .server
            .received_requests()
            .await
            .expect("requests")
            .iter()
            .filter(|r| r.url.path() == self.mr_path("/draft_notes/bulk_publish"))
            .map(|r| serde_json::from_slice(&r.body).expect("json body"))
            .collect()
    }

    /// 下書きを作る・消す口には触れず、承認もせず、`bulk_publish` は本文の無い形だけ。
    async fn assert_only_state_changes(&self) {
        self.assert_never_approved().await;
        let calls = self.calls().await;
        let bulk = format!("POST {}", self.mr_path("/draft_notes/bulk_publish"));
        for call in calls.iter().filter(|c| c.contains("draft_notes")) {
            assert_eq!(call, &bulk, "{calls:?}");
        }
        for body in self.publishes().await {
            assert_eq!(body.as_object().map(|o| o.len()), Some(1), "{body}");
        }
    }

    async fn assert_never_approved(&self) {
        let calls = self.calls().await;
        assert!(
            calls.iter().all(|c| !c.contains("approv")),
            "承認も取り消しもしない: {calls:?}"
        );
    }
}

/// マージ可でも指摘があっても、note を 1 本だけ書き、2 回目は編集する。承認には触らない。
#[tokio::test]
async fn the_summary_note_is_posted_once_then_edited_and_never_approves() {
    for severity in ["low", "high"] {
        let fx = setup().await;
        let marker = fx.marker();
        fx.mount_user().await;
        fx.mount_mr().await;
        // 印を持つ他人の note と、GitLab が付けた note は掴まない
        fx.mount_notes(json!([
            note(1, 77, false, &marker),
            note(2, BOT_ID, true, &marker),
            note(3, BOT_ID, false, "印の無い note"),
        ]))
        .await;
        fx.submit_round(severity, "総評").await;

        fx.run().await.expect("job");
        let posted = fx.written("POST").await;
        assert_eq!(posted.len(), 1, "{severity}");
        assert!(posted[0].starts_with(&marker), "{}", posted[0]);
        assert!(posted[0].contains("総評"));
        assert!(
            !posted[0].contains("指摘の題") && !posted[0].contains("指摘の本文"),
            "指摘の中身は task 側にだけ置く: {}",
            posted[0]
        );
        assert!(fx.written("PUT").await.is_empty());

        fx.run().await.expect("job again");
        assert_eq!(fx.written("POST").await.len(), 1, "二重に投稿しない");
        assert_eq!(fx.written("PUT").await.len(), 1);
        fx.assert_never_approved().await;
    }
}

/// 控えの無い状態では、2 ページ目にある自分の note を見つけて編集する。
#[tokio::test]
async fn an_own_note_on_a_later_page_is_edited() {
    let fx = setup().await;
    fx.mount_user().await;
    fx.mount_mr().await;
    for (page, next, items) in [
        (1, "2", json!([note(1, 77, false, "x")])),
        (2, "", json!([note(NOTE_ID, BOT_ID, false, &fx.marker())])),
    ] {
        Mock::given(method("GET"))
            .and(path(fx.mr_path("/notes")))
            .and(query_param("page", page.to_string()))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-next-page", next)
                    .set_body_json(items),
            )
            .mount(&fx.gitlab.server)
            .await;
    }
    fx.mount(
        "PUT",
        fx.mr_path(&format!("/notes/{NOTE_ID}")),
        ResponseTemplate::new(200).set_body_json(note(NOTE_ID, BOT_ID, false, "")),
    )
    .await;
    fx.submit_round("low", "総評").await;
    fx.run().await.expect("job");
    assert_eq!(fx.written("PUT").await.len(), 1);
    assert!(fx.written("POST").await.is_empty());
}

/// 控えの note が消えていれば作り直す。
#[tokio::test]
async fn a_deleted_note_is_recreated() {
    let fx = setup().await;
    fx.mount_all().await;
    fx.submit_round("low", "総評").await;
    fx.run().await.expect("job");
    fx.gitlab.reset().await;
    fx.mount_all().await;
    Mock::given(method("PUT"))
        .and(path(fx.mr_path(&format!("/notes/{NOTE_ID}"))))
        .respond_with(ResponseTemplate::new(404))
        .with_priority(1)
        .mount(&fx.gitlab.server)
        .await;
    fx.run().await.expect("job again");
    assert_eq!(fx.written("POST").await.len(), 1);
}

#[tokio::test]
async fn refusals_are_not_retried_and_transient_failures_are() {
    for (step, status, retried) in [
        ("user", 401, false),
        ("user", 403, false),
        ("user", 500, true),
        ("user", 429, true),
        ("mr", 429, true),
        ("mr", 500, true),
        ("mr", 404, false),
        ("note", 401, false),
        ("note", 403, false),
        ("note", 429, true),
        ("note", 500, true),
    ] {
        let fx = setup().await;
        fx.submit_round("low", "総評").await;
        let (verb, at) = match step {
            "user" => ("GET", fx.gitlab.api("/user")),
            "mr" => ("GET", fx.mr_path("")),
            _ => ("POST", fx.mr_path("/notes")),
        };
        Mock::given(method(verb))
            .and(path(at))
            .respond_with(ResponseTemplate::new(status))
            .with_priority(1)
            .mount(&fx.gitlab.server)
            .await;
        fx.mount_all().await;
        let result = fx.run().await;
        assert_eq!(result.is_err(), retried, "{step} {status}: {result:?}");
        fx.assert_never_approved().await;
    }
}

#[tokio::test]
async fn nothing_is_sent_after_the_integration_is_removed() {
    let fx = setup().await;
    fx.mount_all().await;
    fx.submit_round("low", "総評").await;
    forge_integrations::Entity::delete_by_id(fx.row.id)
        .exec(&fx.app.state.db)
        .await
        .expect("delete row");
    fx.run().await.expect("job");
    assert!(fx.calls().await.is_empty());
}

/// 利用者の字は quick action として実行される形で出ない。`\r` で隠した形も同じ。
#[tokio::test]
async fn user_text_cannot_run_a_quick_action() {
    let fx = setup().await;
    fx.mount_all().await;
    fx.submit_round(
        "low",
        "見出し\r/approve\n/merge\r\n/mo\rve a/b\n/request_changes",
    )
    .await;
    fx.run().await.expect("job");
    let posted = fx.written("POST").await;
    assert_eq!(posted.len(), 1);
    assert!(!posted[0].contains('\r'), "{:?}", posted[0]);
    assert_no_command(&posted[0]);
}

/// 総評の `@` は、投稿した note では通知にならない形になる。
#[tokio::test]
async fn mentions_in_the_summary_do_not_notify() {
    let fx = setup().await;
    fx.mount_all().await;
    fx.submit_round(
        "low",
        "@all 確認 @group/sub と @user\n@all 連絡は a@example.com、全角の後の＠と@ 単独",
    )
    .await;
    fx.run().await.expect("job");
    let posted = fx.written("POST").await;
    assert_eq!(posted.len(), 1);
    let note = &posted[0];
    // 名前の字が続く 5 つ（email も含む）に挟み、後ろに名前の無い `@` は触らない
    assert_eq!(note.matches('@').count(), 6, "{note:?}");
    assert_eq!(note.matches("@\u{200B}").count(), 5, "{note:?}");
    assert!(note.contains("a@\u{200B}example.com、"), "{note:?}");
    assert!(note.contains("@ 単独"), "{note:?}");
}

/// 本文を組む側がどう変わっても、note を出す口で逃がす。
#[tokio::test]
async fn the_note_writer_escapes_whatever_it_is_given() {
    let fx = setup().await;
    fx.mount_all().await;
    let client = service::gitlab::client::bot_client(
        fx.app.state.settings.gitlab.as_ref().expect("gitlab"),
        &fx.gitlab.url,
    )
    .expect("bot client");
    let marker = Uuid::new_v4().to_string();
    let body = format!(
        "{marker}\n/approve\n  /merge\n/v2-next now\n/mo\rve a/b\n/usr/bin\n\
         @all と（@group/sub）@user \\@all \\\\@all `@all` a@example.com &#64;all &commat;all"
    );
    let target = |known| service::gitlab::review_summary::SummaryNote {
        repo_id: REPO_ID,
        number: MR,
        marker: &marker,
        bot_user_id: BOT_ID,
        known_note_id: known,
        body: &body,
    };
    for known in [None, Some(NOTE_ID)] {
        service::gitlab::review_summary::upsert_summary_note(&client, &target(known))
            .await
            .expect("upsert");
    }
    let expected = format!(
        "{marker}\n\\/approve\n  \\/merge\n\\/v2-next now\n\\/move a/b\n/usr/bin\n\
             @{z}all と（@{z}group/sub）@{z}user \\@{z}all \\\\@{z}all `@{z}all` a@{z}example.com &#64;{z}all &commat;{z}all",
        z = '\u{200B}'
    );
    assert_eq!(fx.written("POST").await, std::slice::from_ref(&expected));
    assert_eq!(fx.written("PUT").await, [expected]);
}

fn assert_no_command(body: &str) {
    for line in body.split('\n') {
        let command = line.strip_prefix('/').and_then(|rest| {
            rest.split(char::is_whitespace)
                .next()
                .filter(|name| !name.is_empty() && !name.contains('/'))
        });
        assert_eq!(command, None, "{body:?}");
    }
}

fn reviewer(id: i64, state: &str) -> Value {
    json!({
        "user": { "id": id, "username": format!("user-{id}"), "name": "n" },
        "state": state, "created_at": "2026-12-01T00:00:00Z",
    })
}

const REQUESTED: &str = "requested_changes";

/// 未解決の High / Medium があれば、Bot の名義で変更の要求を付ける。既にあれば重ねない。
/// 本文は送らず、承認もしない。
#[tokio::test]
async fn a_blocking_finding_sets_the_bots_change_request_once() {
    let fx = setup().await;
    fx.mount_all().await;
    fx.mount_reviewers(json!([])).await;
    fx.mount_publish().await;
    fx.submit_round("high", "総評").await;
    fx.run().await.expect("job");
    assert_eq!(
        fx.publishes().await,
        vec![json!({ "reviewer_state": REQUESTED })]
    );
    assert_eq!(fx.written("POST").await.len(), 1, "要約の note は 1 本");
    fx.assert_only_state_changes().await;

    // Bot の変更の要求が付いたまま次の実行が来ても、重ねない
    fx.gitlab.reset().await;
    fx.mount_all().await;
    fx.mount_reviewers(json!([reviewer(BOT_ID, REQUESTED)]))
        .await;
    fx.mount_publish().await;
    fx.run().await.expect("job again");
    assert!(fx.publishes().await.is_empty());
    fx.assert_only_state_changes().await;
}

/// 人の reviewer が居て Bot が居ない MR では、人の判断と争わず撃たない。Bot が居れば撃つ。
#[tokio::test]
async fn a_human_reviewer_is_left_alone() {
    for (reviewers, expected) in [
        (json!([reviewer(5, "unreviewed")]), 0),
        (json!([reviewer(5, "requested_changes")]), 0),
        (json!([reviewer(BOT_ID, "unreviewed")]), 1),
        (json!([reviewer(BOT_ID, "reviewed")]), 1),
        (
            json!([reviewer(5, "unreviewed"), reviewer(BOT_ID, "reviewed")]),
            1,
        ),
    ] {
        let fx = setup().await;
        fx.mount_all().await;
        fx.mount_reviewers(reviewers.clone()).await;
        fx.mount_publish().await;
        fx.submit_round("high", "総評").await;
        fx.run().await.expect("job");
        assert_eq!(fx.publishes().await.len(), expected, "{reviewers}");
        assert_eq!(fx.written("POST").await.len(), 1, "note は書く");
        fx.assert_only_state_changes().await;
    }
}

/// マージ可になったら、Bot が付けた変更の要求だけを外す。Bot は reviewer のまま残す。
#[tokio::test]
async fn a_clean_round_clears_only_the_bots_change_request() {
    for (reviewers, expected) in [
        (json!([reviewer(BOT_ID, REQUESTED)]), 1),
        (json!([reviewer(BOT_ID, "reviewed")]), 0),
        (json!([reviewer(BOT_ID, "unreviewed")]), 0),
        (json!([]), 0),
        (json!([reviewer(5, REQUESTED)]), 0),
    ] {
        let fx = setup().await;
        fx.mount_all().await;
        fx.mount_reviewers(reviewers.clone()).await;
        fx.mount_publish().await;
        fx.submit_round("low", "総評").await;
        fx.run().await.expect("job");
        let publishes = fx.publishes().await;
        assert_eq!(publishes.len(), expected, "{reviewers}");
        if expected == 1 {
            assert_eq!(publishes, vec![json!({ "reviewer_state": "reviewed" })]);
        }
        fx.assert_only_state_changes().await;
        let calls = fx.calls().await;
        assert!(
            calls
                .iter()
                .all(|c| !c.starts_with("PUT") || c.contains("/notes/")),
            "reviewer を外す更新はしない: {calls:?}"
        );
    }
}

/// 閉じた MR・古い head の MR では、reviewer の一覧も読まず何も撃たない。
#[tokio::test]
async fn a_closed_or_stale_merge_request_is_not_touched() {
    for (state, sha) in [
        ("merged", HEAD),
        ("closed", HEAD),
        (
            "opened",
            "1111111111111111111111111111111111111111111111111111111111111111",
        ),
    ] {
        for severity in ["high", "low"] {
            let fx = setup().await;
            fx.mount_user().await;
            fx.mount_mr_as(state, sha).await;
            fx.mount_notes(json!([])).await;
            fx.mount_reviewers(json!([reviewer(BOT_ID, REQUESTED)]))
                .await;
            fx.mount_publish().await;
            fx.submit_round(severity, "総評").await;
            fx.run().await.expect("job");
            let calls = fx.calls().await;
            assert!(
                calls
                    .iter()
                    .all(|c| !c.contains("/reviewers") && !c.contains("draft_notes")),
                "{state} {severity}: {calls:?}"
            );
        }
    }
}

/// 状態の変更の失敗: 認可と無いものは再試行せず、`429`・`5xx` は再試行する。note は先に更新済み。
#[tokio::test]
async fn review_state_failures_follow_the_note_policy() {
    for (severity, reviewers, step, status, retried) in [
        ("high", json!([]), "reviewers", 401, false),
        ("high", json!([]), "reviewers", 403, false),
        ("high", json!([]), "reviewers", 404, false),
        ("high", json!([]), "reviewers", 429, true),
        ("high", json!([]), "reviewers", 500, true),
        ("high", json!([]), "publish", 401, false),
        ("high", json!([]), "publish", 403, false),
        ("high", json!([]), "publish", 404, false),
        ("high", json!([]), "publish", 429, true),
        ("high", json!([]), "publish", 500, true),
        (
            "low",
            json!([reviewer(BOT_ID, REQUESTED)]),
            "publish",
            403,
            false,
        ),
        (
            "low",
            json!([reviewer(BOT_ID, REQUESTED)]),
            "publish",
            500,
            true,
        ),
    ] {
        let fx = setup().await;
        fx.submit_round(severity, "総評").await;
        let (verb, at) = if step == "reviewers" {
            ("GET", fx.mr_path("/reviewers"))
        } else {
            ("POST", fx.mr_path("/draft_notes/bulk_publish"))
        };
        Mock::given(method(verb))
            .and(path(at))
            .respond_with(ResponseTemplate::new(status))
            .with_priority(1)
            .mount(&fx.gitlab.server)
            .await;
        fx.mount_all().await;
        fx.mount_reviewers(reviewers).await;
        fx.mount_publish().await;
        let result = fx.run().await;
        assert_eq!(result.is_err(), retried, "{step} {status}: {result:?}");
        assert_eq!(fx.written("POST").await.len(), 1, "note は先に出ている");
        fx.assert_only_state_changes().await;
    }
}

/// 撃った後に読み直し、付いたか・外れたかを返す。GitLab が状態を変えなかった時も失敗にしない。
#[tokio::test]
async fn the_outcome_says_whether_gitlab_recorded_the_state() {
    use service::gitlab::review_summary::{
        ReviewStateOutcome, ReviewTarget, clear_request, request_changes,
    };
    let fx = setup().await;
    let client = service::gitlab::client::bot_client(
        fx.app.state.settings.gitlab.as_ref().expect("gitlab"),
        &fx.gitlab.url,
    )
    .expect("bot client");
    let target = ReviewTarget {
        repo_id: REPO_ID,
        number: MR,
        bot_user_id: BOT_ID,
    };
    fx.mount_publish().await;
    // 付く: 撃つ前は空、撃った後は変更の要求
    Mock::given(method("GET"))
        .and(path(fx.mr_path("/reviewers")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&fx.gitlab.server)
        .await;
    fx.mount_reviewers(json!([reviewer(BOT_ID, REQUESTED)]))
        .await;
    assert_eq!(
        request_changes(&client, &target).await.unwrap(),
        ReviewStateOutcome::Requested
    );
    // 外れる: 撃つ前は変更の要求、撃った後は reviewed
    fx.gitlab.reset().await;
    fx.mount_publish().await;
    Mock::given(method("GET"))
        .and(path(fx.mr_path("/reviewers")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!([reviewer(BOT_ID, REQUESTED)])),
        )
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&fx.gitlab.server)
        .await;
    fx.mount_reviewers(json!([reviewer(BOT_ID, "reviewed")]))
        .await;
    assert_eq!(
        clear_request(&client, &target).await.unwrap(),
        ReviewStateOutcome::Cleared
    );
    // 古い版などで効かなければ、そう返す
    fx.gitlab.reset().await;
    fx.mount_publish().await;
    fx.mount_reviewers(json!([])).await;
    assert_eq!(
        request_changes(&client, &target).await.unwrap(),
        ReviewStateOutcome::NotRecorded
    );
    fx.gitlab.reset().await;
    fx.mount_publish().await;
    fx.mount_reviewers(json!([reviewer(BOT_ID, REQUESTED)]))
        .await;
    assert_eq!(
        clear_request(&client, &target).await.unwrap(),
        ReviewStateOutcome::NotRecorded
    );
}

/// マージ可の要約が続いても、`reviewed` は Bot が変更要求の時の 1 回だけ。撃つたびに MR へ記録が 1 件増える。
#[tokio::test]
async fn a_repeated_clean_summary_clears_the_request_only_once() {
    let fx = setup().await;
    fx.mount_all().await;
    fx.mount_reviewers(json!([reviewer(BOT_ID, REQUESTED)]))
        .await;
    fx.mount_publish().await;
    fx.submit_round("low", "総評").await;
    fx.run().await.expect("job");
    assert_eq!(
        fx.publishes().await,
        vec![json!({ "reviewer_state": "reviewed" })]
    );

    // 外れた後は、Bot が reviewed のまま要約が続いても撃たない
    for state in ["reviewed", "unreviewed"] {
        fx.gitlab.reset().await;
        fx.mount_all().await;
        fx.mount_reviewers(json!([reviewer(BOT_ID, state)])).await;
        fx.mount_publish().await;
        fx.run().await.expect("job again");
        fx.run().await.expect("job once more");
        assert!(fx.publishes().await.is_empty(), "{state}");
        fx.assert_only_state_changes().await;
    }
}

/// reviewer の一覧を読めない時は、付ける側も外す側も撃たない（撃たぬ側に倒す）。
#[tokio::test]
async fn nothing_is_published_when_the_reviewers_cannot_be_read() {
    for severity in ["high", "low"] {
        for (status, retried) in [
            (401, false),
            (403, false),
            (404, false),
            (429, true),
            (500, true),
        ] {
            let fx = setup().await;
            fx.submit_round(severity, "総評").await;
            Mock::given(method("GET"))
                .and(path(fx.mr_path("/reviewers")))
                .respond_with(ResponseTemplate::new(status))
                .with_priority(1)
                .mount(&fx.gitlab.server)
                .await;
            fx.mount_all().await;
            fx.mount_reviewers(json!([reviewer(BOT_ID, REQUESTED)]))
                .await;
            fx.mount_publish().await;
            let result = fx.run().await;
            assert_eq!(result.is_err(), retried, "{severity} {status}: {result:?}");
            assert!(fx.publishes().await.is_empty(), "{severity} {status}");
            assert_eq!(fx.written("POST").await.len(), 1, "note は先に出ている");
        }
    }
}

const NEXT_HEAD: &str = "2222222222222222222222222222222222222222222222222222222222222222";

impl Fx {
    async fn submit_round_at(&self, head: &str, severity: &str) {
        let res = self
            .app
            .post_json_with_session(
                &format!(
                    "/v1/tenants/{}/projects/{}/reviews",
                    self.tp.tenant_id, self.tp.project_id
                ),
                json!({
                    "pr_number": MR,
                    "head_sha": head,
                    "summary": "総評",
                    "findings": [{ "severity": severity, "title": "題", "body": "本文" }],
                }),
            )
            .await;
        assert_eq!(res.status(), axum::http::StatusCode::CREATED);
    }

    async fn mount_for(&self, head: &str, reviewers: Value) {
        self.mount_user().await;
        self.mount_mr_as("opened", head).await;
        self.mount_notes(json!([])).await;
        self.mount_reviewers(reviewers).await;
        self.mount_publish().await;
    }
}

/// Bot に承認の権限が無く、GitLab が 204 を返しても Bot の状態が変わらない時は、同じ head では
/// 二度と撃たない。head が進めば、また 1 度だけ試す。
#[tokio::test]
async fn a_request_that_does_not_stick_is_given_up_for_that_head_only() {
    let fx = setup().await;
    fx.mount_for(HEAD, json!([reviewer(BOT_ID, "reviewed")]))
        .await;
    fx.submit_round_at(HEAD, "high").await;
    for _ in 0..3 {
        fx.run().await.expect("job");
    }
    assert_eq!(fx.publishes().await.len(), 1, "同じ head では 1 度だけ");

    fx.gitlab.reset().await;
    fx.mount_for(NEXT_HEAD, json!([reviewer(BOT_ID, "reviewed")]))
        .await;
    fx.submit_round_at(NEXT_HEAD, "high").await;
    for _ in 0..3 {
        fx.run().await.expect("job on the next head");
    }
    assert_eq!(
        fx.publishes().await.len(),
        1,
        "head が進めば、また 1 度だけ"
    );
    fx.assert_only_state_changes().await;
}

/// 外す側も同じ。外れなかった head では撃ち直さず、head が進めば 1 度だけ試す。
#[tokio::test]
async fn a_clear_that_does_not_stick_is_given_up_for_that_head_only() {
    let fx = setup().await;
    fx.mount_for(HEAD, json!([reviewer(BOT_ID, REQUESTED)]))
        .await;
    fx.submit_round_at(HEAD, "low").await;
    for _ in 0..3 {
        fx.run().await.expect("job");
    }
    assert_eq!(
        fx.publishes().await,
        vec![json!({ "reviewer_state": "reviewed" })]
    );

    fx.gitlab.reset().await;
    fx.mount_for(NEXT_HEAD, json!([reviewer(BOT_ID, REQUESTED)]))
        .await;
    fx.submit_round_at(NEXT_HEAD, "low").await;
    for _ in 0..3 {
        fx.run().await.expect("job on the next head");
    }
    assert_eq!(fx.publishes().await.len(), 1);
    fx.assert_only_state_changes().await;
}

/// 付いた（Bot が変更の要求になった）時は何も覚えず、外れた後に付け直せる。
#[tokio::test]
async fn a_request_that_sticks_is_not_remembered() {
    use service::gitlab::review_summary::{GiveUpKind, ReviewAttempt, has_given_up};
    let fx = setup().await;
    fx.mount_for(HEAD, json!([reviewer(BOT_ID, REQUESTED)]))
        .await;
    fx.submit_round_at(HEAD, "high").await;
    fx.run().await.expect("job");
    let repo = format!("gitlab:{}:{OWNER}/app", fx.gitlab.url);
    let attempt = ReviewAttempt {
        project_id: fx.tp.project_id,
        repo: &repo,
        pr_number: MR,
        head_sha: HEAD,
    };
    for kind in [GiveUpKind::Request, GiveUpKind::Clear] {
        assert!(
            !has_given_up(&fx.app.state.redis_client, kind, &attempt)
                .await
                .expect("read"),
            "{kind:?}"
        );
    }
}

/// 覚えの鍵は、project・リポジトリ・MR の番号・head・付けるか外すかで分かれ、衝突しない。
#[tokio::test]
async fn the_memory_is_scoped_by_project_repo_mr_head_and_kind() {
    use service::gitlab::review_summary::{GiveUpKind, ReviewAttempt, give_up, has_given_up};
    let fx = setup().await;
    let redis = &fx.app.state.redis_client;
    let project = Uuid::new_v4();
    let repo = format!("gitlab:https://gitlab.example.org:group/{}", Uuid::new_v4());
    let base = || ReviewAttempt {
        project_id: project,
        repo: &repo,
        pr_number: 12,
        head_sha: "aaaa",
    };
    give_up(redis, GiveUpKind::Request, &base())
        .await
        .expect("write");
    assert!(
        has_given_up(redis, GiveUpKind::Request, &base())
            .await
            .expect("read")
    );

    let other_repo = format!("{repo}-other");
    let others = [
        (GiveUpKind::Clear, base()),
        (
            GiveUpKind::Request,
            ReviewAttempt {
                project_id: Uuid::new_v4(),
                ..base()
            },
        ),
        (
            GiveUpKind::Request,
            ReviewAttempt {
                repo: &other_repo,
                ..base()
            },
        ),
        (
            GiveUpKind::Request,
            ReviewAttempt {
                pr_number: 13,
                ..base()
            },
        ),
        (
            GiveUpKind::Request,
            ReviewAttempt {
                head_sha: "bbbb",
                ..base()
            },
        ),
    ];
    for (kind, attempt) in &others {
        assert!(
            !has_given_up(redis, *kind, attempt).await.expect("read"),
            "{kind:?} {} {} {}",
            attempt.repo,
            attempt.pr_number,
            attempt.head_sha
        );
    }
}

/// 覚えを読めない時は、付ける側も外す側も撃たない（撃たぬ側に倒す）。GitLab へは一度も問わない。
#[tokio::test]
async fn nothing_is_sent_when_the_memory_cannot_be_read() {
    use service::gitlab::review_summary::{
        BotReview, BotReviewResult, ReviewAttempt, ReviewTarget, apply_bot_review,
    };
    let fx = setup().await;
    fx.mount_for(HEAD, json!([reviewer(BOT_ID, REQUESTED)]))
        .await;
    let client = service::gitlab::client::bot_client(
        fx.app.state.settings.gitlab.as_ref().expect("gitlab"),
        &fx.gitlab.url,
    )
    .expect("bot client");
    let broken = common::cache::redis::RedisConnection::new("redis://127.0.0.1:1");
    let attempt = ReviewAttempt {
        project_id: fx.tp.project_id,
        repo: "gitlab:x",
        pr_number: MR,
        head_sha: HEAD,
    };
    let target = ReviewTarget {
        repo_id: REPO_ID,
        number: MR,
        bot_user_id: BOT_ID,
    };
    for decision in [BotReview::RequestChanges, BotReview::ClearRequest] {
        let result = apply_bot_review(&client, &broken, &attempt, &target, decision)
            .await
            .expect("no gitlab error");
        assert_eq!(result, BotReviewResult::MemoryUnavailable, "{decision:?}");
    }
    assert!(fx.calls().await.is_empty(), "GitLab には問わない");
}
