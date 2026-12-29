//! Forgejo の Webhook（`POST /v1/forgejo/webhook`）とジョブ（TASK-667）。
//!
//! 署名は連携（hook）ごとの秘密鍵で確かめ、一致した連携だけにジョブを積む。ジョブは受信時の
//! 接続の世代（連携行の id）が残っているときだけ書き込む。

use crate::common::forgejo::{ForgejoMock, bot_auth};
use crate::common::{TEST_OAUTH_ENCRYPTION_KEY, TestApp, TestTenantProject};
use crate::forge_commit_links_integration::{
    insert_status, insert_task, job_state, queued_jobs, unique_installation_id,
};
use apalis::prelude::Data;
use entity::{
    forge_commit_links, forge_integrations, forge_pull_requests, forge_webhook_deliveries,
    project_statuses, projects, scopes::Scope, tasks,
};
use hmac::{Hmac, KeyInit, Mac};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, ModelTrait, PaginatorTrait,
    QueryFilter,
};
use serde_json::{Value, json};
use service::forge::events::ForgeRepo;
use service::forge::merge_effects::apply_merge_effects;
use service::forge::pull_requests::{PullRequestSnapshot, apply_pull_request};
use sha2::Sha256;
use uuid::Uuid;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, ResponseTemplate};

const OWNER: &str = "org";
const NAME: &str = "app";
const SECRET: &str = "hook-secret-1";

pub(crate) fn sign(secret: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac key");
    mac.update(body);
    hex::encode(mac.finalize().into_bytes())
}

fn sha(n: u8) -> String {
    format!("{n:02x}").repeat(20)
}

struct Fx {
    app: TestApp,
    mock: ForgejoMock,
    owner_id: Uuid,
    tp: TestTenantProject,
    key: String,
    todo: Uuid,
    review: Uuid,
    done: Uuid,
    task: Uuid,
    repo_id: i64,
    row: forge_integrations::Model,
}

pub(crate) async fn insert_state_status(app: &TestApp, project_id: Uuid, review: bool) -> Uuid {
    crate::common::insert_status(
        &app.state.db,
        Uuid::new_v4(),
        project_id,
        if review { "Review" } else { "Done" },
        "#888888",
        if review { 1 } else { 2 },
        if !review {
            project_statuses::StatusCategory::Done
        } else if review {
            project_statuses::StatusCategory::Review
        } else {
            project_statuses::StatusCategory::Todo
        },
        false,
        !review,
    )
    .await
    .expect("insert status")
    .id
}

/// 連携行を入れ、hook の秘密鍵を暗号化して持たせる。
pub(crate) async fn connect_row(
    app: &TestApp,
    mock: &ForgejoMock,
    project_id: Uuid,
    repo_id: i64,
    secret: &str,
    created_by: Uuid,
) -> forge_integrations::Model {
    let row = crate::common::insert_forgejo_integration(
        &app.state.db,
        project_id,
        &mock.url,
        OWNER,
        NAME,
        repo_id,
        created_by,
    )
    .await;
    let mut active: forge_integrations::ActiveModel = row.into();
    active.webhook_secret_enc = Set(Some(
        auth_core::crypto::encrypt_token(TEST_OAUTH_ENCRYPTION_KEY, secret).expect("encrypt"),
    ));
    active.update(&app.state.db).await.expect("set secret")
}

async fn setup() -> Fx {
    let mock = ForgejoMock::start().await;
    let app = TestApp::new_with_forgejo(&mock.url).await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let key = projects::Entity::find_by_id(tp.project_id)
        .one(&app.state.db)
        .await
        .expect("query project")
        .expect("project")
        .key;
    let todo = insert_status(&app, tp.project_id).await;
    let review = insert_state_status(&app, tp.project_id, true).await;
    let done = insert_state_status(&app, tp.project_id, false).await;
    let task = insert_task(&app, tp.project_id, todo, owner.id, 1).await;
    // mock のポートは試験の間で使い回されうるので、前の試験の行と重ならない id にする
    let repo_id = (Uuid::new_v4().as_u128() % 1_000_000_000) as i64 + 1;
    let row = connect_row(&app, &mock, tp.project_id, repo_id, SECRET, owner.id).await;
    Fx {
        app,
        mock,
        owner_id: owner.id,
        tp,
        key,
        todo,
        review,
        done,
        task,
        repo_id,
        row,
    }
}

impl Fx {
    async fn repo_names(&self) -> (String, String) {
        let row = forge_integrations::Entity::find_by_id(self.row.id)
            .one(&self.app.state.db)
            .await
            .expect("query row")
            .expect("row");
        let repository =
            crate::common::forge_repository(&self.app.state.db, row.repository_id).await;
        (repository.owner, repository.name)
    }

