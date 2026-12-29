//! GitLab の Issue ↔ タスクの同期（TASK-211）。GitLab は偽の server だけを使う。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use apalis::prelude::Data;
use base64::{Engine, engine::general_purpose::STANDARD};
use entity::{forge_integrations, github_issue_links, project_statuses, tasks};
use hmac::{Hmac, KeyInit, Mac};
use reqwest::StatusCode;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseBackend, EntityTrait,
    QueryFilter, Statement,
};
use serde_json::{Value, json};
use sha2::Sha256;
use uuid::Uuid;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, Request, Respond, ResponseTemplate};

use crate::common::gitlab::{GITLAB_BOT_TOKEN, GitlabMock};
use crate::common::{TEST_OAUTH_ENCRYPTION_KEY, TestApp, TestTenantProject};
use crate::forge_commit_links_integration::{job_state, queued_jobs};

const REPO_ID: i64 = 626;
const KEY_BYTES: [u8; 32] = [13u8; 32];

struct Fx {
    app: TestApp,
    gitlab: GitlabMock,
    owner_email: String,
    owner_password: String,
    tp: TestTenantProject,
    row: forge_integrations::Model,
    open_status: Uuid,
    done_status: Uuid,
}

async fn insert_status(app: &TestApp, project_id: Uuid, name: &str, done: bool) -> Uuid {
    crate::common::insert_status(
        &app.state.db,
        Uuid::new_v4(),
        project_id,
        name,
        "#888888",
        i16::from(done),
        if done {
            project_statuses::StatusCategory::Done
        } else {
            project_statuses::StatusCategory::Todo
        },
        !done,
        done,
    )
    .await
    .expect("insert status")
    .id
}

async fn setup() -> Fx {
    let gitlab = GitlabMock::start().await;
    let app = TestApp::new_with_gitlab(&gitlab.url).await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let open_status = insert_status(&app, tp.project_id, "Todo", false).await;
    let done_status = insert_status(&app, tp.project_id, "Done", true).await;
    let row = crate::common::insert_gitlab_integration(
        &app.state.db,
        tp.project_id,
        &gitlab.url,
        "group/sub",
        "app",
        REPO_ID,
        owner.id,
    )
    .await;
    let mut active: forge_integrations::ActiveModel = row.into();
    let whsec = format!("whsec_{}", STANDARD.encode(KEY_BYTES));
    active.webhook_secret_enc = Set(Some(
        auth_core::crypto::encrypt_token(TEST_OAUTH_ENCRYPTION_KEY, &whsec).expect("encrypt"),
    ));
    let row = active.update(&app.state.db).await.expect("set secret");
    Fx {
        app,
        gitlab,
        owner_email: owner.email,
        owner_password: owner.password,
        tp,
        row,
        open_status,
        done_status,
    }
}

/// API の応答の Issue。`id` と `iid` は違う値にする。
fn issue(iid: i64, title: &str, extra: Value) -> Value {
    let mut value = json!({
        "id": 90_000 + iid, "iid": iid, "project_id": REPO_ID, "title": title,
        "description": "本文", "state": "opened", "labels": ["a::b", "bug"],
        "assignees": [{ "id": 1, "username": "alice" }],
        "confidential": false, "issue_type": "issue",
        "web_url": format!("https://gitlab.example.org/group/sub/app/-/issues/{iid}"),
        "updated_at": "2026-12-01T00:00:00Z",
    });
    for (key, v) in extra.as_object().expect("object") {
        value[key] = v.clone();
    }
    value
}

fn event(iid: i64) -> Value {
    json!({
        "object_kind": "issue",
        "event_type": "issue",
        "user": { "id": 1, "username": "alice" },
        "project": { "id": REPO_ID, "path_with_namespace": "group/sub/app" },
        "object_attributes": {
            "id": 90_000 + iid, "iid": iid, "type": "Issue", "action": "update",
            "title": "配信の題は使わない", "confidential": false,
        },
    })
}

impl Fx {
    fn issue_path(&self, iid: i64) -> String {
        self.gitlab
            .api(&format!("/projects/{REPO_ID}/issues/{iid}"))
    }

