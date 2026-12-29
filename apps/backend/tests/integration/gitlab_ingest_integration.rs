//! GitLab の配信の取り込み（受け口の正規化からジョブの反映まで、TASK-211）。
//!
//! 配信の本文は webhook events の頁の payload の形に沿う。GitLab は偽の server だけを使う。

use apalis::prelude::Data;
use base64::{Engine, engine::general_purpose::STANDARD};
use entity::{
    forge_commit_links, forge_commits, forge_integrations, forge_pull_requests, oauth_connections,
    projects, task_activities,
};
use hmac::{Hmac, KeyInit, Mac};
use reqwest::StatusCode;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseBackend, EntityTrait,
    PaginatorTrait, QueryFilter, Statement,
};
use serde_json::{Value, json};
use service::forge::commits::COMMIT_LINKED_EVENT;
use service::forge::pull_requests::PULL_REQUEST_LINKED_EVENT;
use sha2::Sha256;
use std::collections::BTreeSet;
use uuid::Uuid;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, ResponseTemplate};

use crate::common::gitlab::{GITLAB_BOT_TOKEN, GitlabMock};
use crate::common::{TEST_OAUTH_ENCRYPTION_KEY, TestApp, TestTenantProject};
use crate::forge_commit_links_integration::{insert_status, insert_task, job_state, queued_jobs};

const REPO_ID: i64 = 515;
const KEY_BYTES: [u8; 32] = [11u8; 32];
const SHA: &str = "e59094b8de0f2f91abbe4760a52d9137260252d8";
const SHA256: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

/// MR を開くとコミットの一覧を読むので、空の一覧を最後の候補に置く。
async fn mount_no_commits(gitlab: &GitlabMock) {
    Mock::given(method("GET"))
        .and(path(gitlab.api(&format!(
            "/projects/{REPO_ID}/merge_requests/12/commits"
        ))))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .with_priority(200)
        .mount(&gitlab.server)
        .await;
}

struct Fx {
    app: TestApp,
    gitlab: GitlabMock,
    tp: TestTenantProject,
    row: forge_integrations::Model,
    key: String,
    task_id: Uuid,
}

async fn setup() -> Fx {
    let gitlab = GitlabMock::start().await;
    let app = TestApp::new_with_gitlab(&gitlab.url).await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let key = projects::Entity::find_by_id(tp.project_id)
        .one(&app.state.db)
        .await
        .expect("query project")
        .expect("project row")
        .key;
    let status_id = insert_status(&app, tp.project_id).await;
    let task_id = insert_task(&app, tp.project_id, status_id, owner.id, 1).await;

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
    mount_no_commits(&gitlab).await;
    // 配信の作者（id 1）は Developer。役を変える試験は優先度の高い口で上書きする
    Mock::given(method("GET"))
        .and(path(
            gitlab.api(&format!("/projects/{REPO_ID}/members/all/1")),
        ))
        .and(header("private-token", GITLAB_BOT_TOKEN))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "id": 1, "access_level": 30, "state": "active" })),
        )
        .with_priority(200)
        .mount(&gitlab.server)
        .await;
    Fx {
        app,
        gitlab,
        tp,
        row,
        key,
        task_id,
    }
}

impl Fx {
    /// 署名して配信する。受け口は処理しない配信にも 200 を返す
    async fn deliver(&self, body: &Value) {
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
    }

    async fn jobs(&self) -> Vec<job::github_webhook::GithubWebhookJob> {
        queued_jobs(&self.app, self.tp.project_id).await
    }

    async fn run_jobs(&self) {
        for job in self.jobs().await {
            job::github_webhook::process(job, Data::new(job_state(&self.app)))
                .await
                .expect("process job");
        }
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
    }

    async fn deliver_and_run(&self, body: &Value) {
        self.deliver(body).await;
        self.run_jobs().await;
    }

    async fn pull_requests(&self) -> Vec<forge_pull_requests::Model> {
        forge_pull_requests::Entity::find()
            .filter(forge_pull_requests::Column::ProjectId.eq(self.tp.project_id))
            .all(&self.app.state.db)
            .await
            .expect("query pull requests")
    }

    async fn stored_names(&self) -> (String, String) {
        let row = forge_integrations::Entity::find_by_id(self.row.id)
            .one(&self.app.state.db)
            .await
            .expect("query integration")
            .expect("integration row");
        let repository =
            crate::common::forge_repository(&self.app.state.db, row.repository_id).await;
        (repository.owner, repository.name)
    }