    fn repository(&self, owner: &str, name: &str) -> Value {
        json!({
            "id": self.repo_id,
            "name": name,
            "owner": { "id": 1, "login": owner },
            "html_url": format!("{}/{owner}/{name}", self.mock.url),
        })
    }

    fn push(&self, before: &str, commits: &[(&str, &str)], total: usize) -> Value {
        let commits: Vec<Value> = commits
            .iter()
            .map(|(id, message)| {
                json!({
                    "id": id,
                    "message": message,
                    "url": format!("{}/{OWNER}/{NAME}/commit/{id}", self.mock.url),
                    "author": { "name": "Yupix", "username": "yupix" },
                    "committer": { "name": "Yupix", "username": "yupix" },
                    "timestamp": "2026-12-01T00:00:00Z",
                })
            })
            .collect();
        json!({
            "ref": "refs/heads/main",
            "before": before,
            "after": sha(0xaf),
            "commits": commits,
            "total_commits": total,
            "repository": self.repository(OWNER, NAME),
            "pusher": { "id": 1, "login": "yupix" },
            "sender": { "id": 1, "login": "yupix" },
        })
    }

    fn pull_request(&self, action: &str, title: &str, draft: bool, merged: bool) -> Value {
        let html_url = format!("{}/{OWNER}/{NAME}/pulls/5", self.mock.url);
        json!({
            "action": action,
            "number": 5,
            "pull_request": {
                "number": 5,
                "title": title,
                "body": format!("Closes {}-1", self.key),
                "user": { "id": 1, "login": "yupix" },
                "state": if merged { "closed" } else { "open" },
                "draft": draft,
                "merged": merged,
                "merged_at": merged.then_some("2026-12-01T00:10:00Z"),
                "head": { "ref": "feat", "sha": sha(0x11), "repo": self.repository(OWNER, NAME) },
                "base": { "ref": "main", "sha": sha(0x22), "repo": null },
                "html_url": html_url,
                "updated_at": chrono::Utc::now(),
            },
            "repository": self.repository(OWNER, NAME),
            "sender": { "id": 1, "login": "yupix" },
        })
    }

    async fn post(&self, event: &str, body: &Value, secret: Option<&str>) -> u16 {
        self.post_as(event, &Uuid::new_v4().to_string(), body, secret)
            .await
    }

    async fn post_as(
        &self,
        event: &str,
        delivery: &str,
        body: &Value,
        secret: Option<&str>,
    ) -> u16 {
        let body = serde_json::to_vec(body).expect("serialize");
        let mut req = self
            .app
            .client()
            .post(format!("{}/v1/forgejo/webhook", self.app.base_url()))
            .header("content-type", "application/json")
            .header("X-Forgejo-Event", event)
            .header("X-Forgejo-Delivery", delivery.as_bytes());
        if let Some(secret) = secret {
            req = req.header("X-Forgejo-Signature", sign(secret, &body));
        }
        req.body(body)
            .send()
            .await
            .expect("post webhook")
            .status()
            .as_u16()
    }

    /// 積まれたジョブをワーカーと同じ関数で処理し、キューから外す（次の呼び出しで重ねて流さない）。
    async fn run_jobs(&self) {
        for job in queued_jobs(&self.app, self.tp.project_id).await {
            job::github_webhook::process(job, Data::new(job_state(&self.app)))
                .await
                .expect("process job");
        }
        self.clear_jobs().await;
    }