    async fn mount_issue(&self, iid: i64, body: Value) {
        Mock::given(method("GET"))
            .and(path(self.issue_path(iid)))
            .and(header("private-token", GITLAB_BOT_TOKEN))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&self.gitlab.server)
            .await;
    }

    async fn mount_put(&self, iid: i64, body: Value) {
        Mock::given(method("PUT"))
            .and(path(self.issue_path(iid)))
            .and(header("private-token", GITLAB_BOT_TOKEN))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&self.gitlab.server)
            .await;
    }

    async fn put_bodies(&self) -> Vec<Value> {
        self.gitlab
            .server
            .received_requests()
            .await
            .expect("requests")
            .iter()
            .filter(|r| r.method.as_str() == "PUT")
            .map(|r| serde_json::from_slice(&r.body).expect("json body"))
            .collect()
    }

    /// 署名して配信し、積まれたジョブをワーカーの代わりに処理する。
    async fn deliver(&self, body: &Value) -> Result<(), String> {
        let body = serde_json::to_vec(body).expect("body");
        let id = Uuid::new_v4().to_string();
        let timestamp = chrono::Utc::now().timestamp().to_string();
        let mut mac = Hmac::<Sha256>::new_from_slice(&KEY_BYTES).expect("hmac key");
        mac.update(format!("{id}.{timestamp}.").as_bytes());
        mac.update(&body);
        let response = self
            .app
            .client()
            .post(format!(
                "{}/v1/gitlab/webhook/{}",
                self.app.base_url(),
                self.row.id
            ))
            .header("webhook-id", id)
            .header("webhook-timestamp", timestamp)
            .header(
                "webhook-signature",
                format!("v1,{}", STANDARD.encode(mac.finalize().into_bytes())),
            )
            .body(body)
            .send()
            .await
            .expect("send webhook");
        assert_eq!(response.status(), StatusCode::OK);
        self.run_jobs().await
    }

    async fn run_jobs(&self) -> Result<(), String> {
        let jobs = queued_jobs(&self.app, self.tp.project_id).await;
        self.app
            .state
            .db
            .execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "DELETE FROM apalis.jobs WHERE job_type = $1 AND convert_from(job, 'UTF8') LIKE $2",
                [
                    job::github_webhook::QUEUE_NAME.into(),
                    format!("%{}%", self.tp.project_id).into(),
                ],
            ))
            .await
            .expect("clear jobs");
        for job in jobs {
            job::github_webhook::process(job, Data::new(job_state(&self.app)))
                .await
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// 積まれている書き戻しジョブの件数。ペイロードは JSON なので task_id で絞る。
    async fn queued_pushes(&self, task_id: Uuid) -> i64 {
        self.app
            .state
            .db
            .query_one_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "SELECT COUNT(*) AS count FROM apalis.jobs \
                 WHERE job_type = $1 AND convert_from(job, 'UTF8') LIKE $2",
                [
                    job::github_issue_sync::QUEUE_NAME.into(),
                    format!("%{task_id}%").into(),
                ],
            ))
            .await
            .expect("count push jobs")
            .expect("count row")
            .try_get("", "count")
            .expect("count column")
    }

    async fn import(&self) {
        job::github_issue_sync::process(
            job::github_issue_sync::GithubIssueSyncJob::Import {
                project_id: self.tp.project_id,
                lock_token: None,
            },
            Data::new(job_state(&self.app)),
        )
        .await
        .expect("import");
    }

    async fn push(&self, task_id: Uuid) -> Result<(), String> {
        service::github::sync::push_task(
            &self.app.state.db,
            &self.app.state.http_client,
            &self.app.state.settings,
            task_id,
        )
        .await
        .map_err(|e| e.to_string())
    }

    async fn tasks(&self) -> Vec<tasks::Model> {
        tasks::Entity::find()
            .filter(tasks::Column::ProjectId.eq(self.tp.project_id))
            .all(&self.app.state.db)
            .await
            .expect("query tasks")
    }

    async fn only_task(&self) -> tasks::Model {
        let mut rows = self.tasks().await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        rows.remove(0)
    }

    async fn link(&self) -> github_issue_links::Model {
        github_issue_links::Entity::find()
            .filter(github_issue_links::Column::ProjectId.eq(self.tp.project_id))
            .one(&self.app.state.db)
            .await
            .expect("query link")
            .expect("link row")
    }

    /// 利用者がタスクを書き換えたのと同じ状態にする（書き戻しの要求を立てる）。
    async fn edit_task(&self, title: &str, body: &str, status: Uuid) -> Uuid {
        let task = self.only_task().await;
        let id = task.id;
        let ctx = service::events::task::TaskEventContext {
            project_id: task.project_id,
            task_id: id,
            actor_id: None,
            notify: false,
        };
        let mut active: tasks::ActiveModel = task.into();
        active.title = Set(title.into());
        active.description = Set(Some(body.into()));
        active.status_id = Set(status);
        active.update(&self.app.state.db).await.expect("edit task");
        assert!(
            service::events::task::dispatch(
                &self.app.state.db,
                &ctx,
                service::events::task::TaskEvent::Updated
            )
            .await
            .expect("mark")
            .pending_push
        );
        id
    }
}