    /// API の応答のコミット。タスクを参照するので結ばれる
    fn commit(&self, sha: &str, n: i32) -> Value {
        json!({
            "id": sha,
            "message": format!("fix {n}: {}-1", self.key),
            "author_name": "Alice",
            "authored_date": "2026-01-16T05:00:00Z",
            "committed_date": "2026-01-16T05:00:00Z",
            "web_url": format!("https://gitlab.example.org/c/{sha}"),
        })
    }

    async fn actors(&self, event: &str) -> Vec<Option<Uuid>> {
        task_activities::Entity::find()
            .filter(task_activities::Column::TaskId.eq(self.task_id))
            .filter(task_activities::Column::EventType.eq(event))
            .all(&self.app.state.db)
            .await
            .expect("query activities")
            .into_iter()
            .map(|row| row.user_id)
            .collect()
    }

    async fn commit_shas(&self) -> BTreeSet<String> {
        forge_commits::Entity::find()
            .filter(forge_commits::Column::ProjectId.eq(self.tp.project_id))
            .all(&self.app.state.db)
            .await
            .expect("query commits")
            .into_iter()
            .map(|row| row.sha)
            .collect()
    }

    fn mr(&self, action: &str) -> Value {
        json!({
            "object_kind": "merge_request",
            "event_type": "merge_request",
            "user": { "id": 1, "username": "alice" },
            "project": { "id": REPO_ID, "path_with_namespace": "group/sub/app" },
            "object_attributes": {
                "id": 9001,
                "iid": 12,
                "action": action,
                "title": format!("feat: ログイン ({}-1)", self.key),
                "description": "本文",
                "state": "opened",
                "draft": false,
                "author_id": 1,
                "source_branch": "feat/login",
                "source_project_id": REPO_ID,
                "last_commit": { "id": SHA256 },
                "updated_at": "2026-01-16T05:56:25.000Z",
                "merged_at": null,
            },
            "changes": {},
        })
    }

    fn push(&self, path_with_namespace: &str) -> Value {
        json!({
            "object_kind": "push",
            "before": SHA,
            "after": SHA,
            "ref": "refs/heads/main",
            "project": { "id": REPO_ID, "path_with_namespace": path_with_namespace },
            "total_commits_count": 1,
            "commits": [{
                "id": SHA256,
                "message": format!("fix: {}-1", self.key),
                "timestamp": "2026-01-16T05:00:00+09:00",
                "author": { "name": "Alice" },
            }],
        })
    }
}

#[tokio::test]
async fn a_merge_request_is_stored_under_its_iid_and_followed_to_merge() {
    let fx = setup().await;
    fx.deliver_and_run(&fx.mr("open")).await;
    let rows = fx.pull_requests().await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.number, 12, "番号は iid（`!12`）。id ではない");
    let repository = crate::common::forge_repository(&fx.app.state.db, row.repository_id).await;
    assert_eq!(
        (repository.host.as_str(), repository.host_url.as_str()),
        ("gitlab", fx.gitlab.url.as_str())
    );
    assert_eq!(
        (repository.owner.as_str(), repository.name.as_str()),
        ("group/sub", "app")
    );
    assert_eq!(row.head_sha.as_deref(), Some(SHA256));
    assert_eq!(row.author_handle, "alice");
    assert_eq!(
        row.state,
        entity::forge_pull_requests::PullRequestState::Open
    );
    assert_eq!(
        row.html_url,
        format!("{}/group/sub/app/-/merge_requests/12", fx.gitlab.url)
    );

    // 作者でない人の操作は作者の login を持たないが、控えた作者は消さない
    let mut merged = fx.mr("merge");
    merged["user"] = json!({ "id": 2, "username": "bob" });
    merged["object_attributes"]["state"] = json!("merged");
    merged["object_attributes"]["updated_at"] = json!("2026-01-16T06:00:00.000Z");
    fx.deliver_and_run(&merged).await;
    let rows = fx.pull_requests().await;
    assert_eq!(
        rows[0].state,
        entity::forge_pull_requests::PullRequestState::Merged
    );
    assert_eq!(rows[0].author_handle, "alice");
}