    async fn clear_jobs(&self) {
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

    /// この試験の連携行（`fx.row`）宛ての受信記録（鍵は `{連携行の id}:{delivery}`）。
    async fn deliveries(&self) -> u64 {
        forge_webhook_deliveries::Entity::find()
            .filter(forge_webhook_deliveries::Column::HostUrl.eq(&self.mock.url))
            .filter(
                forge_webhook_deliveries::Column::DeliveryId
                    .starts_with(format!("{}:", self.row.id)),
            )
            .count(&self.app.state.db)
            .await
            .expect("count deliveries")
    }

    async fn commit_links(&self) -> u64 {
        forge_commit_links::Entity::find()
            .filter(forge_commit_links::Column::TaskId.eq(self.task))
            .count(&self.app.state.db)
            .await
            .expect("count links")
    }

    async fn task_status(&self) -> Uuid {
        tasks::Entity::find_by_id(self.task)
            .one(&self.app.state.db)
            .await
            .expect("query task")
            .expect("task")
            .status_id
    }

    async fn pull_requests(&self) -> Vec<forge_pull_requests::Model> {
        forge_pull_requests::Entity::find()
            .filter(forge_pull_requests::Column::ProjectId.eq(self.tp.project_id))
            .all(&self.app.state.db)
            .await
            .expect("query pull requests")
    }

    /// PR のコミット一覧（Bot）。`Opened` / `Synchronize` は必ず引く。
    async fn mount_pull_request_commits(&self, commits: Value) {
        Mock::given(method("GET"))
            .and(path(
                self.mock
                    .api(&format!("/repos/{OWNER}/{NAME}/pulls/5/commits")),
            ))
            .and(header("authorization", bot_auth().as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(commits))
            .mount(&self.mock.server)
            .await;
    }
}

fn api_commit(mock: &ForgejoMock, sha: &str, message: &str) -> Value {
    json!({
        "sha": sha,
        "html_url": format!("{}/{OWNER}/{NAME}/commit/{sha}", mock.url),
        "commit": {
            "message": message,
            "author": { "name": "Yupix", "date": "2026-12-01T00:00:00Z" },
            "committer": { "name": "Yupix", "date": "2026-12-01T00:00:00Z" },
        },
        "author": { "id": 1, "login": "yupix" },
    })
}

#[tokio::test]
async fn the_signature_picks_the_integration_and_failures_leave_no_trace() {
    let fx = setup().await;
    // 同じリポジトリを別の hook（別の秘密鍵）で連携したプロジェクトと、同名の GitHub 連携
    let other = fx.app.insert_tenant_project(fx.owner_id).await;
    connect_row(
        &fx.app,
        &fx.mock,
        other.project_id,
        fx.repo_id,
        "hook-secret-2",
        fx.owner_id,
    )
    .await;
    let github = fx.app.insert_tenant_project(fx.owner_id).await;
    crate::common::insert_github_integration(
        &fx.app.state.db,
        github.project_id,
        unique_installation_id(),
        OWNER,
        NAME,
        fx.owner_id,
    )
    .await;
    let body = fx.push(&sha(1), &[(&sha(2), "chore")], 1);

    assert_eq!(fx.post("push", &body, Some("wrong-secret")).await, 403);
    assert_eq!(fx.post("push", &body, None).await, 403);
    // 一覧に無いインスタンスのリポジトリ
    let mut foreign = body.clone();
    foreign["repository"]["html_url"] = json!("https://elsewhere.example/org/app");
    assert_eq!(fx.post("push", &foreign, Some(SECRET)).await, 403);
    assert_eq!(fx.deliveries().await, 0);
    assert!(queued_jobs(&fx.app, fx.tp.project_id).await.is_empty());

    assert_eq!(fx.post("push", &body, Some(SECRET)).await, 200);
    assert_eq!(fx.deliveries().await, 1);
    assert_eq!(queued_jobs(&fx.app, fx.tp.project_id).await.len(), 1);
    assert!(queued_jobs(&fx.app, other.project_id).await.is_empty());
    assert!(queued_jobs(&fx.app, github.project_id).await.is_empty());

    assert_eq!(fx.post("push", &body, Some("hook-secret-2")).await, 200);
    assert_eq!(queued_jobs(&fx.app, other.project_id).await.len(), 1);
    assert_eq!(queued_jobs(&fx.app, fx.tp.project_id).await.len(), 1);
}

#[tokio::test]
async fn push_and_pull_request_events_link_and_move_the_task() {
    let fx = setup().await;
    fx.mount_pull_request_commits(json!([])).await;

    let body = fx.push(&sha(1), &[(&sha(2), &format!("fix {}-1", fx.key))], 1);
    assert_eq!(fx.post("push", &body, Some(SECRET)).await, 200);
    fx.run_jobs().await;
    assert_eq!(fx.commit_links().await, 1);

    // 開いた PR（Closes KEY-1）でレビュー待ちへ
    let opened = fx.pull_request("opened", "feat: login", false, false);
    assert_eq!(fx.post("pull_request", &opened, Some(SECRET)).await, 200);
    fx.run_jobs().await;
    let pr = fx.pull_requests().await.pop().expect("pull request row");
    assert_eq!(pr.number, 5);
    assert!(pr.html_url.ends_with("/org/app/pulls/5"), "{}", pr.html_url);
    assert_eq!(fx.task_status().await, fx.review);

    // 同期はヘッダーが pull_request_sync でも本文の synchronized で処理する
    let synced = fx.pull_request("synchronized", "feat: login", false, false);
    assert_eq!(
        fx.post("pull_request_sync", &synced, Some(SECRET)).await,
        200
    );
    let jobs = queued_jobs(&fx.app, fx.tp.project_id).await;
    assert_eq!(jobs.len(), 1);
    fx.run_jobs().await;
    assert!(
        !fx.mock
            .requests(
                "GET",
                &fx.mock
                    .api(&format!("/repos/{OWNER}/{NAME}/pulls/5/commits"))
            )
            .await
            .is_empty()
    );

    // マージで Closes のタスクが完了する
    let merged = fx.pull_request("closed", "feat: login", false, true);
    assert_eq!(fx.post("pull_request", &merged, Some(SECRET)).await, 200);
    fx.run_jobs().await;
    assert_eq!(fx.task_status().await, fx.done);
    assert_eq!(
        fx.pull_requests().await.pop().expect("row").state,
        entity::forge_pull_requests::PullRequestState::Merged
    );
}

#[tokio::test]
async fn a_draft_turned_ready_by_edited_requests_review_and_unhandled_actions_are_dropped() {
    let fx = setup().await;
    fx.mount_pull_request_commits(json!([])).await;

    let draft = fx.pull_request("opened", "WIP: feat", true, false);
    assert_eq!(fx.post("pull_request", &draft, Some(SECRET)).await, 200);
    fx.run_jobs().await;
    assert_eq!(fx.task_status().await, fx.todo);

    // draft の変わらない edited では動かない
    let still_draft = fx.pull_request("edited", "WIP: feat!", true, false);
    assert_eq!(
        fx.post("pull_request", &still_draft, Some(SECRET)).await,
        200
    );
    fx.run_jobs().await;
    assert_eq!(fx.task_status().await, fx.todo);

    let ready = fx.pull_request("edited", "feat", false, false);
    assert_eq!(fx.post("pull_request", &ready, Some(SECRET)).await, 200);
    fx.run_jobs().await;
    assert_eq!(fx.task_status().await, fx.review);

    let before = fx.deliveries().await;
    for action in ["label_updated", "assigned", "reviewed", "review_requested"] {
        let body = fx.pull_request(action, "feat", false, false);
        assert_eq!(
            fx.post("pull_request", &body, Some(SECRET)).await,
            200,
            "{action}"
        );
    }
    assert_eq!(fx.deliveries().await, before);
    assert!(queued_jobs(&fx.app, fx.tp.project_id).await.is_empty());
}

#[tokio::test]
async fn a_renamed_repository_updates_the_integration() {
    let fx = setup().await;
    fx.mock
        .mount_bot_repo("new-org", "renamed", fx.repo_id, true)
        .await;
    let mut body = fx.push(&sha(1), &[(&sha(2), "chore")], 1);
    body["repository"] = fx.repository("new-org", "renamed");
    assert_eq!(fx.post("push", &body, Some(SECRET)).await, 200);
    assert_eq!(fx.repo_names().await, ("new-org".into(), "renamed".into()));

    // 改名前の配信が再送されても旧名へ戻さない（旧名の API は今のリポジトリを返さない）
    let mut stale = fx.push(&sha(3), &[(&sha(4), "chore")], 1);
    stale["repository"] = fx.repository(OWNER, NAME);
    assert_eq!(fx.post("push", &stale, Some(SECRET)).await, 200);
    assert_eq!(fx.repo_names().await, ("new-org".into(), "renamed".into()));
}

/// 改名の前のラウンドと PR の行も新しい名前へ移り、マージ可否と未解決の件数は前と同じ。
/// 別のホストと別のプロジェクトの同名の行は巻き込まない。
#[tokio::test]
async fn a_rename_keeps_the_rounds_and_pull_requests_of_the_repository() {
    use crate::forge_rename_support::{seed, view};
    let fx = setup().await;
    let seeded = seed(&fx.app, &fx.row, fx.tp.tenant_id, fx.task, fx.owner_id).await;
    let before = view(&fx.app, fx.tp.project_id, fx.task).await;
    assert_eq!((before.rounds, before.blocking), (1, 1));
    assert_eq!(before.task_blocking, vec![1]);

    fx.mock
        .mount_bot_repo("new-org", "renamed", fx.repo_id, true)
        .await;
    let mut body = fx.push(&sha(1), &[(&sha(2), "chore")], 1);
    body["repository"] = fx.repository("new-org", "renamed");
    assert_eq!(fx.post("push", &body, Some(SECRET)).await, 200);
    assert_eq!(fx.repo_names().await, ("new-org".into(), "renamed".into()));

    assert_eq!(view(&fx.app, fx.tp.project_id, fx.task).await, before);
    seeded
        .assert_names(&fx.app, ("new-org", "renamed"), (OWNER, NAME))
        .await;
}

/// 新しい名前で同じ番号のラウンドが既にあれば、旧い行はそのまま残し、改名は通す。
#[tokio::test]
async fn a_rename_keeps_old_rounds_that_would_collide() {
    let fx = setup().await;
    let round = async |owner: &str, name: &str| {
        let pull_request_id = crate::common::review_pull_request(
            &fx.app.state.db,
            fx.tp.project_id,
            "forgejo",
            &fx.mock.url,
            owner,
            name,
            5,
        )
        .await;
        entity::reviews::ActiveModel {
            id: Set(Uuid::new_v4()),
            project_id: Set(fx.tp.project_id),
            pull_request_id: Set(pull_request_id),
            reviewer_id: Set(fx.owner_id),
            round: Set(1),
            head_sha: Set("a".repeat(40)),
            summary: Set(String::new()),
            created_at: Set(chrono::Utc::now().into()),
            ..Default::default()
        }
        .insert(&fx.app.state.db)
        .await
        .expect("round")
    };
    let old = round(OWNER, NAME).await;
    let new = round("new-org", "renamed").await;
    fx.mock
        .mount_bot_repo("new-org", "renamed", fx.repo_id, true)
        .await;
    let mut body = fx.push(&sha(1), &[(&sha(2), "chore")], 1);
    body["repository"] = fx.repository("new-org", "renamed");
    assert_eq!(fx.post("push", &body, Some(SECRET)).await, 200);
    assert_eq!(fx.repo_names().await, ("new-org".into(), "renamed".into()));
    for (id, want) in [(old.id, (OWNER, NAME)), (new.id, ("new-org", "renamed"))] {
        let row = entity::reviews::Entity::find_by_id(id)
            .one(&fx.app.state.db)
            .await
            .expect("query")
            .expect("round");
        let pull_request = entity::forge_pull_requests::Entity::find_by_id(row.pull_request_id)
            .one(&fx.app.state.db)
            .await
            .expect("query pull request")
            .expect("pull request");
        let repository =
            crate::common::forge_repository(&fx.app.state.db, pull_request.repository_id).await;
        assert_eq!((repository.owner.as_str(), repository.name.as_str()), want);
    }
}

#[tokio::test]
async fn an_unconfirmed_rename_keeps_the_integration() {
    let fx = setup().await;
    // 本文の名前が API で別のリポジトリを指すなら書き換えない
    fx.mock
        .mount_bot_repo("new-org", "renamed", fx.repo_id + 1, true)
        .await;
    let mut body = fx.push(&sha(1), &[(&sha(2), "chore")], 1);
    body["repository"] = fx.repository("new-org", "renamed");
    assert_eq!(fx.post("push", &body, Some(SECRET)).await, 200);
    assert_eq!(fx.repo_names().await, (OWNER.into(), NAME.into()));
}

#[tokio::test]
async fn jobs_of_a_replaced_generation_write_nothing() {
    let fx = setup().await;
    fx.mount_pull_request_commits(json!([])).await;
    let push = fx.push(&sha(1), &[(&sha(2), &format!("fix {}-1", fx.key))], 1);
    assert_eq!(fx.post("push", &push, Some(SECRET)).await, 200);
    let opened = fx.pull_request("opened", "feat", false, false);
    assert_eq!(fx.post("pull_request", &opened, Some(SECRET)).await, 200);
    let stale_jobs = queued_jobs(&fx.app, fx.tp.project_id).await;
    assert_eq!(stale_jobs.len(), 2);
    fx.clear_jobs().await;

    // 解除して繋ぎ直す（同じリポジトリ、新しい世代）。解除後の配信は 403
    fx.row
        .clone()
        .delete(&fx.app.state.db)
        .await
        .expect("disconnect");
    assert_eq!(fx.post("push", &push, Some(SECRET)).await, 403);
    let current = connect_row(
        &fx.app,
        &fx.mock,
        fx.tp.project_id,
        fx.repo_id,
        "hook-secret-3",
        fx.owner_id,
    )
    .await;

    for job in stale_jobs {
        job::github_webhook::process(job, Data::new(job_state(&fx.app)))
            .await
            .expect("stale job");
    }
    assert_eq!(fx.commit_links().await, 0);
    assert!(fx.pull_requests().await.is_empty());
    assert_eq!(fx.task_status().await, fx.todo);

    // 照合の後・適用の前に世代が替わった場合（適用の transaction で世代を押さえる）
    let repo = ForgeRepo {
        host: "forgejo".into(),
        host_url: fx.mock.url.clone(),
        repo_owner: OWNER.into(),
        repo_name: NAME.into(),
    };
    let snapshot = PullRequestSnapshot {
        title: "feat".into(),
        body: format!("Closes {}-1", fx.key),
        author_handle: "yupix".into(),
        state: "open".into(),
        draft: Some(false),
        merged_at: None,
        head_sha: sha(0x11),
        head_branch: "feat".into(),
        head_repo: None,
        html_url: format!("{}/{OWNER}/{NAME}/pulls/5", fx.mock.url),
        updated_at: chrono::Utc::now(),
    };
    let applied = apply_pull_request(
        &fx.app.state.db,
        fx.tp.project_id,
        &repo,
        5,
        snapshot.clone(),
        true,
        Some(fx.row.id),
        || async { Err(anyhow::anyhow!("取り直さない")) },
        |_| async { Ok(true) },
    )
    .await
    .expect("apply");
    assert!(!applied);
    assert!(fx.pull_requests().await.is_empty());

    // 対照: 今の世代の配信は反映される
    assert_eq!(fx.post("push", &push, Some("hook-secret-3")).await, 200);
    let jobs = queued_jobs(&fx.app, fx.tp.project_id).await;
    assert_eq!(jobs[0].integration_id, current.id);
    fx.run_jobs().await;
    assert_eq!(fx.commit_links().await, 1);

    // マージ副作用も書き込みの transaction で世代を押さえる（PR 行は今の世代で作っておく）
    assert!(
        apply_pull_request(
            &fx.app.state.db,
            fx.tp.project_id,
            &repo,
            5,
            snapshot.clone(),
            false,
            Some(current.id),
            || async { Err(anyhow::anyhow!("取り直さない")) },
            |_| async { Ok(true) },
        )
        .await
        .expect("apply current")
    );
    let merged = PullRequestSnapshot {
        state: "merged".into(),
        merged_at: Some(chrono::Utc::now()),
        ..snapshot
    };
    let stale = apply_merge_effects(
        &fx.app.state.db,
        fx.tp.project_id,
        &repo,
        5,
        &merged,
        Some(fx.row.id),
    )
    .await
    .expect("stale merge effects");
    assert!(stale.is_none());
    assert_ne!(fx.task_status().await, fx.done);
    let effects = apply_merge_effects(
        &fx.app.state.db,
        fx.tp.project_id,
        &repo,
        5,
        &merged,
        Some(current.id),
    )
    .await
    .expect("merge effects");
    assert!(effects.is_some());
    assert_eq!(fx.task_status().await, fx.done);
}

#[tokio::test]
async fn a_truncated_push_is_backfilled_with_compare() {
    let fx = setup().await;
    let (before, kept, missing) = (sha(1), sha(2), sha(3));
    Mock::given(method("GET"))
        .and(path(fx.mock.api(&format!(
            "/repos/{OWNER}/{NAME}/compare/{before}...{}",
            sha(0xaf)
        ))))
        .and(header("authorization", bot_auth().as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "commits": [
                api_commit(&fx.mock, &kept, "chore"),
                api_commit(&fx.mock, &missing, &format!("fix {}-1", fx.key)),
            ],
            "total_commits": 2,
        })))
        .mount(&fx.mock.server)
        .await;
    // ペイロードには 1 件だけ（2 件中）
    let body = fx.push(&before, &[(&kept, "chore")], 2);
    assert_eq!(fx.post("push", &body, Some(SECRET)).await, 200);
    fx.run_jobs().await;
    assert_eq!(fx.commit_links().await, 1, "取り直したコミットが結ばれる");