#[tokio::test]
async fn an_issue_event_fetches_by_iid_and_creates_then_updates_the_task() {
    let fx = setup().await;
    fx.mount_issue(12, issue(12, "API の題", json!({}))).await;
    fx.deliver(&event(12)).await.expect("process");
    let task = fx.only_task().await;
    assert_eq!(task.title, "API の題", "配信の本文は使わない");
    assert_eq!(task.description.as_deref(), Some("本文"));
    assert_eq!(task.status_id, fx.open_status);
    assert_eq!(fx.link().await.github_number, 12, "番号は iid");
    let source = service::forge::issue_source::find_for_task(&fx.app.state.db, task.id)
        .await
        .expect("query source")
        .expect("source");
    assert_eq!(
        source.html_url,
        format!("{}/group/sub/app/-/issues/12", fx.gitlab.url)
    );
    // 担当者と label とコメントは写さない
    assert_eq!(task.priority, tasks::TaskPriority::Medium);
    let extras: i64 = fx
        .app
        .state
        .db
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT (SELECT COUNT(*) FROM task_assignees WHERE task_id = $1) \
                  + (SELECT COUNT(*) FROM task_labels WHERE task_id = $1) \
                  + (SELECT COUNT(*) FROM task_comments WHERE task_id = $1) AS n",
            [task.id.into()],
        ))
        .await
        .expect("count")
        .expect("row")
        .try_get("", "n")
        .expect("n");
    assert_eq!(extras, 0);

    fx.gitlab.reset().await;
    fx.mount_issue(12, issue(12, "直した題", json!({ "state": "closed" })))
        .await;
    fx.deliver(&event(12)).await.expect("process");
    let task = fx.only_task().await;
    assert_eq!(task.title, "直した題");
    assert_eq!(task.status_id, fx.done_status);
}

/// GitLab だけを設定した構成でも、タスクの更新はその場で書き戻しのジョブを積む（掃き出しを待たない）。
#[tokio::test]
async fn a_task_update_queues_the_push_when_only_gitlab_is_configured() {
    let mut fx = setup().await;
    assert!(fx.app.state.settings.github_app.is_none());
    assert!(fx.app.state.settings.forgejo.is_none());
    fx.mount_issue(12, issue(12, "題", json!({}))).await;
    fx.deliver(&event(12)).await.expect("process");
    let task = fx.only_task().await;
    assert_eq!(fx.queued_pushes(task.id).await, 0);

    fx.app
        .login_session_no_content(&fx.owner_email.clone(), &fx.owner_password.clone())
        .await;
    let path = format!(
        "/v1/tenants/{}/projects/{}/tasks/{}",
        fx.tp.tenant_id, fx.tp.project_id, task.id
    );
    let response = fx
        .app
        .put_json_with_session(&path, json!({ "title": "直した題" }))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(fx.queued_pushes(task.id).await, 1);
}

