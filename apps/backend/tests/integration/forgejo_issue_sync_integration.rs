//! Forgejo の Issue ↔ タスクの同期（TASK-667）。
//!
//! 取り込み（`POST .../forgejo/import`）、`issues` の Webhook による反映、タスク更新の書き戻し。
//! GitHub App を設定しない（Forgejo だけが有効な）状態で動くことを確かめる。

use crate::common::forgejo::{ForgejoMock, authorization, bot_auth};
use crate::common::{TestApp, TestTenantProject};
use crate::forge_commit_links_integration::{insert_status, job_state, queued_jobs};
use crate::forgejo_webhook_integration::{connect_row, insert_state_status, sign};
use apalis::prelude::Data;
use axum::http::StatusCode;
use entity::{forge_integrations, github_issue_links, task_activities, tasks};
use job::github_issue_sync::{GithubIssueSyncJob, process};
use sea_orm::{ColumnTrait, EntityTrait, ModelTrait, QueryFilter, QueryOrder};
use serde_json::{Value, json};
use uuid::Uuid;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, ResponseTemplate};

const OWNER: &str = "org";
const NAME: &str = "app";
const SECRET: &str = "issue-hook-secret";

struct Fx {
    app: TestApp,
    mock: ForgejoMock,
    owner_id: Uuid,
    owner_email: String,
    owner_password: String,
    tp: TestTenantProject,
    todo: Uuid,
    done: Uuid,
    repo_id: i64,
    row: forge_integrations::Model,
}

async fn setup() -> Fx {
    let mock = ForgejoMock::start().await;
    let mut app = TestApp::new_with_forgejo(&mock.url).await;
    // GitHub App を設定しない状態で確かめる。ジョブは `job_state` がここから設定を写す
    // （同じプロセスで先に走った GitHub の試験が環境変数を残していることがある）
    app.state.settings.github_app = None;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let todo = insert_status(&app, tp.project_id).await;
    let done = insert_state_status(&app, tp.project_id, false).await;
    let repo_id = (Uuid::new_v4().as_u128() % 1_000_000_000) as i64 + 1;
    let row = connect_row(&app, &mock, tp.project_id, repo_id, SECRET, owner.id).await;
    Fx {
        app,
        mock,
        owner_id: owner.id,
        owner_email: owner.email,
        owner_password: owner.password,
        tp,
        todo,
        done,
        repo_id,
        row,
    }
}

fn issue(mock: &ForgejoMock, number: i64, title: &str, state: &str, updated_at: &str) -> Value {
    json!({
        "number": number,
        "title": title,
        "body": format!("本文 {number}"),
        "state": state,
        "html_url": format!("{}/{OWNER}/{NAME}/issues/{number}", mock.url),
        "updated_at": updated_at,
    })
}

impl Fx {
    fn import_path(&self) -> String {
        format!(
            "/v1/tenants/{}/projects/{}/forgejo/import",
            self.tp.tenant_id, self.tp.project_id
        )
    }

    /// Issue の一覧を `total` 件、50 件ずつのページで返す（Bot・`type=issues` のときだけ）。
    async fn mount_issues(&self, total: i64) {
        let last = (total + 49) / 50;
        for page in 1..=last {
            let items: Vec<Value> = ((page - 1) * 50 + 1..=(page * 50).min(total))
                .map(|n| {
                    let state = if n % 2 == 0 { "closed" } else { "open" };
                    issue(
                        &self.mock,
                        n,
                        &format!("issue {n}"),
                        state,
                        "2026-12-01T00:00:00Z",
                    )
                })
                .collect();
            // 本物と同じく、どのページにも `Link` を付け、続きは `rel="next"` で示す
            let link = |page: i64, rel: &str| {
                format!(
                    "<{}{}?page={page}&limit=50>; rel=\"{rel}\"",
                    self.mock.server.uri(),
                    self.mock.api(&format!("/repos/{OWNER}/{NAME}/issues")),
                )
            };
            let mut links = vec![link(last, "last"), link(1, "first")];
            if page < last {
                links.push(link(page + 1, "next"));
            }
            let response = ResponseTemplate::new(200)
                .insert_header("X-Total-Count", total.to_string().as_str())
                .insert_header("Link", links.join(",").as_str())
                .set_body_json(items);
            Mock::given(method("GET"))
                .and(path(
                    self.mock.api(&format!("/repos/{OWNER}/{NAME}/issues")),
                ))
                .and(query_param("state", "all"))
                .and(query_param("type", "issues"))
                .and(query_param("page", page.to_string()))
                .and(query_param("limit", "50"))
                .and(header("authorization", bot_auth().as_str()))
                .respond_with(response)
                .mount(&self.mock.server)
                .await;
        }
    }

