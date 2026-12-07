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
    assert_eq!(closed.github_state, "closed");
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

    assert_eq!(
        fx.post_issue_event(
            "opened",
            issue(
                &fx.mock,
                7,
                "ログインが落ちる",
                "open",
                "2026-12-01T00:00:00Z"
            )
        )
        .await,
        200
    );
    fx.run_webhook_jobs().await;
    let link = fx.link(7).await.expect("issue 7 is linked");
    assert_eq!(link.integration_id, fx.row.id);
    let task = fx.task(link.task_id).await;
    assert_eq!(
        (task.title.as_str(), task.status_id),
        ("ログインが落ちる", fx.todo)
    );

    fx.post_issue_event(
        "edited",
        issue(
            &fx.mock,
            7,
            "ログインが落ちる（Safari）",
            "open",
            "2026-12-01T00:01:00Z",
        ),
    )
    .await;
    fx.run_webhook_jobs().await;
    assert_eq!(
        fx.task(link.task_id).await.title,
        "ログインが落ちる（Safari）"
    );

    fx.post_issue_event(
        "closed",
        issue(
            &fx.mock,
            7,
            "ログインが落ちる（Safari）",
            "closed",
            "2026-12-01T00:02:00Z",
        ),
    )
    .await;
    fx.run_webhook_jobs().await;
    let closed = fx.task(link.task_id).await;
    assert_eq!(closed.status_id, fx.done);
    assert!(closed.completed_at.is_some());

    // 遅れて届いた古いイベントは巻き戻さない
    fx.post_issue_event(
        "reopened",
        issue(&fx.mock, 7, "古い題", "open", "2026-12-01T00:00:30Z"),
    )
    .await;
    fx.run_webhook_jobs().await;
    assert_eq!(fx.task(link.task_id).await.status_id, fx.done);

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
    assert!(
        fx.link(7).await.is_none(),
        "解除で Issue のリンクも消えている"
    );

    // 対照: 今の世代の配信は反映する
    fx.post_issue_event(
        "opened",
        issue(&fx.mock, 9, "繋ぎ直した後", "open", "2026-12-01T00:05:00Z"),
    )
    .await;
    fx.run_webhook_jobs().await;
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
    assert!(!fx.link(2).await.expect("link 2").pending_push);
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