#[tokio::test]
async fn the_import_endpoint_is_for_a_gitlab_connected_project() {
    let mut fx = setup().await;
    let owner = fx.app.insert_user(false, false).await;
    let connected = fx.app.insert_tenant_project(owner.id).await;
    let bare = fx.app.insert_tenant_project(owner.id).await;
    crate::common::insert_gitlab_integration(
        &fx.app.state.db,
        connected.project_id,
        &fx.gitlab.url,
        "group/sub",
        "app",
        REPO_ID,
        owner.id,
    )
    .await;
    fx.app
        .login_session_no_content(&owner.email, &owner.password)
        .await;
    for (tp, expected) in [
        (&bare, StatusCode::NOT_FOUND),
        (&connected, StatusCode::ACCEPTED),
        (&connected, StatusCode::CONFLICT),
        // 管理していないプロジェクトは断る
        (&fx.tp, StatusCode::FORBIDDEN),
    ] {
        let path = format!(
            "/v1/tenants/{}/projects/{}/gitlab/import",
            tp.tenant_id, tp.project_id
        );
        let response = fx.app.post_json_with_session(&path, json!({})).await;
        assert_eq!(response.status(), expected);
    }
}

#[tokio::test]
async fn confidential_issues_and_work_items_never_become_tasks() {
    let fx = setup().await;
    // 配信が機密と言わなくても、取り直した答えを見る
    fx.mount_issue(1, issue(1, "秘密", json!({ "confidential": true })))
        .await;
    fx.mount_issue(2, issue(2, "作業", json!({ "issue_type": "task" })))
        .await;
    fx.mount_issue(3, issue(3, "障害", json!({ "issue_type": "incident" })))
        .await;
    for iid in 1..=3 {
        fx.deliver(&event(iid)).await.expect("process");
    }
    assert!(fx.tasks().await.is_empty());

    // 配信の側で機密か work item と分かる物は、取りに行かない
    let before = fx.gitlab.server.received_requests().await.unwrap().len();
    let mut confidential = event(1);
    confidential["event_type"] = json!("confidential_issue");
    let mut flagged = event(1);
    flagged["object_attributes"]["confidential"] = json!(true);
    let mut work_item = event(2);
    work_item["object_attributes"]["type"] = json!("Task");
    for body in [confidential, flagged, work_item] {
        fx.deliver(&body).await.expect("process");
    }
    assert_eq!(
        fx.gitlab.server.received_requests().await.unwrap().len(),
        before
    );
}

#[tokio::test]
async fn the_import_reads_every_page_and_skips_confidential_and_work_items() {
    let fx = setup().await;
    let list = fx.gitlab.api(&format!("/projects/{REPO_ID}/issues"));
    for (page, next, items) in [
        (
            1,
            "2",
            json!([
                issue(1, "一つ目", json!({})),
                issue(2, "秘密", json!({ "confidential": true })),
            ]),
        ),
        (
            2,
            "",
            json!([
                issue(3, "作業", json!({ "issue_type": "task" })),
                issue(4, "四つ目", json!({})),
            ]),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(list.clone()))
            .and(query_param("page", page.to_string()))
            .and(header("private-token", GITLAB_BOT_TOKEN))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-next-page", next)
                    .set_body_json(items),
            )
            .expect(1)
            .mount(&fx.gitlab.server)
            .await;
    }
    fx.import().await;
    let mut titles: Vec<_> = fx.tasks().await.into_iter().map(|t| t.title).collect();
    titles.sort();
    assert_eq!(titles, ["一つ目", "四つ目"]);
}

