//! GitLab の MR への要約の note（TASK-211）。承認も取り消しもしない。GitLab は偽の server だけ。

use apalis::prelude::Data;
use entity::forge_integrations;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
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

/// 場合ごとに別の試験にする。ループの中で `setup()` を繰り返すと、回ごとの TestApp の DB 接続が
/// 試験が終わるまで残り、接続の上限を超える（CI の `too many clients`）。
macro_rules! cases {
    ($case:ident { $($name:ident($($arg:expr),* $(,)?);)* }) => {
        $(
            #[tokio::test]
            async fn $name() {
                $case($($arg),*).await
            }
        )*
    };
}

const STALE_HEAD: &str = "1111111111111111111111111111111111111111111111111111111111111111";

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
                "id": 9001, "iid": MR, "project_id": REPO_ID, "source_project_id": REPO_ID, "target_project_id": REPO_ID, "title": "feat: 要約",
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
        self.run_in(self.tp.project_id).await
    }

    async fn run_in(&self, project_id: Uuid) -> Result<(), String> {
        job::review_summary::process(
            job::ReviewSummaryJob {
                project_id,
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
async fn summary_note_case(severity: &str) {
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

cases! {
    summary_note_case {
        posted_once_low("low");
        posted_once_high("high");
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

async fn refusal_case(step: &str, status: u16, retried: bool) {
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

cases! {
    refusal_case {
        user_401_refused("user", 401, false);
        user_403_refused("user", 403, false);
        user_500_retried("user", 500, true);
        user_429_retried("user", 429, true);
        mr_429_retried("mr", 429, true);
        mr_500_retried("mr", 500, true);
        mr_404_refused("mr", 404, false);
        note_401_refused("note", 401, false);
        note_403_refused("note", 403, false);
        note_429_retried("note", 429, true);
        note_500_retried("note", 500, true);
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
async fn human_reviewer_case(reviewers: Value, expected: usize) {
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

cases! {
    human_reviewer_case {
        human_unreviewed_alone(json!([reviewer(5, "unreviewed")]), 0);
        human_requested_changes_alone(json!([reviewer(5, "requested_changes")]), 0);
        bot_unreviewed_publishes(json!([reviewer(BOT_ID, "unreviewed")]), 1);
        bot_reviewed_publishes(json!([reviewer(BOT_ID, "reviewed")]), 1);
        bot_and_human_publishes(json!([reviewer(5, "unreviewed"), reviewer(BOT_ID, "reviewed")]), 1);
    }
}

/// マージ可になったら、Bot が付けた変更の要求だけを外す。Bot は reviewer のまま残す。
async fn clean_round_case(reviewers: Value, expected: usize) {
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

cases! {
    clean_round_case {
        bot_request_is_cleared(json!([reviewer(BOT_ID, REQUESTED)]), 1);
        bot_reviewed_is_left(json!([reviewer(BOT_ID, "reviewed")]), 0);
        bot_unreviewed_is_left(json!([reviewer(BOT_ID, "unreviewed")]), 0);
        no_reviewers_is_left(json!([]), 0);
        human_request_is_left(json!([reviewer(5, REQUESTED)]), 0);
    }
}

/// 閉じた MR・古い head の MR では、reviewer の一覧も読まず何も撃たない。
async fn untouched_mr_case(state: &str, sha: &str, severity: &str) {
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

cases! {
    untouched_mr_case {
        merged_high("merged", HEAD, "high");
        merged_low("merged", HEAD, "low");
        closed_high("closed", HEAD, "high");
        closed_low("closed", HEAD, "low");
        stale_high("opened", STALE_HEAD, "high");
        stale_low("opened", STALE_HEAD, "low");
    }
}

/// 状態の変更の失敗: 認可と無いものは再試行せず、`429`・`5xx` は再試行する。note は先に更新済み。
async fn state_failure_case(
    severity: &str,
    reviewers: Value,
    step: &str,
    status: u16,
    retried: bool,
) {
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

cases! {
    state_failure_case {
        reviewers_401_refused("high", json!([]), "reviewers", 401, false);
        reviewers_403_refused("high", json!([]), "reviewers", 403, false);
        reviewers_404_refused("high", json!([]), "reviewers", 404, false);
        reviewers_429_retried("high", json!([]), "reviewers", 429, true);
        reviewers_500_retried("high", json!([]), "reviewers", 500, true);
        publish_401_refused("high", json!([]), "publish", 401, false);
        publish_403_refused("high", json!([]), "publish", 403, false);
        publish_404_refused("high", json!([]), "publish", 404, false);
        publish_429_retried("high", json!([]), "publish", 429, true);
        publish_500_retried("high", json!([]), "publish", 500, true);
        clear_publish_403_refused("low", json!([reviewer(BOT_ID, REQUESTED)]), "publish", 403, false);
        clear_publish_500_retried("low", json!([reviewer(BOT_ID, REQUESTED)]), "publish", 500, true);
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
async fn unreadable_reviewers_case(severity: &str, status: u16, retried: bool) {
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

cases! {
    unreadable_reviewers_case {
        high_401_refused("high", 401, false);
        high_403_refused("high", 403, false);
        high_404_refused("high", 404, false);
        high_429_retried("high", 429, true);
        high_500_retried("high", 500, true);
        low_401_refused("low", 401, false);
        low_403_refused("low", 403, false);
        low_404_refused("low", 404, false);
        low_429_retried("low", 429, true);
        low_500_retried("low", 500, true);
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

// ── 同じ GitLab の同じ MR を、別の task のプロジェクトも連携している ──────────────────
//
// Bot はインスタンスで一人で、変更の要求は MR にただ一つ。要約はプロジェクトごとに判じるので、
// 指摘の無いプロジェクトの要約が、別のプロジェクトが付けた変更の要求を外してはならない。

impl Fx {
    /// 同じ人が持つ別のプロジェクトを、`host_url`・`repo_id` の GitLab のリポジトリに連携する。
    async fn other_project(&self, host_url: &str, repo_id: i64) -> TestTenantProject {
        let tp = self.app.insert_tenant_project(self.row.created_by).await;
        crate::common::insert_gitlab_integration(
            &self.app.state.db,
            tp.project_id,
            host_url,
            OWNER,
            "app",
            repo_id,
            self.row.created_by,
        )
        .await;
        tp
    }

    async fn submit_round_in(&self, tp: &TestTenantProject, mr: i32, head: &str, severity: &str) {
        let res = self
            .app
            .post_json_with_session(
                &format!(
                    "/v1/tenants/{}/projects/{}/reviews",
                    tp.tenant_id, tp.project_id
                ),
                json!({
                    "pr_number": mr,
                    "head_sha": head,
                    "summary": "総評",
                    "findings": [{ "severity": severity, "title": "題", "body": "本文" }],
                }),
            )
            .await;
        assert_eq!(res.status(), axum::http::StatusCode::CREATED);
    }

    /// プロジェクトの指摘をすべて確認済みにする。
    async fn resolve_findings(&self, project_id: Uuid) {
        let ids: Vec<Uuid> = entity::reviews::Entity::find()
            .filter(entity::reviews::Column::ProjectId.eq(project_id))
            .all(&self.app.state.db)
            .await
            .expect("reviews")
            .into_iter()
            .map(|r| r.id)
            .collect();
        entity::review_findings::Entity::update_many()
            .col_expr(
                entity::review_findings::Column::State,
                sea_orm::sea_query::Expr::value(entity::review_findings::FindingState::Verified),
            )
            .filter(entity::review_findings::Column::ReviewId.is_in(ids))
            .exec(&self.app.state.db)
            .await
            .expect("resolve");
    }

    async fn mount_requested(&self) {
        self.mount_all().await;
        self.mount_reviewers(json!([reviewer(BOT_ID, REQUESTED)]))
            .await;
        self.mount_publish().await;
    }
}

/// プロジェクト A の High が残る間は、指摘の無いプロジェクト B の要約が Bot の変更の要求を外さない。
/// A が片付けば、A の要約が外す。
#[tokio::test]
async fn a_change_request_stays_while_another_project_still_has_findings() {
    let fx = setup().await;
    let b = fx.other_project(&fx.gitlab.url, REPO_ID).await;
    fx.mount_requested().await;
    fx.submit_round("high", "総評").await;
    fx.submit_round_in(&b, MR, HEAD, "low").await;

    for _ in 0..2 {
        fx.run_in(b.project_id).await.expect("project B");
    }
    assert!(
        fx.publishes().await.is_empty(),
        "A の変更の要求を B が外した"
    );
    fx.assert_only_state_changes().await;

    fx.resolve_findings(fx.tp.project_id).await;
    fx.run().await.expect("project A");
    assert_eq!(
        fx.publishes().await,
        vec![json!({ "reviewer_state": "reviewed" })],
        "A が片付けば外れる"
    );
}

/// 他のプロジェクトの指摘が数えられるのは、同じ host・host_url・リポジトリ・MR・head で、High / Medium が
/// 未解決の時だけ。別のリポジトリ・別のホスト・別の MR・別の head、Low の指摘は数えない。
async fn other_project_case(
    same_host: bool,
    repo_id: i64,
    mr: i32,
    head: &str,
    severity: &str,
    cleared: bool,
) {
    let fx = setup().await;
    let url = if same_host {
        fx.gitlab.url.clone()
    } else {
        "https://other.example.com".to_string()
    };
    let other = fx.other_project(&url, repo_id).await;
    fx.mount_requested().await;
    fx.submit_round("low", "総評").await;
    fx.submit_round_in(&other, mr, head, severity).await;
    fx.run().await.expect("job");
    let expected = if cleared {
        vec![json!({ "reviewer_state": "reviewed" })]
    } else {
        Vec::new()
    };
    assert_eq!(fx.publishes().await, expected);
    fx.assert_only_state_changes().await;
}

cases! {
    other_project_case {
        a_high_on_the_same_head_blocks(true, REPO_ID, MR, HEAD, "high", false);
        a_medium_on_the_same_head_blocks(true, REPO_ID, MR, HEAD, "medium", false);
        a_low_does_not_block(true, REPO_ID, MR, HEAD, "low", true);
        another_repository_is_not_counted(true, REPO_ID + 1, MR, HEAD, "high", true);
        another_host_is_not_counted(false, REPO_ID, MR, HEAD, "high", true);
        another_merge_request_is_not_counted(true, REPO_ID, MR + 1, HEAD, "high", true);
        another_head_is_not_counted(true, REPO_ID, MR, NEXT_HEAD, "high", true);
    }
}

// ── reviewer の一覧のページ送り ─────────────────────────────────────────────────

fn humans(from: i64, count: i64) -> Vec<Value> {
    (from..from + count)
        .map(|id| reviewer(id, "unreviewed"))
        .collect()
}

impl Fx {
    /// reviewer の一覧をページごとに返す。`endless` なら最後のページも続きがあると言い続ける。
    /// 載せたページより先は mock が無く、読みに行けば 404 になる。
    async fn mount_reviewer_pages(&self, pages: Vec<Vec<Value>>, endless: bool) {
        let last = pages.len();
        for (i, items) in pages.into_iter().enumerate() {
            let next = if i + 1 < last || endless {
                (i + 2).to_string()
            } else {
                String::new()
            };
            Mock::given(method("GET"))
                .and(path(self.mr_path("/reviewers")))
                .and(query_param("page", (i + 1).to_string()))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(items)
                        .insert_header("x-next-page", next.as_str()),
                )
                .with_priority(1)
                .mount(&self.gitlab.server)
                .await;
        }
    }

    async fn reviewer_reads(&self) -> usize {
        self.calls()
            .await
            .iter()
            .filter(|c| c.starts_with("GET") && c.ends_with("/reviewers"))
            .count()
    }
}

/// 既定の 1 ページは 20 件。21 人目以降に居る Bot の状態も読んで判じる。
async fn later_page_case(severity: &str, bot_state: &str, expected: Vec<Value>) {
    let fx = setup().await;
    fx.mount_all().await;
    fx.mount_publish().await;
    fx.mount_reviewer_pages(
        vec![humans(1, 20), vec![reviewer(BOT_ID, bot_state)]],
        false,
    )
    .await;
    fx.submit_round(severity, "総評").await;
    fx.run().await.expect("job");
    assert_eq!(fx.publishes().await, expected);
    assert!(fx.reviewer_reads().await >= 2, "2 ページ目まで読む");
    fx.assert_only_state_changes().await;
}

cases! {
    later_page_case {
        a_change_request_on_the_21st_reviewer_is_cleared("low", REQUESTED, vec![json!({ "reviewer_state": "reviewed" })]);
        a_change_request_on_the_21st_reviewer_is_not_repeated("high", REQUESTED, Vec::new());
        a_21st_reviewer_that_is_the_bot_gets_the_change_request("high", "unreviewed", vec![json!({ "reviewer_state": "requested_changes" })]);
        a_21st_reviewer_that_already_reviewed_is_left_when_clean("low", "reviewed", Vec::new());
    }
}

/// 上限のページまで読んでも Bot の状態が分からない時は、付ける側も外す側も撃たない（撃たぬ側）。
/// 続きを取り違えて回り続けず、読むのは上限のページまで。
async fn too_many_reviewers_case(severity: &str) {
    let fx = setup().await;
    fx.mount_all().await;
    fx.mount_publish().await;
    let pages = (0..5).map(|i| humans(1 + i * 20, 20)).collect();
    fx.mount_reviewer_pages(pages, true).await;
    fx.submit_round(severity, "総評").await;
    fx.run().await.expect("job");
    fx.run().await.expect("job again");
    assert!(fx.publishes().await.is_empty(), "読み切れぬ時は撃たない");
    assert_eq!(fx.reviewer_reads().await, 10, "1 回に 5 ページまで");
    assert_eq!(fx.written("POST").await.len(), 1, "note は出ている");
}

cases! {
    too_many_reviewers_case {
        nothing_is_requested_when_the_reviewers_cannot_be_read_to_the_end("high");
        nothing_is_cleared_when_the_reviewers_cannot_be_read_to_the_end("low");
    }
}

/// 2 ページ目が読めない時も、回り続けず撃たない。認可・無いものは再試行せず、`429`・`5xx` は再試行する。
async fn later_page_failure_case(severity: &str, status: u16, retried: bool) {
    let fx = setup().await;
    fx.mount_all().await;
    fx.mount_publish().await;
    fx.mount_reviewer_pages(vec![humans(1, 20)], true).await;
    Mock::given(method("GET"))
        .and(path(fx.mr_path("/reviewers")))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(status))
        .with_priority(1)
        .mount(&fx.gitlab.server)
        .await;
    fx.submit_round(severity, "総評").await;
    let result = fx.run().await;
    assert_eq!(result.is_err(), retried, "{severity} {status}: {result:?}");
    assert!(fx.publishes().await.is_empty());
    assert_eq!(
        fx.reviewer_reads().await,
        2,
        "続きを読みに行くのは 1 度だけ"
    );
    assert_eq!(fx.written("POST").await.len(), 1, "note は先に出ている");
}

cases! {
    later_page_failure_case {
        high_page2_403_refused("high", 403, false);
        high_page2_500_retried("high", 500, true);
        low_page2_404_refused("low", 404, false);
        low_page2_429_retried("low", 429, true);
    }
}

// ── Bot の review の状態を変える区間のロック ─────────────────────────────────────
// 要約はプロジェクトごとに走るので、同じ MR を連携する別のプロジェクトのジョブが並ぶ。付与と解除は
// MR ごとのロックで直列になり、区間に入った後に読み直して決める。順は時間ではなく、Postgres の
// ロックの待ちを見て進める。

impl Fx {
    fn review_key(&self) -> service::reviews::ForgePullRequestKey<'_> {
        service::reviews::ForgePullRequestKey {
            host: "gitlab",
            host_url: &self.gitlab.url,
            repo_id: Some(REPO_ID),
            owner: OWNER,
            name: "app",
            number: MR,
        }
    }

    /// 試験の手でロックを握る（ジョブの区間と同じ鍵）
    async fn hold_lock(&self) -> (sea_orm::DatabaseTransaction, i32) {
        let txn = service::reviews::lock_review_state(
            &self.app.state.db,
            &self.review_key(),
            service::reviews::REVIEW_STATE_LOCK_TIMEOUT,
        )
        .await
        .expect("hold the lock");
        let pid: i32 = sea_orm::ConnectionTrait::query_one_raw(
            &txn,
            sea_orm::Statement::from_string(
                sea_orm::DatabaseBackend::Postgres,
                "SELECT pg_backend_pid() AS pid",
            ),
        )
        .await
        .expect("pid")
        .expect("row")
        .try_get("", "pid")
        .expect("pid value");
        (txn, pid)
    }

    async fn run_with(
        &self,
        project_id: Uuid,
        limits: service::reviews::ReviewStateLimits,
    ) -> Result<(), String> {
        job::review_summary::process_with_limits(
            job::ReviewSummaryJob {
                project_id,
                pr_number: MR,
                repo_owner: OWNER.into(),
                repo_name: "app".into(),
                host: "gitlab".into(),
                host_url: self.gitlab.url.clone(),
            },
            Data::new(job_state(&self.app)),
            limits,
        )
        .await
        .map_err(|e| e.to_string())
    }

    /// `pid` の握るロックを、誰かが待つようになるまで見る。待たれなければ（ジョブが待たずに済んだ）false
    async fn wait_until_someone_waits_on(&self, pid: i32) -> bool {
        for _ in 0..1000 {
            let row = sea_orm::ConnectionTrait::query_one_raw(
                &self.app.state.db,
                sea_orm::Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Postgres,
                    "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                     WHERE $1 = ANY(pg_blocking_pids(pid))) AS blocked",
                    [pid.into()],
                ),
            )
            .await
            .expect("blocked")
            .expect("row");
            if row.try_get::<bool>("", "blocked").expect("blocked value") {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        false
    }

    /// この DB で、区間のロック（クラス）が誰かに握られるまで見る
    async fn wait_until_the_section_lock_is_held(&self) -> bool {
        for _ in 0..1000 {
            let row = sea_orm::ConnectionTrait::query_one_raw(
                &self.app.state.db,
                sea_orm::Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Postgres,
                    "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' \
                     AND granted AND classid::bigint = $1 \
                     AND database = (SELECT oid FROM pg_database WHERE datname = current_database())) \
                     AS held",
                    [i64::from(service::reviews::REVIEW_STATE_LOCK_CLASS).into()],
                ),
            )
            .await
            .expect("held")
            .expect("row");
            if row.try_get::<bool>("", "held").expect("held value") {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        false
    }

    /// この DB への接続の数
    async fn connections(&self) -> i64 {
        sea_orm::ConnectionTrait::query_one_raw(
            &self.app.state.db,
            sea_orm::Statement::from_string(
                sea_orm::DatabaseBackend::Postgres,
                "SELECT count(*) AS n FROM pg_stat_activity WHERE datname = current_database()",
            ),
        )
        .await
        .expect("connections")
        .expect("row")
        .try_get("", "n")
        .expect("count")
    }

    async fn mount_request_flow(&self) {
        self.mount_all().await;
        self.mount_reviewers(json!([])).await;
        self.mount_publish().await;
    }
}

/// B が「他のプロジェクトに未解決は無い」と読んだ後に A が変更の要求を付け、その後に B が外す、という
/// 順は成り立たない。B は区間の前でロックを待ち、待つ間に A の同じ head に High が入れば、
/// ロックを取った後に読み直して外さない。
#[tokio::test]
async fn a_clear_waits_for_the_lock_and_rereads_the_other_projects() {
    let fx = setup().await;
    let b = fx.other_project(&fx.gitlab.url, REPO_ID).await;
    fx.mount_requested().await;
    fx.submit_round_in(&b, MR, HEAD, "low").await;
    let (held, pid) = fx.hold_lock().await;

    let (result, waited) = tokio::join!(fx.run_in(b.project_id), async {
        let waited = fx.wait_until_someone_waits_on(pid).await;
        // B が待つ間に、A の同じ head に High が入る（A の要約が変更の要求を付けた後と同じ）
        fx.submit_round("high", "総評").await;
        held.commit().await.expect("release");
        waited
    });
    result.expect("project B");
    assert!(waited, "B は区間の前でロックを待つ");
    assert!(
        fx.publishes().await.is_empty(),
        "B は読み直して、A の変更の要求を外さない"
    );
    fx.assert_only_state_changes().await;
}

/// 付与の側も同じロックを待つ。握られている間は撃たず、外れてから撃つ。
#[tokio::test]
async fn a_request_waits_for_the_lock() {
    let fx = setup().await;
    fx.mount_request_flow().await;
    fx.submit_round("high", "総評").await;
    let (held, pid) = fx.hold_lock().await;

    let (result, (waited, during)) = tokio::join!(fx.run(), async {
        let waited = fx.wait_until_someone_waits_on(pid).await;
        let during = fx.publishes().await.len();
        held.commit().await.expect("release");
        (waited, during)
    });
    result.expect("project A");
    assert!(waited, "A は区間の前でロックを待つ");
    assert_eq!(during, 0, "握られている間は撃たない");
    assert_eq!(
        fx.publishes().await,
        vec![json!({ "reviewer_state": REQUESTED })]
    );
}

/// 付与の側は、ロックを取った後に自分の未解決を読み直す。待つ間に片付けば付けない。
#[tokio::test]
async fn a_request_rereads_its_own_findings_after_the_lock() {
    let fx = setup().await;
    fx.mount_request_flow().await;
    fx.submit_round("high", "総評").await;
    let (held, pid) = fx.hold_lock().await;

    let (result, waited) = tokio::join!(fx.run(), async {
        let waited = fx.wait_until_someone_waits_on(pid).await;
        fx.resolve_findings(fx.tp.project_id).await;
        held.commit().await.expect("release");
        waited
    });
    result.expect("project A");
    assert!(waited, "A は区間の前でロックを待つ");
    assert!(fx.publishes().await.is_empty(), "片付いた後に付けない");
}

/// 区間（forge の読み → 撃つ → 確かめ）が上限を越えると、rollback でロックを外して Err にする。
/// 握っている間は他方は入れず、外れた後は入れる。
#[tokio::test]
async fn a_slow_section_times_out_and_releases_the_lock() {
    let fx = setup().await;
    fx.mount_all().await;
    // reviewer の一覧が返ってこない forge（区間の上限より遅い）
    fx.mount(
        "GET",
        fx.mr_path("/reviewers"),
        ResponseTemplate::new(200)
            .set_body_json(json!([]))
            .set_delay(std::time::Duration::from_secs(20)),
    )
    .await;
    fx.mount_publish().await;
    fx.submit_round("high", "総評").await;
    let limits = service::reviews::ReviewStateLimits {
        lock_timeout: std::time::Duration::from_secs(1),
        section_timeout: std::time::Duration::from_millis(1500),
    };

    let (result, (held_by_job, refused)) =
        tokio::join!(fx.run_with(fx.tp.project_id, limits), async {
            let held_by_job = fx.wait_until_the_section_lock_is_held().await;
            // 握っている間は、他方は入れない（短い上限で断られる）
            let refused = service::reviews::lock_review_state(
                &fx.app.state.db,
                &fx.review_key(),
                std::time::Duration::from_millis(200),
            )
            .await
            .is_err();
            (held_by_job, refused)
        });
    assert!(held_by_job, "ジョブが区間のロックを握る");
    assert!(refused, "握っている間は入れない");
    let err = result.expect_err("区間の上限で Err");
    assert!(err.contains("timed out"), "{err}");
    // 外れた後は入れる
    service::reviews::lock_review_state(
        &fx.app.state.db,
        &fx.review_key(),
        std::time::Duration::from_secs(1),
    )
    .await
    .expect("released")
    .commit()
    .await
    .expect("commit");
    assert!(fx.publishes().await.is_empty());
}

/// 一つの MR に多くのプロジェクトのジョブが並んでも、握り手は自分の transaction だけで読めて詰まらず、
/// 外せば全てのジョブが済む（輪にならない）。待ち手は 1 本ずつ接続を握るので、一つの process で同時に
/// 走る要約のジョブの数（worker の concurrency、既定 1）は pool（既定 10 本）より小さく保つ。ここでは
/// pool の内（待ち手 6・握り手 1・見張り 1）で並べる。
#[tokio::test]
async fn many_projects_waiting_on_one_mr_do_not_starve_the_holder() {
    let fx = setup().await;
    fx.mount_requested().await;
    let mut others = Vec::new();
    for _ in 0..6 {
        let other = fx.other_project(&fx.gitlab.url, REPO_ID).await;
        fx.submit_round_in(&other, MR, HEAD, "low").await;
        others.push(other);
    }
    fx.submit_round("high", "総評").await;
    let before = fx.connections().await;
    let (held, pid) = fx.hold_lock().await;

    let runs = futures::future::join_all(others.iter().map(|other| fx.run_in(other.project_id)));
    let (results, (waited, peak)) = tokio::join!(runs, async {
        let waited = fx.wait_until_someone_waits_on(pid).await;
        let mut peak = 0;
        for _ in 0..20 {
            peak = peak.max(fx.connections().await);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        // 握り手は自分の transaction で読める（pool を待たない）
        sea_orm::ConnectionTrait::execute_unprepared(&held, "SELECT 1")
            .await
            .expect("the holder still reads");
        held.commit().await.expect("release");
        (waited, peak)
    });
    eprintln!("connections: before {before}, peak while waiting {peak}");
    assert!(waited);
    for result in results {
        result.expect("job");
    }
    // A の High が残るので、どのプロジェクトの要約も外さない
    assert!(fx.publishes().await.is_empty());
}