/// 同じ更新時刻の配信は前後を決められないので、bot で今の MR を取り直して使う。
#[tokio::test]
async fn deliveries_with_the_same_update_time_are_resolved_by_fetching_the_merge_request() {
    let fx = setup().await;
    fx.deliver_and_run(&fx.mr("open")).await;
    Mock::given(method("GET"))
        .and(path(
            fx.gitlab
                .api(&format!("/projects/{REPO_ID}/merge_requests/12")),
        ))
        .and(header("private-token", GITLAB_BOT_TOKEN))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 9001, "iid": 12, "project_id": REPO_ID, "source_project_id": REPO_ID, "target_project_id": REPO_ID, "title": "API の題",
            "description": null, "state": "opened", "draft": false, "sha": SHA,
            "source_branch": "feat/login", "target_branch": "main",
            "web_url": "https://gitlab.example.org/x", "author": { "id": 1, "username": "alice", "name": "A" },
            "updated_at": "2026-01-16T05:56:25.000Z", "merged_at": null,
        })))
        .expect(1)
        .mount(&fx.gitlab.server)
        .await;
    fx.deliver_and_run(&fx.mr("update")).await;
    assert_eq!(fx.pull_requests().await[0].title, "API の題");
}

#[tokio::test]
async fn a_push_links_a_64_digit_commit_to_the_task() {
    let fx = setup().await;
    fx.deliver_and_run(&fx.push("group/sub/app")).await;
    let links = forge_commit_links::Entity::find()
        .filter(forge_commit_links::Column::TaskId.eq(fx.task_id))
        .count(&fx.app.state.db)
        .await
        .expect("count links");
    assert_eq!(links, 1);
}

#[tokio::test]
async fn approvals_notes_and_work_items_queue_nothing() {
    let fx = setup().await;
    let project = json!({ "id": REPO_ID, "path_with_namespace": "group/sub/app" });
    for action in ["approval", "approved", "unapproval", "unapproved"] {
        fx.deliver(&fx.mr(action)).await;
    }
    for body in [
        json!({ "object_kind": "note", "project": project,
                "object_attributes": { "noteable_type": "MergeRequest", "note": "hi" },
                "merge_request": { "iid": 12 }, "user": { "id": 1, "username": "alice" } }),
        json!({ "object_kind": "work_item", "project": project,
                "object_attributes": { "action": "open", "type": "Incident", "iid": 1 } }),
    ] {
        fx.deliver(&body).await;
    }
    assert!(fx.jobs().await.is_empty());
}

/// 解除の後に処理されるジョブは何も書かない。
#[tokio::test]
async fn a_job_for_a_removed_integration_writes_nothing() {
    let fx = setup().await;
    fx.deliver(&fx.mr("open")).await;
    forge_integrations::Entity::delete_by_id(fx.row.id)
        .exec(&fx.app.state.db)
        .await
        .expect("delete row");
    fx.run_jobs().await;
    assert!(fx.pull_requests().await.is_empty());
}

#[tokio::test]
async fn a_rename_is_confirmed_with_the_bot_before_the_row_is_rewritten() {
    let fx = setup().await;
    // 本文の path は信じない。GitLab の答えが今のままなら、行は変えない
    fx.gitlab
        .mount_bot_project(REPO_ID, "group/sub/app", 30)
        .await;
    fx.deliver_and_run(&fx.push("evil/elsewhere")).await;
    assert_eq!(fx.stored_names().await, ("group/sub".into(), "app".into()));

    // GitLab の答えが違えば、答えのほうへ書き換える（本文の path ではない）
    fx.gitlab.reset().await;
    mount_no_commits(&fx.gitlab).await;
    fx.gitlab
        .mount_bot_project(REPO_ID, "Moved/Deeper/Group/renamed", 30)
        .await;
    fx.deliver_and_run(&fx.mr("open").tap_path("stale/name"))
        .await;
    assert_eq!(
        fx.stored_names().await,
        ("Moved/Deeper/Group".into(), "renamed".into())
    );
    let row = &fx.pull_requests().await[0];
    let repository = crate::common::forge_repository(&fx.app.state.db, row.repository_id).await;
    assert_eq!(
        (repository.owner.as_str(), repository.name.as_str()),
        ("Moved/Deeper/Group", "renamed")
    );
}

/// 改名の前のラウンドと PR の行も新しい名前へ移り、マージ可否と未解決の件数は前と同じ。
/// 別のホストと別のプロジェクトの同名の行は巻き込まない。
#[tokio::test]
async fn a_rename_keeps_the_rounds_and_pull_requests_of_the_project() {
    use crate::forge_rename_support::{seed, view};
    let fx = setup().await;
    let reviewer = fx.app.insert_user(false, false).await.id;
    let seeded = seed(&fx.app, &fx.row, fx.tp.tenant_id, fx.task_id, reviewer).await;
    let before = view(&fx.app, fx.tp.project_id, fx.task_id).await;
    assert_eq!((before.rounds, before.blocking), (1, 1));
    assert_eq!(before.task_blocking, vec![1]);

    mount_no_commits(&fx.gitlab).await;
    fx.gitlab
        .mount_bot_project(REPO_ID, "Moved/Deeper/Group/renamed", 30)
        .await;
    fx.deliver_and_run(&fx.push("stale/name")).await;
    assert_eq!(
        fx.stored_names().await,
        ("Moved/Deeper/Group".into(), "renamed".into())
    );

    assert_eq!(view(&fx.app, fx.tp.project_id, fx.task_id).await, before);
    seeded
        .assert_names(
            &fx.app,
            ("Moved/Deeper/Group", "renamed"),
            ("group/sub", "app"),
        )
        .await;
}