/// 取り込んだ後に機密になった Issue は、読み込みも書き戻しもしない。機密を外せば再開する。
#[tokio::test]
async fn an_issue_that_became_confidential_is_left_alone_in_both_directions() {
    let fx = setup().await;
    fx.mount_issue(12, issue(12, "公開の題", json!({}))).await;
    fx.deliver(&event(12)).await.expect("process");

    fx.gitlab.reset().await;
    fx.mount_issue(12, issue(12, "機密の題", json!({ "confidential": true })))
        .await;
    fx.deliver(&event(12)).await.expect("process");
    assert_eq!(fx.only_task().await.title, "公開の題");

    let id = fx
        .edit_task("タスクの題", "タスクの本文", fx.open_status)
        .await;
    fx.push(id).await.expect("push");
    assert!(fx.put_bodies().await.is_empty());
    let link = fx.link().await;
    assert!(!link.pending_push);
    assert!(link.push_failed_at.is_some(), "書かずにやめたことを控える");
    assert_eq!(link.push_failure_status, None, "ホストは断っていない");

    fx.gitlab.reset().await;
    fx.mount_issue(12, issue(12, "公開に戻した題", json!({})))
        .await;
    fx.deliver(&event(12)).await.expect("process");
    assert_eq!(fx.only_task().await.title, "公開に戻した題");
}

/// 書き戻しは quick action を実行させず、跳ね返りの配信で字が変わらず、書き戻しも繰り返さない。
#[tokio::test]
async fn a_write_back_neutralises_quick_actions_and_does_not_loop() {
    let fx = setup().await;
    fx.mount_issue(12, issue(12, "題", json!({}))).await;
    fx.deliver(&event(12)).await.expect("process");

    let body = "説明\n/make_confidential\n/move other/project\n/assign @bob\n/close\n/usr/bin";
    let sent =
        "説明\n\\/make_confidential\n\\/move other/project\n\\/assign @bob\n\\/close\n/usr/bin";
    let written = issue(
        12,
        "新しい題 /close",
        json!({ "description": sent, "state": "closed", "updated_at": "2026-12-02T00:00:00Z" }),
    );
    fx.mount_put(12, written.clone()).await;
    let id = fx.edit_task("新しい題\n/close", body, fx.done_status).await;
    fx.push(id).await.expect("push");
    assert_eq!(
        fx.put_bodies().await,
        [json!({ "title": "新しい題 /close", "description": sent, "state_event": "close" })]
    );

    // 跳ね返り: GitLab は送った字を持つ（題は 1 行にして送っている）
    fx.gitlab.reset().await;
    fx.mount_issue(12, written).await;
    fx.deliver(&event(12)).await.expect("process");
    let task = fx.only_task().await;
    assert_eq!(task.title, "新しい題\n/close", "字は変わらない");
    assert_eq!(task.description.as_deref(), Some(body), "字は変わらない");
    assert!(!fx.link().await.pending_push);
    fx.push(task.id).await.expect("push again");
    assert!(fx.put_bodies().await.is_empty(), "繰り返し書かない");
}

/// GitLab と同じに字を整えて持つ偽の Issue。題は前後の空白を落とし、説明は `\r` を消して
/// 末尾の空白を落とす。
#[derive(Clone)]
struct StoredIssue(Arc<Mutex<Value>>);

impl Respond for StoredIssue {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let mut stored = self.0.lock().expect("lock");
        let mut delay = Duration::ZERO;
        if request.method.as_str() == "PUT" {
            let put: Value = serde_json::from_slice(&request.body).expect("json body");
            let ascii_space = |c: char| c.is_ascii_whitespace() || c == '\u{b}' || c == '\0';
            stored["title"] = put["title"]
                .as_str()
                .expect("title")
                .trim_matches(ascii_space)
                .into();
            stored["description"] = put["description"]
                .as_str()
                .expect("description")
                .replace('\r', "")
                .trim_end_matches(ascii_space)
                .into();
            stored["state"] = match put["state_event"].as_str() {
                Some("close") => "closed",
                _ => "opened",
            }
            .into();
            stored["updated_at"] = "2026-12-02T00:00:00Z".into();
            // この間に利用者がタスクを保存できるようにする
            delay = Duration::from_millis(1500);
        }
        ResponseTemplate::new(200)
            .set_body_json(stored.clone())
            .set_delay(delay)
    }
}