    async fn mount_edit_issue(&self, number: i64, status: u16) {
        let response = if status == 200 {
            ResponseTemplate::new(200).set_body_json(issue(
                &self.mock,
                number,
                "edited",
                "open",
                "2026-12-02T00:00:00Z",
            ))
        } else {
            ResponseTemplate::new(status)
        };
        Mock::given(method("PATCH"))
            .and(path(
                self.mock
                    .api(&format!("/repos/{OWNER}/{NAME}/issues/{number}")),
            ))
            .and(header("authorization", bot_auth().as_str()))
            .respond_with(response)
            .mount(&self.mock.server)
            .await;
    }

    /// `GET .../issues/{n}`（配信のジョブの取り直し）に 1 回だけ `response` を返す。
    /// 先に積んだものから順に使われる
    async fn serve_issue(&self, number: i64, response: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path(
                self.mock
                    .api(&format!("/repos/{OWNER}/{NAME}/issues/{number}")),
            ))
            .and(header("authorization", bot_auth().as_str()))
            .respond_with(response)
            .up_to_n_times(1)
            .mount(&self.mock.server)
            .await;
    }

    async fn serve_issue_json(&self, issue: Value) {
        let number = issue["number"].as_i64().expect("number");
        self.serve_issue(number, ResponseTemplate::new(200).set_body_json(issue))
            .await;
    }

    /// `PATCH .../issues/{number}` を `delay` だけ遅らせて 200 で返す
    async fn mount_slow_edit_issue(&self, number: i64, delay: std::time::Duration) {
        Mock::given(method("PATCH"))
            .and(path(
                self.mock
                    .api(&format!("/repos/{OWNER}/{NAME}/issues/{number}")),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(issue(
                        &self.mock,
                        number,
                        "edited",
                        "open",
                        "2026-12-02T00:00:00Z",
                    ))
                    .set_delay(delay),
            )
            .mount(&self.mock.server)
            .await;
    }

    /// Issue の `GET` / `PATCH` を受けた順（`"GET"` / `"PATCH"`）
    async fn issue_calls(&self, number: i64) -> Vec<String> {
        let target = self
            .mock
            .api(&format!("/repos/{OWNER}/{NAME}/issues/{number}"));
        self.mock
            .server
            .received_requests()
            .await
            .expect("received requests")
            .into_iter()
            .filter(|r| r.url.path() == target)
            .map(|r| r.method.to_string())
            .collect()
    }

    async fn post_issue_event(&self, action: &str, issue: Value) -> u16 {
        let body = serde_json::to_vec(&json!({
            "action": action,
            "issue": issue,
            "repository": {
                "id": self.repo_id,
                "name": NAME,
                "owner": { "id": 1, "login": OWNER },
                "html_url": format!("{}/{OWNER}/{NAME}", self.mock.url),
            },
            "sender": { "id": 1, "login": "yupix" },
        }))
        .expect("serialize");
        self.app
            .client()
            .post(format!("{}/v1/forgejo/webhook", self.app.base_url()))
            .header("content-type", "application/json")
            .header("X-Forgejo-Event", "issues")
            .header("X-Forgejo-Delivery", Uuid::new_v4().to_string())
            .header("X-Forgejo-Signature", sign(SECRET, &body))
            .body(body)
            .send()
            .await
            .expect("post webhook")
            .status()
            .as_u16()
    }

    /// 積まれた Webhook のジョブをワーカーと同じ関数で処理する。
    async fn run_webhook_jobs(&self) {
        for job in queued_jobs(&self.app, self.tp.project_id).await {
            job::github_webhook::process(job, Data::new(job_state(&self.app)))
                .await
                .expect("process webhook job");
        }
        use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
        self.app
            .state
            .db
            .execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "DELETE FROM apalis.jobs WHERE convert_from(job, 'UTF8') LIKE $1",
                [format!("%{}%", self.tp.project_id).into()],
            ))
            .await
            .expect("clear jobs");
    }

    async fn run(&self, job: GithubIssueSyncJob) -> Result<(), String> {
        process(job, Data::new(job_state(&self.app)))
            .await
            .map_err(|e| e.to_string())
    }

    async fn links(&self) -> Vec<github_issue_links::Model> {
        github_issue_links::Entity::find()
            .filter(github_issue_links::Column::ProjectId.eq(self.tp.project_id))
            .order_by_asc(github_issue_links::Column::GithubNumber)
            .all(&self.app.state.db)
            .await
            .expect("query links")
    }

    async fn link(&self, number: i32) -> Option<github_issue_links::Model> {
        github_issue_links::Entity::find()
            .filter(github_issue_links::Column::ProjectId.eq(self.tp.project_id))
            .filter(github_issue_links::Column::GithubNumber.eq(number))
            .one(&self.app.state.db)
            .await
            .expect("query link")
    }

    async fn task(&self, id: Uuid) -> tasks::Model {
        tasks::Entity::find_by_id(id)
            .one(&self.app.state.db)
            .await
            .expect("query task")
            .expect("task")
    }
}