#[tokio::test]
async fn a_path_that_differs_only_in_case_is_not_looked_up() {
    let fx = setup().await;
    fx.deliver(&fx.push("Group/SUB/App")).await;
    assert_eq!(fx.jobs().await.len(), 1);
    let requests = fx
        .gitlab
        .server
        .received_requests()
        .await
        .expect("requests");
    assert!(requests.is_empty(), "{requests:?}");
}

#[tokio::test]
async fn an_unconfirmed_rename_keeps_the_row() {
    let fx = setup().await;
    // 引き直しが失敗（401）しても、配信は取り込み、行は変えない
    fx.deliver_and_run(&fx.push("other/name")).await;
    assert_eq!(fx.stored_names().await, ("group/sub".into(), "app".into()));
    assert_eq!(
        fx.gitlab
            .server
            .received_requests()
            .await
            .expect("requests")
            .len(),
        1
    );
}

/// MR を開くと、コミットの一覧を全ページ読んで MR に結ぶ。
#[tokio::test]
async fn opening_a_merge_request_syncs_its_commits() {
    let fx = setup().await;
    for (page, sha, next) in [(1, SHA256, "2"), (2, SHA, "")] {
        Mock::given(method("GET"))
            .and(path(fx.gitlab.api(&format!(
                "/projects/{REPO_ID}/merge_requests/12/commits"
            ))))
            .and(query_param("page", page.to_string()))
            .and(header("private-token", GITLAB_BOT_TOKEN))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-next-page", next)
                    .set_body_json(json!([fx.commit(sha, page)])),
            )
            .expect(1)
            .mount(&fx.gitlab.server)
            .await;
    }
    fx.deliver_and_run(&fx.mr("open")).await;
    assert_eq!(
        fx.commit_shas().await,
        [SHA256.to_string(), SHA.to_string()].into()
    );
    assert!(fx.pull_requests().await[0].commits_complete);
}

/// GitLab は新しい方の 20 件だけを載せ、古い側を落とす。`before` と `after` の比較（古い順）で
/// 取り直して、欠けも重複も無く揃う。
#[tokio::test]
async fn a_truncated_push_fills_in_the_older_commits_by_comparing() {
    let fx = setup().await;
    let shas: Vec<String> = (1..=25).map(|n| format!("{n:064x}")).collect();
    Mock::given(method("GET"))
        .and(path(
            fx.gitlab
                .api(&format!("/projects/{REPO_ID}/repository/compare")),
        ))
        .and(query_param("from", SHA))
        .and(query_param("to", SHA))
        .and(header("private-token", GITLAB_BOT_TOKEN))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "commits": shas.iter().map(|sha| fx.commit(sha, 1)).collect::<Vec<_>>(),
        })))
        .expect(1)
        .mount(&fx.gitlab.server)
        .await;
    let mut push = fx.push("group/sub/app");
    // 載るのは新しい 20 件（6〜25 番目）
    push["commits"] = shas[5..]
        .iter()
        .map(|sha| {
            json!({
                "id": sha,
                "message": format!("fix: {}-1", fx.key),
                "timestamp": "2026-01-16T05:00:00Z",
                "author": { "name": "Alice" },
            })
        })
        .collect();
    push["total_commits_count"] = json!(25);
    fx.deliver_and_run(&push).await;

    assert_eq!(fx.commit_shas().await, shas.iter().cloned().collect());
    let links = forge_commit_links::Entity::find()
        .filter(forge_commit_links::Column::TaskId.eq(fx.task_id))
        .count(&fx.app.state.db)
        .await
        .expect("count links");
    assert_eq!(links, 25, "重複なく 1 件ずつ結ぶ");
}