    // force push で compare が 404 でも、ジョブは成功で終わりペイロードのコミットだけ結ぶ
    let gone = sha(4);
    let force = fx.push(&gone, &[(&sha(5), &format!("refs {}-1", fx.key))], 3);
    assert_eq!(fx.post("push", &force, Some(SECRET)).await, 200);
    Mock::given(method("GET"))
        .and(path(fx.mock.api(&format!(
            "/repos/{OWNER}/{NAME}/compare/{gone}...{}",
            sha(0xaf)
        ))))
        .respond_with(ResponseTemplate::new(404))
        .mount(&fx.mock.server)
        .await;
    fx.run_jobs().await;
    assert_eq!(fx.commit_links().await, 2);

    // ブランチを作った push（before がゼロ SHA）は履歴の 1 ページ目だけ読み、続きのジョブを積まない
    let commits_path = fx.mock.api(&format!("/repos/{OWNER}/{NAME}/commits"));
    Mock::given(method("GET"))
        .and(path(commits_path.clone()))
        .and(header("authorization", bot_auth().as_str()))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-total-count", "500")
                .set_body_json(json!([api_commit(
                    &fx.mock,
                    &sha(7),
                    &format!("fix {}-1", fx.key)
                )])),
        )
        .mount(&fx.mock.server)
        .await;
    let created = fx.push(&"0".repeat(40), &[(&sha(6), "chore")], 60);
    assert_eq!(fx.post("push", &created, Some(SECRET)).await, 200);
    let jobs = queued_jobs(&fx.app, fx.tp.project_id).await;
    fx.clear_jobs().await;
    for job in jobs {
        job::github_webhook::process(job, Data::new(job_state(&fx.app)))
            .await
            .expect("process job");
    }
    assert_eq!(fx.commit_links().await, 3);
    assert_eq!(fx.mock.requests("GET", &commits_path).await.len(), 1);
    assert!(
        queued_jobs(&fx.app, fx.tp.project_id).await.is_empty(),
        "続きのページを積まない"
    );
}