impl Fx {
    async fn mount_stored_issue(&self, iid: i64, body: Value) {
        let stored = StoredIssue(Arc::new(Mutex::new(body)));
        for verb in ["GET", "PUT"] {
            Mock::given(method(verb))
                .and(path(self.issue_path(iid)))
                .and(header("private-token", GITLAB_BOT_TOKEN))
                .respond_with(stored.clone())
                .mount(&self.gitlab.server)
                .await;
        }
    }
}

/// 送信中に保存した字は、GitLab が送った字を整えて返しても上書きされず、次の書き戻しで届く。
#[tokio::test]
async fn a_save_during_the_write_back_survives_the_echo_of_normalised_text() {
    for (title, body) in [
        ("送る題\n二行目", "本文"),
        ("送る題", "一行目\r\n二行目"),
        ("送る題", "末尾に改行\n\n"),
        ("  前後に空白  ", "本文"),
    ] {
        let fx = setup().await;
        fx.mount_stored_issue(12, issue(12, "題", json!({}))).await;
        fx.deliver(&event(12)).await.expect("process");
        let id = fx.edit_task(title, body, fx.open_status).await;

        let save_during_put = async {
            while fx.put_bodies().await.is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            fx.edit_task("後で保存した題", "後で保存した本文", fx.open_status)
                .await;
        };
        let (pushed, ()) = tokio::join!(fx.push(id), save_during_put);
        pushed.expect("push");
        assert!(fx.link().await.pending_push, "{title:?} {body:?}");

        // 跳ね返り
        fx.deliver(&event(12)).await.expect("process");
        let task = fx.only_task().await;
        assert_eq!(task.title, "後で保存した題", "{title:?} {body:?}");
        assert_eq!(task.description.as_deref(), Some("後で保存した本文"));

        fx.push(id).await.expect("push the newer save");
        let puts = fx.put_bodies().await;
        assert_eq!(puts.len(), 2, "{puts:?}");
        assert_eq!(puts[1]["description"], "後で保存した本文");
    }
}

/// GitLab から読んだままの改行（CRLF）は、保存し直しただけでは書き戻さない。
#[tokio::test]
async fn text_read_from_gitlab_is_not_written_back_unchanged() {
    let fx = setup().await;
    fx.mount_stored_issue(
        12,
        issue(12, "題", json!({ "description": "一行目\r\n二行目\r\n" })),
    )
    .await;
    fx.deliver(&event(12)).await.expect("process");
    let id = fx
        .edit_task("題", "一行目\r\n二行目\r\n", fx.open_status)
        .await;
    fx.push(id).await.expect("push");
    assert!(fx.put_bodies().await.is_empty());
    assert!(!fx.link().await.pending_push);

    // 題の書き戻しをやめた後に題が Issue の内容へ戻れば、CRLF のままの説明文も揃っている
    fx.gitlab.reset().await;
    let crlf = |title| issue(12, title, json!({ "description": "一行目\r\n二行目\r\n" }));
    fx.mount_issue(12, crlf("題")).await;
    Mock::given(method("PUT"))
        .and(path(fx.issue_path(12)))
        .respond_with(ResponseTemplate::new(403))
        .mount(&fx.gitlab.server)
        .await;
    fx.edit_task("断られる題", "一行目\r\n二行目\r\n", fx.open_status)
        .await;
    fx.push(id).await.expect("push");
    assert_eq!(fx.link().await.push_failure_status, Some(403));
    fx.gitlab.reset().await;
    fx.mount_issue(12, crlf("Issue で直した題")).await;
    fx.deliver(&event(12)).await.expect("process");
    assert_eq!(fx.link().await.push_failed_at, None);
}