/// 新しいブランチの切り詰められた push は、既定のブランチとの比較で取り直す。
#[tokio::test]
async fn a_truncated_new_branch_is_compared_with_the_default_branch() {
    let fx = setup().await;
    fx.gitlab
        .mount_bot_project(REPO_ID, "group/sub/app", 30)
        .await;
    let omitted = "2".repeat(40);
    Mock::given(method("GET"))
        .and(path(
            fx.gitlab
                .api(&format!("/projects/{REPO_ID}/repository/compare")),
        ))
        .and(query_param("from", "main"))
        .and(query_param("to", SHA))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "commits": [fx.commit(&omitted, 1)],
        })))
        .expect(1)
        .mount(&fx.gitlab.server)
        .await;
    let mut push = fx.push("group/sub/app");
    push["ref"] = json!("refs/heads/feat/new");
    push["before"] = json!("0".repeat(40));
    push["total_commits_count"] = json!(21);
    fx.deliver_and_run(&push).await;
    assert!(fx.commit_shas().await.contains(&omitted));
}

/// 比較の起点が消えていれば、配信に載っていた分だけを結んでジョブは成功する。
#[tokio::test]
async fn a_gone_compare_base_keeps_the_delivered_commits() {
    let fx = setup().await;
    Mock::given(method("GET"))
        .and(path(
            fx.gitlab
                .api(&format!("/projects/{REPO_ID}/repository/compare")),
        ))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&fx.gitlab.server)
        .await;
    let mut push = fx.push("group/sub/app");
    push["total_commits_count"] = json!(21);
    fx.deliver_and_run(&push).await;
    assert_eq!(fx.commit_shas().await, [SHA256.to_string()].into());
}

/// MR の作者は同じインスタンスの接続の利用者に結ぶ。event を起こした人や、コミットの git の
/// 名前を login として扱わない。
#[tokio::test]
async fn only_the_merge_request_author_is_linked_to_a_user() {
    let fx = setup().await;
    let author = fx.row.created_by;
    let login = format!("alice-{}", Uuid::new_v4().simple());
    let now = chrono::Utc::now();
    oauth_connections::ActiveModel {
        id: Set(Uuid::new_v4()),
        user_id: Set(author),
        provider: Set("gitlab_selfhosted".into()),
        provider_user_id: Set(Uuid::new_v4().to_string()),
        provider_email: Set(None),
        instance_url: Set(Some(fx.gitlab.url.clone())),
        access_token_enc: Set(None),
        refresh_token_enc: Set(None),
        token_expires_at: Set(None),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        provider_login: Set(Some(login.clone())),
    }
    .insert(&fx.app.state.db)
    .await
    .expect("insert oauth connection");

    // コミットの作者名が login と同じ字でも、利用者にしない
    let mut push = fx.push("group/sub/app");
    push["commits"][0]["author"]["name"] = json!(login);
    fx.deliver_and_run(&push).await;
    assert_eq!(fx.actors(COMMIT_LINKED_EVENT).await, [None]);

    // event を起こした人が作者でなければ、その login を作者にしない
    let mut mr = fx.mr("update");
    mr["user"] = json!({ "id": 2, "username": login });
    fx.deliver_and_run(&mr).await;
    assert_eq!(fx.pull_requests().await[0].author_handle, "");
    assert_eq!(fx.actors(PULL_REQUEST_LINKED_EVENT).await, [None]);

    // 作者本人の操作なら login が分かる
    let mut mr = fx.mr("update");
    mr["user"]["username"] = json!(login);
    mr["object_attributes"]["updated_at"] = json!("2026-01-16T06:00:00.000Z");
    fx.deliver_and_run(&mr).await;
    let stored = fx.pull_requests().await[0].author_handle.clone();
    assert_eq!(stored, login);
    assert_eq!(
        service::forge::identity::user_id_for_login(
            &fx.app.state.db,
            "gitlab",
            &fx.gitlab.url,
            &stored
        )
        .await
        .expect("lookup"),
        Some(author)
    );
}

/// GitLab の答えが遅ければ、行を変えずに取り込んで 200 を返す。
#[tokio::test]
async fn a_slow_rename_confirmation_keeps_the_row() {
    let fx = setup().await;
    Mock::given(method("GET"))
        .and(path(fx.gitlab.api(&format!("/projects/{REPO_ID}"))))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(fx.gitlab.project_json(REPO_ID, "moved/elsewhere", 30))
                .set_delay(std::time::Duration::from_secs(25)),
        )
        .mount(&fx.gitlab.server)
        .await;
    fx.deliver(&fx.push("moved/elsewhere")).await;
    assert_eq!(fx.stored_names().await, ("group/sub".into(), "app".into()));
    assert_eq!(fx.jobs().await.len(), 1);
}