#[tokio::test]
async fn a_manual_link_reads_the_pull_request_with_the_bot() {
    let fx = setup().await;
    Mock::given(method("GET"))
        .and(path(fx.mock.api(&format!("/repos/{OWNER}/{NAME}/pulls/5"))))
        .and(header("authorization", bot_auth().as_str()))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                fx.pull_request("opened", "feat", false, false)["pull_request"].clone(),
            ),
        )
        .mount(&fx.mock.server)
        .await;
    let token = fx
        .app
        .insert_pat(fx.owner_id, fx.tp.tenant_id, vec![Scope::WriteTask], None)
        .await;
    let res = fx
        .app
        .post_json_with_bearer(
            &format!(
                "/v1/tenants/{}/projects/{}/tasks/{}/forge/pull-requests",
                fx.tp.tenant_id, fx.tp.project_id, fx.task
            ),
            json!({ "number": 5 }),
            &token,
        )
        .await;
    assert_eq!(res.status().as_u16(), 201);
    let pr = fx.pull_requests().await.pop().expect("pull request row");
    assert_eq!(
        pr.html_url,
        format!("{}/{OWNER}/{NAME}/pulls/5", fx.mock.url)
    );
}

/// 署名は本文だけにかかるので、配信 ID とイベント名のヘッダーは署名が合っていても検査する
#[tokio::test]
async fn the_delivery_id_and_event_headers_are_checked_after_the_signature() {
    let fx = setup().await;
    let body = fx.push(&sha(1), &[(&sha(2), "chore")], 1);
    let unique = || Uuid::new_v4().simple().to_string();

    for bad in [
        unique().repeat(4) + "a",
        String::new(),
        // 繰り返しだと圧縮されて索引の行の上限（約 2.7 KB）を超えないので、乱数を並べる
        (0..94).map(|_| unique()).collect(),
        "配信".to_owned(),
    ] {
        let len = bad.len();
        let status = fx.post_as("push", &bad, &body, Some(SECRET)).await;
        assert_eq!(status, 400, "{len} バイト");
        let status = fx.post_as("push", &bad, &body, Some("wrong-secret")).await;
        assert_eq!(status, 403, "{len} バイト");
    }
    // 長すぎるイベント名は、処理しない event と同じく 200 で捨てる
    let status = fx
        .post_as(&"e".repeat(65), &unique(), &body, Some(SECRET))
        .await;
    assert_eq!(status, 200);
    assert_eq!(fx.deliveries().await, 0);
    assert!(queued_jobs(&fx.app, fx.tp.project_id).await.is_empty());

    // 対照: 上限ちょうどの配信 ID は積む
    let longest = unique().repeat(4);
    let status = fx.post_as("push", &longest, &body, Some(SECRET)).await;
    assert_eq!(status, 200);
    assert_eq!(fx.deliveries().await, 1);
    assert_eq!(queued_jobs(&fx.app, fx.tp.project_id).await.len(), 1);
}