#[tokio::test]
async fn import_pages_through_issues_and_rejects_duplicates() {
    let mut fx = setup().await;
    fx.app
        .login_session(&fx.owner_email.clone(), &fx.owner_password.clone())
        .await;

    // 未連携・GitHub 連携中のプロジェクトは 404
    let bare = fx.app.insert_tenant_project(fx.owner_id).await;
    let github = fx.app.insert_tenant_project(fx.owner_id).await;
    crate::common::insert_github_integration(
        &fx.app.state.db,
        github.project_id,
        crate::forge_commit_links_integration::unique_installation_id(),
        OWNER,
        NAME,
        fx.owner_id,
    )
    .await;
    for other in [&bare, &github] {
        let path = format!(
            "/v1/tenants/{}/projects/{}/forgejo/import",
            other.tenant_id, other.project_id
        );
        let response = fx.app.post_json_with_session(&path, json!({})).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    // 連携中は 202。取り込み中に重ねると 409
    let accepted = fx
        .app
        .post_json_with_session(&fx.import_path(), json!({}))
        .await;
    assert_eq!(accepted.status(), StatusCode::ACCEPTED);
    let repeated = fx
        .app
        .post_json_with_session(&fx.import_path(), json!({}))
        .await;
    assert_eq!(repeated.status(), StatusCode::CONFLICT);

    // ジョブは 50 件の境界を越えた 2 ページ目まで読む
    fx.mount_issues(55).await;
    let lock_token =
        service::github::get_import_slot_token(&fx.app.state.redis_client, fx.tp.project_id)
            .await
            .expect("read import slot")
            .expect("import slot is held");
    fx.run(GithubIssueSyncJob::Import {
        project_id: fx.tp.project_id,
        lock_token: Some(lock_token),
    })
    .await
    .expect("import job");

    let links = fx.links().await;
    assert_eq!(links.len(), 55);
    assert!(links.iter().all(|l| l.integration_id == fx.row.id));
    let closed = links
        .iter()
        .find(|l| l.github_number == 2)
        .expect("issue 2");
    assert_eq!(
        closed.github_state,
        entity::github_issue_links::IssueState::Closed
    );
    let closed_task = fx.task(closed.task_id).await;
    assert_eq!(closed_task.status_id, fx.done);
    assert_eq!(closed_task.title, "issue 2");
    let open_task = fx.task(links[0].task_id).await;
    assert_eq!(open_task.status_id, fx.todo);

    let activity = task_activities::Entity::find()
        .filter(task_activities::Column::TaskId.eq(links[0].task_id))
        .one(&fx.app.state.db)
        .await
        .expect("query activity")
        .expect("activity");
    assert_eq!(activity.event_type, "github_issue_imported");
    assert_eq!(
        activity.payload,
        json!({ "repo_owner": OWNER, "repo_name": NAME, "issue_number": 1, "host": "forgejo" })
    );

    // ジョブが枠を返したので、また積める
    let again = fx
        .app
        .post_json_with_session(&fx.import_path(), json!({}))
        .await;
    assert_eq!(again.status(), StatusCode::ACCEPTED);

    // 取り込みは Bot のトークンで、`type=issues`（PR を含めない）だけを引く
    for request in fx
        .mock
        .requests(
            "GET",
            &fx.mock.api(&format!("/repos/{OWNER}/{NAME}/issues")),
        )
        .await
    {
        assert_eq!(authorization(&request), bot_auth());
        assert!(
            request
                .url
                .query_pairs()
                .any(|(k, v)| k == "type" && v == "issues")
        );
    }

    // 権限の無い利用者は 403
    fx.app.reset_session_client();
    let outsider = fx.app.insert_user(false, false).await;
    fx.app
        .login_session(&outsider.email, &outsider.password)
        .await;
    let forbidden = fx
        .app
        .post_json_with_session(&fx.import_path(), json!({}))
        .await;
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn issues_webhook_creates_updates_and_closes_tasks() {
    let fx = setup().await;

    let opened = issue(
        &fx.mock,
        7,
        "ログインが落ちる",
        "open",
        "2026-12-01T00:00:00Z",
    );
    fx.serve_issue_json(opened.clone()).await;
    assert_eq!(fx.post_issue_event("opened", opened).await, 200);
    fx.run_webhook_jobs().await;
    let link = fx.link(7).await.expect("issue 7 is linked");
    assert_eq!(link.integration_id, fx.row.id);
    let task = fx.task(link.task_id).await;
    assert_eq!(
        (task.title.as_str(), task.status_id),
        ("ログインが落ちる", fx.todo)
    );

    let edited = issue(
        &fx.mock,
        7,
        "ログインが落ちる（Safari）",
        "open",
        "2026-12-01T00:01:00Z",
    );
    fx.serve_issue_json(edited.clone()).await;
    fx.post_issue_event("edited", edited).await;
    fx.run_webhook_jobs().await;
    assert_eq!(
        fx.task(link.task_id).await.title,
        "ログインが落ちる（Safari）"
    );

    // 1 回の PATCH の途中の配信（新しい題・まだ open）でも、取り直した最終の状態を採る
    fx.serve_issue_json(issue(
        &fx.mock,
        7,
        "ログインが落ちる（Safari 17）",
        "closed",
        "2026-12-01T00:02:00Z",
    ))
    .await;
    fx.post_issue_event(
        "edited",
        issue(
            &fx.mock,
            7,
            "ログインが落ちる（Safari 17）",
            "open",
            "2026-12-01T00:02:00Z",
        ),
    )
    .await;
    fx.run_webhook_jobs().await;
    let closed = fx.task(link.task_id).await;
    assert_eq!(closed.title, "ログインが落ちる（Safari 17）");
    assert_eq!(closed.status_id, fx.done);
    assert!(closed.completed_at.is_some());

    // 同じ秒の 3 通（題 → 本文 → 状態の順に更新した 1 回の PATCH）。1 通目の取り直しが
    // 途中の状態でも、水位と同じ秒の 2 通目以降の取り直しで最終の状態になる
    let at = "2026-12-01T00:03:00Z";
    let with_body = |title: &str, body: &str, state: &str| {
        let mut value = issue(&fx.mock, 7, title, state, at);
        value["body"] = body.into();
        value
    };
    let deliveries = [
        with_body("最終の題", "本文 7", "closed"),
        with_body("最終の題", "最終の本文", "closed"),
        with_body("最終の題", "最終の本文", "open"),
    ];
    fx.serve_issue_json(deliveries[0].clone()).await;
    for _ in 0..2 {
        fx.serve_issue_json(deliveries[2].clone()).await;
    }
    for delivery in deliveries {
        fx.post_issue_event("edited", delivery).await;
    }
    fx.run_webhook_jobs().await;
    let last = fx.task(link.task_id).await;
    assert_eq!(
        (
            last.title.as_str(),
            last.description.as_deref(),
            last.status_id
        ),
        ("最終の題", Some("最終の本文"), fx.todo)
    );

    // 遅れて届いた古いイベントの本文は使わない（取り直した今の内容のまま）
    fx.serve_issue_json(with_body("最終の題", "最終の本文", "open"))
        .await;
    fx.post_issue_event(
        "closed",
        issue(&fx.mock, 7, "古い題", "closed", "2026-12-01T00:00:30Z"),
    )
    .await;
    fx.run_webhook_jobs().await;
    let unchanged = fx.task(link.task_id).await;
    assert_eq!(
        (unchanged.title.as_str(), unchanged.status_id),
        ("最終の題", fx.todo)
    );

    // 削除はタスクに触らない（受信も記録しない）
    assert_eq!(
        fx.post_issue_event(
            "deleted",
            issue(&fx.mock, 8, "消えた", "open", "2026-12-01T00:03:00Z")
        )
        .await,
        200
    );
    assert!(queued_jobs(&fx.app, fx.tp.project_id).await.is_empty());

    // 解除の前に積まれたジョブは、繋ぎ直した後に流れても書かない
    fx.post_issue_event(
        "opened",
        issue(&fx.mock, 9, "解除前", "open", "2026-12-01T00:04:00Z"),
    )
    .await;
    let stale = queued_jobs(&fx.app, fx.tp.project_id).await;
    assert_eq!(stale.len(), 1);
    fx.row
        .clone()
        .delete(&fx.app.state.db)
        .await
        .expect("disconnect");
    let reconnected = connect_row(
        &fx.app,
        &fx.mock,
        fx.tp.project_id,
        fx.repo_id,
        SECRET,
        fx.owner_id,
    )
    .await;
    fx.run_webhook_jobs().await;
    assert!(fx.link(9).await.is_none(), "前の世代のジョブは書かない");
    assert!(fx.issue_calls(9).await.is_empty(), "取り直しもしない");
    assert!(
        fx.link(7).await.is_none(),
        "解除で Issue のリンクも消えている"
    );

    // 対照: 今の世代の配信は反映する
    let after = issue(&fx.mock, 9, "繋ぎ直した後", "open", "2026-12-01T00:05:00Z");
    fx.serve_issue_json(after.clone()).await;
    fx.post_issue_event("opened", after).await;
    fx.run_webhook_jobs().await;
    assert_eq!(fx.issue_calls(9).await, ["GET"]);
    let link9 = fx.link(9).await.expect("issue 9");
    assert_eq!(link9.integration_id, reconnected.id);

    // 解除済みの GitHub の連携で読んだ結果（取り込みの途中で Forgejo へ切り替えた）は、
    // 同じ番号の Forgejo のリンクを書き換えない
    let stale_github = service::forge::integration::Integration::Github(
        service::forge::integration::GithubIntegration {
            id: Uuid::new_v4(),
            project_id: fx.tp.project_id,
            installation_id: 1,
            repo_owner: OWNER.into(),
            repo_name: NAME.into(),
            access_token_enc: String::new(),
            token_expires_at: chrono::Utc::now().into(),
            created_by: fx.owner_id,
            created_at: chrono::Utc::now().into(),
        },
    );
    service::github::sync::apply_issue(
        &fx.app.state.db,
        &stale_github,
        &service::github::sync::IssueUpdate {
            number: 9,
            content: service::github::sync::SyncedContent {
                title: "GitHub の題".into(),
                body: String::new(),
                closed: true,
            },
            updated_at: "2026-12-02T00:00:00Z".parse().unwrap(),
        },
    )
    .await
    .expect("stale apply is a no-op");
    let after = fx.link(9).await.expect("issue 9");
    assert_eq!(after.github_updated_at, link9.github_updated_at);
    assert_eq!(fx.task(after.task_id).await.title, "繋ぎ直した後");
}

#[tokio::test]
async fn task_updates_push_back_and_permanent_rejections_drop_the_request() {
    let mut fx = setup().await;
    fx.mount_issues(3).await;
    fx.run(GithubIssueSyncJob::Import {
        project_id: fx.tp.project_id,
        lock_token: None,
    })
    .await
    .expect("import job");
    let links = fx.links().await;
    assert_eq!(links.len(), 3);

    fx.app
        .login_session(&fx.owner_email.clone(), &fx.owner_password.clone())
        .await;
    let task_path = |task_id: Uuid| {
        format!(
            "/v1/tenants/{}/projects/{}/tasks/{task_id}",
            fx.tp.tenant_id, fx.tp.project_id
        )
    };

    // 成功: タスクの更新で pending_push が立ち、Bot で PATCH して下りる
    let ok = &links[0];
    fx.mount_edit_issue(1, 200).await;
    let response = fx
        .app
        .put_json_with_session(&task_path(ok.task_id), json!({ "title": "書き戻す題" }))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(fx.link(1).await.expect("link 1").pending_push);
    fx.run(GithubIssueSyncJob::Push {
        task_id: ok.task_id,
    })
    .await
    .expect("push job");
    let patches = fx
        .mock
        .requests(
            "PATCH",
            &fx.mock.api(&format!("/repos/{OWNER}/{NAME}/issues/1")),
        )
        .await;
    assert_eq!(patches.len(), 1);
    assert_eq!(authorization(&patches[0]), bot_auth());
    let sent: Value = serde_json::from_slice(&patches[0].body).expect("patch body");
    assert_eq!(sent["title"], "書き戻す題");
    assert_eq!(sent["state"], "open");
    let pushed = fx.link(1).await.expect("link 1");
    assert!(!pushed.pending_push);
    assert_eq!(
        pushed.github_updated_at.with_timezone(&chrono::Utc),
        "2026-12-02T00:00:00Z"
            .parse::<chrono::DateTime<chrono::Utc>>()
            .unwrap(),
        "PATCH の応答の時刻までウォーターマークを進める"
    );

    // 403（Bot の権限が外された）: 要求を下ろし、スイープも積み直さない
    let rejected = &links[1];
    fx.mount_edit_issue(2, 403).await;
    fx.app
        .put_json_with_session(&task_path(rejected.task_id), json!({ "title": "届かない" }))
        .await;
    fx.run(GithubIssueSyncJob::Push {
        task_id: rejected.task_id,
    })
    .await
    .expect("a permanent rejection ends the job successfully");
    let link = fx.link(2).await.expect("link 2");
    assert!(!link.pending_push);
    assert_eq!(link.push_failure_status, Some(403));
    assert!(link.push_failed_at.is_some());
    // 同じ保存で積まれていた後のジョブは、下りた要求を PATCH し直さない
    fx.run(GithubIssueSyncJob::Push {
        task_id: rejected.task_id,
    })
    .await
    .expect("a later job after a dropped request");
    let patches = fx
        .mock
        .requests(
            "PATCH",
            &fx.mock.api(&format!("/repos/{OWNER}/{NAME}/issues/2")),
        )
        .await;
    assert_eq!(patches.len(), 1, "下りた要求は送り直さない");
    let pending = service::github::sync::find_pending_push_tasks(&fx.app.state.db)
        .await
        .expect("pending tasks");
    assert!(!pending.contains(&rejected.task_id));

    // 対照: 5xx は失敗にして pending_push を残し、スイープが拾う
    let flaky = &links[2];
    fx.mount_edit_issue(3, 503).await;
    fx.app
        .put_json_with_session(&task_path(flaky.task_id), json!({ "title": "あとで" }))
        .await;
    assert!(
        fx.run(GithubIssueSyncJob::Push {
            task_id: flaky.task_id,
        })
        .await
        .is_err()
    );
    assert!(fx.link(3).await.expect("link 3").pending_push);
    let pending = service::github::sync::find_pending_push_tasks(&fx.app.state.db)
        .await
        .expect("pending tasks");
    assert!(pending.contains(&flaky.task_id));
}

#[tokio::test]
async fn issue_refresh_failures_and_import_keep_the_newer_content() {
    let fx = setup().await;
    let current = issue(
        &fx.mock,
        1,
        "配信で取った題",
        "open",
        "2026-12-01T00:00:00Z",
    );
    fx.serve_issue_json(current.clone()).await;
    fx.post_issue_event("opened", current.clone()).await;
    fx.run_webhook_jobs().await;
    let link = fx.link(1).await.expect("issue 1");

    // 取り直しの 404・403 は再試行しても直らないので、何も書かずに成功で終える
    for status in [404, 403] {
        fx.serve_issue(1, ResponseTemplate::new(status)).await;
        fx.post_issue_event(
            "edited",
            issue(&fx.mock, 1, "届かない", "closed", "2026-12-01T00:05:00Z"),
        )
        .await;
        fx.run_webhook_jobs().await;
        let after = fx.link(1).await.expect("issue 1");
        assert_eq!(after.github_updated_at, link.github_updated_at, "{status}");
        assert_eq!(fx.task(link.task_id).await.title, "配信で取った題");
    }

    // 対照: 503 はジョブを失敗にして再試行させる
    fx.serve_issue(1, ResponseTemplate::new(503)).await;
    fx.post_issue_event("edited", current.clone()).await;
    let jobs = queued_jobs(&fx.app, fx.tp.project_id).await;
    assert_eq!(jobs.len(), 1);
    for job in jobs {
        assert!(
            job::github_webhook::process(job, Data::new(job_state(&fx.app)))
                .await
                .is_err()
        );
    }

    // 取り込みの一覧はロックの外で取った写しなので、配信のジョブが反映したのと同じ秒の
    // 項目（題が違う）では巻き戻さない
    fx.mount_issues(3).await;
    fx.run(GithubIssueSyncJob::Import {
        project_id: fx.tp.project_id,
        lock_token: None,
    })
    .await
    .expect("import job");
    assert_eq!(fx.task(link.task_id).await.title, "配信で取った題");
    assert_eq!(fx.links().await.len(), 3);
}

/// 取り込み済みの Issue 1 のタスクを、セッションで `title` と `description` に書き換える。
async fn import_and_edit_task(fx: &mut Fx) -> Uuid {
    fx.mount_issues(1).await;
    fx.run(GithubIssueSyncJob::Import {
        project_id: fx.tp.project_id,
        lock_token: None,
    })
    .await
    .expect("import job");
    let task_id = fx.link(1).await.expect("link 1").task_id;
    fx.app
        .login_session(&fx.owner_email.clone(), &fx.owner_password.clone())
        .await;
    let response = fx
        .app
        .put_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/tasks/{task_id}",
                fx.tp.tenant_id, fx.tp.project_id
            ),
            json!({ "title": "書き戻す題", "description": "新しい本文" }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    task_id
}

#[tokio::test]
async fn deliveries_during_a_push_wait_and_do_not_roll_back_the_task() {
    let mut fx = setup().await;
    let task_id = import_and_edit_task(&mut fx).await;
    fx.mount_slow_edit_issue(1, std::time::Duration::from_millis(1500))
        .await;
    // 書き戻しの跳ね返りの取り直しは、書き戻した内容を返す
    let mut pushed = issue(&fx.mock, 1, "書き戻す題", "open", "2026-12-02T00:00:00Z");
    pushed["body"] = "新しい本文".into();
    fx.serve_issue_json(pushed).await;

    let (push, ()) = tokio::join!(fx.run(GithubIssueSyncJob::Push { task_id }), async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        // PATCH の途中の配信（新しい題・古い本文）
        let mut midway = issue(&fx.mock, 1, "書き戻す題", "open", "2026-12-02T00:00:00Z");
        midway["body"] = "本文 1".into();
        fx.post_issue_event("edited", midway).await;
        fx.run_webhook_jobs().await;
    });
    push.expect("push job");

    let task = fx.task(task_id).await;
    assert_eq!(
        (task.title.as_str(), task.description.as_deref()),
        ("書き戻す題", Some("新しい本文")),
        "利用者の保存を古い本文へ戻さない"
    );
    assert!(!fx.link(1).await.expect("link 1").pending_push);
    assert_eq!(fx.issue_calls(1).await, ["PATCH", "GET"]);
}

#[tokio::test]
async fn a_save_during_the_push_survives_the_bounce() {
    let mut fx = setup().await;
    let task_id = import_and_edit_task(&mut fx).await;
    fx.mount_slow_edit_issue(1, std::time::Duration::from_millis(1500))
        .await;
    // 跳ね返りの取り直しは 1 回目に送った内容を返す（時刻は書き戻しの応答と同じ秒）
    let mut pushed = issue(&fx.mock, 1, "書き戻す題", "open", "2026-12-02T00:00:00Z");
    pushed["body"] = "新しい本文".into();
    fx.serve_issue_json(pushed.clone()).await;
    let task_path = format!(
        "/v1/tenants/{}/projects/{}/tasks/{task_id}",
        fx.tp.tenant_id, fx.tp.project_id
    );

    let (push, (), status) = tokio::join!(
        fx.run(GithubIssueSyncJob::Push { task_id }),
        async {
            // 配信のジョブは書き戻しの完了を待ち、その後で取り直す
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            fx.post_issue_event("edited", pushed.clone()).await;
            fx.run_webhook_jobs().await;
        },
        async {
            // PATCH の途中で利用者がもう一度保存する
            tokio::time::sleep(std::time::Duration::from_millis(600)).await;
            fx.app
                .put_json_with_session(&task_path, json!({ "title": "保存し直した題" }))
                .await
                .status()
        }
    );
    push.expect("push job");
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        fx.task(task_id).await.title,
        "保存し直した題",
        "跳ね返りで保存し直した内容を戻さない"
    );
    assert!(fx.link(1).await.expect("link 1").pending_push);

    fx.run(GithubIssueSyncJob::Push { task_id })
        .await
        .expect("second push job");
    assert_eq!(fx.issue_calls(1).await, ["PATCH", "GET", "PATCH"]);
    let target = fx.mock.api(&format!("/repos/{OWNER}/{NAME}/issues/1"));
    let requests = fx.mock.server.received_requests().await.expect("requests");
    let last: Value = requests
        .iter()
        .rfind(|r| r.url.path() == target)
        .expect("last request")
        .body_json()
        .expect("patch body");
    assert_eq!(last["title"], "保存し直した題", "保存し直した内容を送る");
    assert!(!fx.link(1).await.expect("link 1").pending_push);
}