/// 上限は引数で渡る。超えれば確かめられず、内に答えが来れば名前を返す。
#[tokio::test]
async fn rename_confirmation_gives_up_at_the_limit() {
    use std::time::Duration;
    let gitlab = GitlabMock::start().await;
    let app = TestApp::new_with_gitlab(&gitlab.url).await;
    let client = service::gitlab::client::bot_client(
        app.state.settings.gitlab.as_ref().expect("gitlab settings"),
        &gitlab.url,
    )
    .expect("bot client");
    Mock::given(method("GET"))
        .and(path(gitlab.api("/projects/7")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(gitlab.project_json(7, "group/sub/app", 30))
                .set_delay(Duration::from_secs(2)),
        )
        .mount(&gitlab.server)
        .await;
    let names = |limit| service::gitlab::projects::current_names(&client, 7, limit);
    assert_eq!(names(Duration::from_millis(50)).await, None);
    assert_eq!(
        names(Duration::from_secs(60)).await,
        Some(("group/sub".into(), "app".into()))
    );
}

trait TapPath {
    fn tap_path(self, path_with_namespace: &str) -> Value;
}

impl TapPath for Value {
    fn tap_path(mut self, path_with_namespace: &str) -> Value {
        self["project"]["path_with_namespace"] = json!(path_with_namespace);
        self
    }
}

impl Fx {
    /// bot が取り直す MR。作者は id 1 で、送り先と同じプロジェクトの MR
    async fn mount_merge_request_api(&self, iid: i64) {
        Mock::given(method("GET"))
            .and(path(
                self.gitlab
                    .api(&format!("/projects/{REPO_ID}/merge_requests/{iid}")),
            ))
            .and(header("private-token", GITLAB_BOT_TOKEN))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": 9000 + iid, "iid": iid, "project_id": REPO_ID,
                "source_project_id": REPO_ID, "target_project_id": REPO_ID,
                "title": format!("feat: ログイン ({}-1)", self.key),
                "description": null, "state": "opened", "draft": false, "sha": SHA,
                "source_branch": "feat/login", "target_branch": "main",
                "web_url": "https://gitlab.example.org/x",
                "author": { "id": 1, "username": "alice", "name": "A" },
                "updated_at": "2026-01-16T05:56:25.000Z", "merged_at": null,
            })))
            .mount(&self.gitlab.server)
            .await;
    }

    /// 作者（id 1）の役の口を、既定の Developer より優先して張る
    async fn mount_author_member(&self, response: ResponseTemplate, times: Option<u64>) {
        let mut mock = Mock::given(method("GET"))
            .and(path(
                self.gitlab
                    .api(&format!("/projects/{REPO_ID}/members/all/1")),
            ))
            .respond_with(response)
            .with_priority(1);
        if let Some(times) = times {
            mock = mock.up_to_n_times(times);
        }
        mock.mount(&self.gitlab.server).await;
    }

    async fn task_status(&self) -> Uuid {
        entity::tasks::Entity::find_by_id(self.task_id)
            .one(&self.app.state.db)
            .await
            .expect("query task")
            .expect("task")
            .status_id
    }

    async fn review_status(&self) -> Uuid {
        crate::forgejo_webhook_integration::insert_state_status(&self.app, self.tp.project_id, true)
            .await
    }
}

/// 同じ更新時刻の配信では、取り直した応答のプロジェクトの ID で head のリポジトリを決める（TASK-875）。
#[tokio::test]
async fn a_refetched_merge_request_moves_the_task_only_for_the_same_project() {
    for (source_project_id, moves) in [
        (json!(REPO_ID), true),
        (json!(99), false),
        (json!(null), false),
    ] {
        let fx = setup().await;
        let review = fx.review_status().await;
        let todo = fx.task_status().await;
        // 配信からは head のリポジトリが分からない
        let mut draft = fx.mr("open");
        draft["object_attributes"]["draft"] = json!(true);
        draft["object_attributes"]["source_project_id"] = json!(null);
        fx.deliver_and_run(&draft).await;
        assert_eq!(fx.task_status().await, todo);
        Mock::given(method("GET"))
            .and(path(
                fx.gitlab
                    .api(&format!("/projects/{REPO_ID}/merge_requests/12")),
            ))
            .and(header("private-token", GITLAB_BOT_TOKEN))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": 9001, "iid": 12, "project_id": REPO_ID,
                "source_project_id": source_project_id, "target_project_id": REPO_ID,
                "title": format!("feat: ログイン ({}-1)", fx.key),
                "description": null, "state": "opened", "draft": false, "sha": SHA,
                "source_branch": "feat/login", "target_branch": "main",
                "web_url": "https://gitlab.example.org/x",
                "author": { "id": 1, "username": "alice", "name": "A" },
                "updated_at": "2026-01-16T05:56:25.000Z", "merged_at": null,
            })))
            // 取り直しに加え、動かす場面では作者を知るためにもう一度取る
            .expect(if moves { 2 } else { 1 })
            .mount(&fx.gitlab.server)
            .await;
        let mut ready = draft.clone();
        ready["object_attributes"]["action"] = json!("update");
        ready["object_attributes"]["draft"] = json!(false);
        ready["changes"] = json!({ "draft": { "previous": true, "current": false } });
        fx.deliver_and_run(&ready).await;
        assert_eq!(
            fx.task_status().await,
            if moves { review } else { todo },
            "source_project_id {source_project_id}"
        );
    }
}