/// 作者の権限が write 以上の PR だけがタスクを動かす。Bot が admin でないリポジトリ（403）でも動かさない（TASK-875）。
#[tokio::test]
async fn only_authors_with_write_permission_move_tasks() {
    let fx = setup().await;
    fx.mount_pull_request_commits(json!([])).await;
    let permission_path = |login: &str| {
        fx.mock.api(&format!(
            "/repos/{OWNER}/{NAME}/collaborators/{login}/permission"
        ))
    };
    for (login, response) in [
        (
            "reader",
            ResponseTemplate::new(200).set_body_json(json!({ "permission": "read" })),
        ),
        ("hidden", ResponseTemplate::new(403)),
        ("missing", ResponseTemplate::new(404)),
        (
            "writer",
            ResponseTemplate::new(200).set_body_json(json!({ "permission": "write" })),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(permission_path(login)))
            .and(header("authorization", bot_auth().as_str()))
            .respond_with(response)
            .mount(&fx.mock.server)
            .await;
        // 前の作者の PR 行を消し、同じ番号の最初の観測としてやり直す
        forge_pull_requests::Entity::delete_many()
            .filter(forge_pull_requests::Column::ProjectId.eq(fx.tp.project_id))
            .exec(&fx.app.state.db)
            .await
            .expect("delete pull requests");
        let mut event = fx.pull_request("opened", "feat", false, false);
        event["pull_request"]["user"]["login"] = json!(login);
        assert_eq!(fx.post("pull_request", &event, Some(SECRET)).await, 200);
        fx.run_jobs().await;
        assert_eq!(fx.pull_requests().await.len(), 1, "{login}");
        let expected = if login == "writer" {
            fx.review
        } else {
            fx.todo
        };
        assert_eq!(fx.task_status().await, expected, "{login}");
        assert_eq!(
            fx.mock.requests("GET", &permission_path(login)).await.len(),
            1,
            "{login}"
        );
    }
}