/// 取り込みも書き戻しと同じ Issue のロックを待つ。PATCH の後・リンクの更新の前に一覧を取っても、
/// PATCH の途中で保存し直した内容を書き戻した内容で上書きしない。
#[tokio::test]
async fn an_import_during_the_push_keeps_the_save() {
    let mut fx = setup().await;
    let task_id = import_and_edit_task(&mut fx).await;
    fx.mount_slow_edit_issue(1, std::time::Duration::from_millis(1500))
        .await;
    // 取り込みの一覧は、書き戻した内容（PATCH の応答と同じ時刻）を返す
    let mut pushed = issue(&fx.mock, 1, "書き戻す題", "open", "2026-12-02T00:00:00Z");
    pushed["body"] = "新しい本文".into();
    Mock::given(method("GET"))
        .and(path(fx.mock.api(&format!("/repos/{OWNER}/{NAME}/issues"))))
        .and(query_param("type", "issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([pushed])))
        .with_priority(1)
        .mount(&fx.mock.server)
        .await;
    let task_path = format!(
        "/v1/tenants/{}/projects/{}/tasks/{task_id}",
        fx.tp.tenant_id, fx.tp.project_id
    );

    let (push, status, import) = tokio::join!(
        fx.run(GithubIssueSyncJob::Push { task_id }),
        async {
            // PATCH の途中で利用者がもう一度保存する
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            fx.app
                .put_json_with_session(&task_path, json!({ "title": "保存し直した題" }))
                .await
                .status()
        },
        async {
            tokio::time::sleep(std::time::Duration::from_millis(600)).await;
            fx.run(GithubIssueSyncJob::Import {
                project_id: fx.tp.project_id,
                lock_token: None,
            })
            .await
        }
    );
    push.expect("push job");
    import.expect("import job");
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        fx.task(task_id).await.title,
        "保存し直した題",
        "取り込みで保存し直した内容を戻さない"
    );
    assert!(fx.link(1).await.expect("link 1").pending_push);
}

#[tokio::test]
async fn a_push_does_not_write_after_the_disconnect_commits() {
    use sea_orm::TransactionTrait;
    let mut fx = setup().await;
    let task_id = import_and_edit_task(&mut fx).await;
    fx.mount_edit_issue(1, 200).await;

    // 解除が先に行ロックを取り、書き戻しが始まった後で確定する
    let txn = fx.app.state.db.begin().await.expect("begin");
    forge_integrations::Entity::delete_by_id(fx.row.id)
        .exec(&txn)
        .await
        .expect("delete integration");
    let (push, ()) = tokio::join!(fx.run(GithubIssueSyncJob::Push { task_id }), async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        txn.commit().await.expect("commit disconnect");
    });
    push.expect("push job");
    assert!(
        fx.issue_calls(1).await.is_empty(),
        "解除した旧リポジトリへ書かない"
    );
}

#[tokio::test]
async fn a_disconnect_waits_for_the_running_push() {
    let mut fx = setup().await;
    let task_id = import_and_edit_task(&mut fx).await;
    fx.mount_slow_edit_issue(1, std::time::Duration::from_millis(1500))
        .await;
    let integration_path = format!(
        "/v1/tenants/{}/projects/{}/forgejo/integration",
        fx.tp.tenant_id, fx.tp.project_id
    );

    let (push, (status, waited)) =
        tokio::join!(fx.run(GithubIssueSyncJob::Push { task_id }), async {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let started = std::time::Instant::now();
            let status = fx.app.delete_with_session(&integration_path).await.status();
            (status, started.elapsed())
        });
    push.expect("push job");
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(
        waited >= std::time::Duration::from_millis(900),
        "解除は書き戻しの完了を待つ（{waited:?}）"
    );
    assert_eq!(fx.issue_calls(1).await, ["PATCH"]);
}