/// パスが送り先と同じでも、プロジェクトの ID が違う配信では動かさない（TASK-875）。
/// 対照の同じプロジェクトの MR は、作者でない人の操作（作者の login が分からない）でも動く。
#[tokio::test]
async fn a_merge_request_moves_the_task_by_project_id_and_not_by_path() {
    let fx = setup().await;
    let review = fx.review_status().await;
    let todo = fx.task_status().await;
    let mut other = fx.mr("open");
    other["object_attributes"]["source_project_id"] = json!(99);
    other["object_attributes"]["source"] = json!({ "path_with_namespace": "group/sub/app" });
    fx.deliver_and_run(&other).await;
    assert_eq!(fx.pull_requests().await[0].head_repo_owner, None);
    assert_eq!(fx.task_status().await, todo);

    let mut same = fx.mr("open");
    same["user"] = json!({ "id": 2, "username": "bob" });
    same["object_attributes"]["iid"] = json!(13);
    fx.mount_merge_request_api(13).await;
    Mock::given(method("GET"))
        .and(path(fx.gitlab.api(&format!(
            "/projects/{REPO_ID}/merge_requests/13/commits"
        ))))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&fx.gitlab.server)
        .await;
    fx.deliver_and_run(&same).await;
    assert_eq!(fx.task_status().await, review);
}

/// 同じプロジェクトの MR でも、作者が今 Developer 以上でなければ動かさない（TASK-875）。
/// 作者の役は MR を作った時点ではなく、イベントのたびに GitLab に聞く。
#[tokio::test]
async fn a_merge_request_moves_the_task_only_while_the_author_is_a_developer() {
    for (response, moves) in [
        (
            ResponseTemplate::new(200)
                .set_body_json(json!({ "id": 1, "access_level": 40, "state": "active" })),
            true,
        ),
        (
            ResponseTemplate::new(200)
                .set_body_json(json!({ "id": 1, "access_level": 20, "state": "active" })),
            false,
        ),
        // 有料版の答え。所属が active なら動かす
        (
            ResponseTemplate::new(200).set_body_json(
                json!({ "id": 1, "access_level": 40, "state": "active", "membership_state": "active" }),
            ),
            true,
        ),
        // 席の承認待ち（アカウントは active、所属が awaiting）。役は Maintainer でも実の権限が無い
        (
            ResponseTemplate::new(200).set_body_json(
                json!({ "id": 1, "access_level": 40, "state": "active", "membership_state": "awaiting" }),
            ),
            false,
        ),
        // アカウントが停止された
        (
            ResponseTemplate::new(200)
                .set_body_json(json!({ "id": 1, "access_level": 40, "state": "blocked" })),
            false,
        ),
        // member から外された
        (ResponseTemplate::new(404), false),
    ] {
        let fx = setup().await;
        let review = fx.review_status().await;
        let todo = fx.task_status().await;
        fx.mount_merge_request_api(12).await;
        fx.mount_author_member(response, None).await;
        fx.deliver_and_run(&fx.mr("open")).await;
        assert_eq!(fx.pull_requests().await.len(), 1);
        assert_eq!(
            fx.task_status().await,
            if moves { review } else { todo },
            "moves {moves}"
        );
    }
}