/// 権限の API が一時的に答えないときは、何も書かずに 1 分後へ積み直す（TASK-875）。
#[tokio::test]
async fn a_temporary_permission_failure_defers_the_job() {
    use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
    let fx = setup().await;
    fx.mount_pull_request_commits(json!([])).await;
    let permission = fx.mock.api(&format!(
        "/repos/{OWNER}/{NAME}/collaborators/yupix/permission"
    ));
    Mock::given(method("GET"))
        .and(path(permission.clone()))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&fx.mock.server)
        .await;
    Mock::given(method("GET"))
        .and(path(permission))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "permission": "write" })))
        .with_priority(2)
        .mount(&fx.mock.server)
        .await;
    let event = fx.pull_request("opened", "feat", false, false);
    assert_eq!(fx.post("pull_request", &event, Some(SECRET)).await, 200);
    let job = queued_jobs(&fx.app, fx.tp.project_id).await.remove(0);
    job::github_webhook::process(job, Data::new(job_state(&fx.app)))
        .await
        .expect("the job is deferred");
    assert!(fx.pull_requests().await.is_empty());
    assert_eq!(fx.task_status().await, fx.todo);

    let rows = fx
        .app
        .state
        .db
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT convert_from(job, 'UTF8') AS job, \
                    EXTRACT(EPOCH FROM run_at - now())::float8 AS wait \
             FROM apalis.jobs WHERE convert_from(job, 'UTF8') LIKE $1 AND run_at > now()",
            [format!("%{}%", fx.tp.project_id).into()],
        ))
        .await
        .expect("query jobs");
    assert_eq!(rows.len(), 1);
    let wait: f64 = rows[0].try_get("", "wait").expect("wait");
    assert!((30.0..65.0).contains(&wait), "{wait}");
    let deferred: String = rows[0].try_get("", "job").expect("job");
    let deferred: Value = serde_json::from_str(&deferred).expect("decode job");
    assert_eq!(deferred["host_retry"], 1);

    // Bot の設定の失敗はホストの失敗ではないので、使い切りの回でも確定しない
    let mut last = deferred.clone();
    last["host_retry"] = 6.into();
    let mut state = job_state(&fx.app);
    state.settings.forgejo = None;
    job::github_webhook::process(serde_json::from_value(last).expect("job"), Data::new(state))
        .await
        .expect_err("the queue retries the job");
    assert!(fx.pull_requests().await.is_empty());

    job::github_webhook::process(
        serde_json::from_value(deferred).expect("job"),
        Data::new(job_state(&fx.app)),
    )
    .await
    .expect("process deferred job");
    assert_eq!(fx.task_status().await, fx.review);
}

