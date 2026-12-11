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
        self.mount(
            "GET",
            self.mr_path(""),
            ResponseTemplate::new(200).set_body_json(json!({
                "id": 9001, "iid": MR, "project_id": REPO_ID, "title": "feat: 要約",
                "description": null, "state": "opened", "draft": false, "sha": HEAD,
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
            .filter(|r| r.method.as_str() == verb)
            .map(|r| {
                let body: Value = serde_json::from_slice(&r.body).expect("json body");
                body["body"].as_str().expect("note body").to_string()
            })
            .collect()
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