/// 作者の役を一時的に聞けないときは、何も書かずに積み直し、答えが戻れば動かす（TASK-875）。
#[tokio::test]
async fn a_temporary_member_failure_defers_the_merge_request_job() {
    let fx = setup().await;
    let review = fx.review_status().await;
    let todo = fx.task_status().await;
    fx.mount_merge_request_api(12).await;
    fx.mount_author_member(ResponseTemplate::new(503), Some(1))
        .await;
    fx.deliver(&fx.mr("open")).await;
    let job = fx.jobs().await.remove(0);
    job::github_webhook::process(job, Data::new(job_state(&fx.app)))
        .await
        .expect("the job is deferred");
    assert!(fx.pull_requests().await.is_empty());
    assert_eq!(fx.task_status().await, todo);

    let rows = fx
        .app
        .state
        .db
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT convert_from(job, 'UTF8') AS job FROM apalis.jobs \
             WHERE convert_from(job, 'UTF8') LIKE $1 AND run_at > now()",
            [format!("%{}%", fx.tp.project_id).into()],
        ))
        .await
        .expect("query jobs");
    assert_eq!(rows.len(), 1);
    let deferred: String = rows[0].try_get("", "job").expect("job");
    let deferred: Value = serde_json::from_str(&deferred).expect("decode job");
    assert_eq!(deferred["host_retry"], 1);

    job::github_webhook::process(
        serde_json::from_value(deferred).expect("job"),
        Data::new(job_state(&fx.app)),
    )
    .await
    .expect("process deferred job");
    assert_eq!(fx.pull_requests().await.len(), 1);
    assert_eq!(fx.task_status().await, review);
}

/// コミット一覧が制限に当たったら、GitLab が示した時間だけ遅らせて積み直し、続きが同期を終える
/// （TASK-881）。続きは PR 行を確定済みなので MR を取り直さず、MR の取得が失敗し続けても
/// コミットの同期を終える。
#[tokio::test]
async fn a_limited_commit_list_defers_the_job() {
    let fx = setup().await;
    let review = fx.review_status().await;
    let api = |path: &str| {
        fx.gitlab
            .api(&format!("/projects/{REPO_ID}/merge_requests/12{path}"))
    };
    Mock::given(method("GET"))
        .and(path(api("/commits")))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "600"))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&fx.gitlab.server)
        .await;
    Mock::given(method("GET"))
        .and(path(api("/commits")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([fx.commit(SHA256, 1)])))
        .mount(&fx.gitlab.server)
        .await;
    // 最初のジョブは作者を知るために MR を 1 回取る。その後の MR の取得は全て失敗する
    Mock::given(method("GET"))
        .and(path(api("")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 9001, "iid": 12, "project_id": REPO_ID, "source_project_id": REPO_ID,
            "target_project_id": REPO_ID, "title": "API の題", "description": null,
            "state": "opened", "draft": false, "sha": SHA256,
            "source_branch": "feat/login", "target_branch": "main",
            "web_url": "https://gitlab.example.org/x",
            "author": { "id": 1, "username": "alice", "name": "A" },
            "updated_at": "2026-01-16T05:56:25.000Z", "merged_at": null,
        })))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&fx.gitlab.server)
        .await;
    Mock::given(method("GET"))
        .and(path(api("")))
        .respond_with(ResponseTemplate::new(503))
        .with_priority(2)
        .mount(&fx.gitlab.server)
        .await;

    fx.deliver(&fx.mr("open")).await;
    let run = async |job| {
        job::github_webhook::process(job, Data::new(job_state(&fx.app)))
            .await
            .expect("process job")
    };
    let deferred = async |host_retry: u8| {
        fx.jobs()
            .await
            .into_iter()
            .find(|job| job.host_retry == host_retry)
    };
    run(deferred(0).await.expect("first job")).await;
    assert!(!fx.pull_requests().await[0].commits_complete);
    assert_eq!(fx.task_status().await, review);
    let row = fx
        .app
        .state
        .db
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT EXTRACT(EPOCH FROM run_at - now())::float8 AS wait FROM apalis.jobs \
             WHERE convert_from(job, 'UTF8') LIKE $1 AND run_at > now()",
            [format!("%{}%", fx.tp.project_id).into()],
        ))
        .await
        .expect("query jobs")
        .expect("deferred job");
    let wait: f64 = row.try_get("", "wait").expect("wait");
    assert!((570.0..605.0).contains(&wait), "{wait}");

    let next = deferred(1).await.expect("deferred job");
    assert!(next.resume_commit_sync);
    run(next).await;
    let rows = fx.pull_requests().await;
    assert!(rows[0].commits_complete);
    assert_ne!(rows[0].title, "API の題");
    assert_eq!(fx.commit_shas().await, [SHA256.to_string()].into());
    assert!(deferred(2).await.is_none(), "MR の取得の失敗で積み直さない");
    let fetched = fx
        .gitlab
        .server
        .received_requests()
        .await
        .expect("requests")
        .iter()
        .filter(|r| r.url.path() == api(""))
        .count();
    assert_eq!(fetched, 1, "続きは MR を取り直さない");
}