/// コミット一覧が一時的に取れないときは、PR 行を確定してから 1 分後へ積み直す（TASK-881）。
#[tokio::test]
async fn a_temporary_commit_list_failure_defers_the_job() {
    use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
    let fx = setup().await;
    Mock::given(method("GET"))
        .and(path(
            fx.mock
                .api(&format!("/repos/{OWNER}/{NAME}/pulls/5/commits")),
        ))
        .respond_with(ResponseTemplate::new(503))
        .with_priority(1)
        .mount(&fx.mock.server)
        .await;
    let event = fx.pull_request("opened", "feat", true, false);
    assert_eq!(fx.post("pull_request", &event, Some(SECRET)).await, 200);
    let job = queued_jobs(&fx.app, fx.tp.project_id).await.remove(0);
    job::github_webhook::process(job, Data::new(job_state(&fx.app)))
        .await
        .expect("the job is deferred");
    let rows = fx.pull_requests().await;
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].commits_complete);

    let row = fx
        .app
        .state
        .db
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT convert_from(job, 'UTF8')::jsonb ->> 'host_retry' AS host_retry, \
                    EXTRACT(EPOCH FROM run_at - now())::float8 AS wait \
             FROM apalis.jobs WHERE convert_from(job, 'UTF8') LIKE $1 AND run_at > now()",
            [format!("%{}%", fx.tp.project_id).into()],
        ))
        .await
        .expect("query jobs")
        .expect("deferred job");
    assert_eq!(row.try_get::<String>("", "host_retry").unwrap(), "1");
    let wait: f64 = row.try_get("", "wait").expect("wait");
    assert!((30.0..65.0).contains(&wait), "{wait}");
}