/// 本文に触らない開閉では、GitLab が字を整えて持っていても説明文の印を保つ（TASK-884）。
#[tokio::test]
async fn closing_the_issue_keeps_mentions_in_the_description() {
    let fx = setup().await;
    fx.mount_issue(12, issue(12, "題", json!({}))).await;
    fx.deliver(&event(12)).await.expect("process");
    let owner = fx.only_task().await.created_by;
    let description = format!("<@{owner}> 確認  \r\n");
    fx.mount_put(12, issue(12, "題", json!({}))).await;
    let id = fx.edit_task("題", &description, fx.open_status).await;
    fx.push(id).await.expect("push");
    let sent = fx.put_bodies().await[0]["description"].clone();
    assert!(!sent.as_str().expect("description").contains("<@"));

    // 2 回目は、本文のハッシュの列を足す前の行と同じにして、整えた字との比較で決めさせる
    for (state, status) in [("closed", fx.done_status), ("opened", fx.open_status)] {
        fx.gitlab.reset().await;
        fx.mount_issue(
            12,
            issue(12, "題", json!({ "description": sent, "state": state })),
        )
        .await;
        fx.deliver(&event(12)).await.expect("process");
        let task = fx.only_task().await;
        assert_eq!(task.status_id, status, "{state}");
        assert_eq!(task.description.as_ref(), Some(&description), "{state}");
        let mut link: github_issue_links::ActiveModel = fx.link().await.into();
        link.synced_body_hash = Set(None);
        link.update(&fx.app.state.db).await.expect("clear hash");
    }
}

#[tokio::test]
async fn rate_limits_are_retried_and_permanent_refusals_are_dropped() {
    let fx = setup().await;
    let limited = || ResponseTemplate::new(429).insert_header("retry-after", "30");
    Mock::given(method("GET"))
        .and(path(fx.issue_path(12)))
        .respond_with(limited())
        .mount(&fx.gitlab.server)
        .await;
    fx.deliver(&event(12))
        .await
        .expect_err("429 はジョブを失敗にして再試行させる");
    assert!(fx.tasks().await.is_empty());

    fx.gitlab.reset().await;
    fx.mount_issue(12, issue(12, "題", json!({}))).await;
    fx.deliver(&event(12)).await.expect("process");
    let id = fx.edit_task("直した", "本文", fx.open_status).await;
    Mock::given(method("PUT"))
        .and(path(fx.issue_path(12)))
        .respond_with(limited())
        .mount(&fx.gitlab.server)
        .await;
    fx.push(id).await.expect_err("429 は再試行");
    assert!(fx.link().await.pending_push, "要求は残す");

    fx.gitlab.reset().await;
    fx.mount_issue(12, issue(12, "題", json!({}))).await;
    Mock::given(method("PUT"))
        .and(path(fx.issue_path(12)))
        .respond_with(ResponseTemplate::new(403))
        .mount(&fx.gitlab.server)
        .await;
    fx.push(id).await.expect("403 は直らないので終える");
    let link = fx.link().await;
    assert!(!link.pending_push);
    assert_eq!(link.push_failure_status, Some(403));
    assert!(link.push_failed_at.is_some());
}

/// 連携を解除した後に処理される配信は、何も読まず何も書かない。
#[tokio::test]
async fn an_event_after_disconnect_writes_nothing() {
    let fx = setup().await;
    fx.mount_issue(12, issue(12, "題", json!({}))).await;
    // 配信を積んでから解除する
    let job = job::github_webhook::GithubWebhookJob {
        integration_id: fx.row.id,
        project_id: fx.tp.project_id,
        event: "gitlab:Issue Hook".into(),
        delivery_id: Some("d".into()),
        payload: Value::Null,
        forge_event: Some(service::forge::events::ForgeEvent::Issue {
            repo: service::forge::events::ForgeRepo {
                host: "gitlab".into(),
                host_url: fx.gitlab.url.clone(),
                repo_owner: "group/sub".into(),
                repo_name: "app".into(),
            },
            number: 12,
        }),
        backfill_page: None,
        host_retry: 0,
        resume_commit_sync: false,
    };
    forge_integrations::Entity::delete_by_id(fx.row.id)
        .exec(&fx.app.state.db)
        .await
        .expect("delete row");
    job::github_webhook::process(job, Data::new(job_state(&fx.app)))
        .await
        .expect("process");
    assert!(fx.tasks().await.is_empty());
    assert!(
        fx.gitlab
            .server
            .received_requests()
            .await
            .unwrap()
            .is_empty()
    );
}
