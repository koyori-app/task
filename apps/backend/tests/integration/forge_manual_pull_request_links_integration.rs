//! PR の手動リンク・解除（TASK-288、docs/dev/features/tasks/github-tasks/index.md の「API」）。

// 受け入れ条件（docs/dev/features/tasks/github-tasks/index.md から移した。テストの無い条件はページの「未実装と既知の制限」に残す）
// - アクティビティの冪等: リンクを外してから本文の `KEY-N` で再リンクしても `forge_pull_request_linked` は増えない
// - 手動リンクの共存: アクティビティは `(pull_request_id, task_id)` として初回の 1 回だけ積まれる
// - API: 手動リンクの 201 / 連携なし 409 / メンバー外 403 / 他プロジェクトのタスク 404

use crate::common::gitlab::{GITLAB_BOT_TOKEN, GitlabMock};
use crate::common::{TestApp, TestTenantProject};
use crate::forge_commit_links_integration::{
    REPO_NAME, REPO_OWNER, insert_project, insert_status, insert_task, setup,
};
use crate::forge_pull_request_links_integration::{
    deliver, links, mount_github_defaults, pr_payload,
};
use entity::{forge_pull_requests, scopes::Scope, task_activities};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter};
use service::forge::pull_requests::{PULL_REQUEST_LINKED_EVENT, PULL_REQUEST_UNLINKED_EVENT};
use uuid::Uuid;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// GitHub API のモック。インストールトークンと空のコミット一覧（`Opened` が引く）だけ返し、
/// PR 取得は各テストで足す（無ければ 404）
pub(crate) async fn github_mock() -> MockServer {
    let mock_server = MockServer::start().await;
    // SAFETY: nextest は 1 プロセス 1 試験、cargo test は --test-threads=1 の直列で走る
    unsafe {
        std::env::set_var("GITHUB_API_BASE_URL", mock_server.uri());
    }
    mount_github_defaults(&mock_server).await;
    mock_server
}

pub(crate) fn forget_github_mock() {
    // SAFETY: nextest は 1 プロセス 1 試験、cargo test は --test-threads=1 の直列で走る
    unsafe {
        std::env::remove_var("GITHUB_API_BASE_URL");
    }
}

fn pulls_url(tenant_id: Uuid, project_id: Uuid, task_id: Uuid) -> String {
    format!("/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{task_id}/forge/pull-requests")
}

pub(crate) async fn link(
    app: &TestApp,
    tenant_id: Uuid,
    project_id: Uuid,
    task_id: Uuid,
    body: serde_json::Value,
    token: &str,
) -> (u16, serde_json::Value) {
    let res = app
        .post_json_with_bearer(&pulls_url(tenant_id, project_id, task_id), body, token)
        .await;
    let status = res.status().as_u16();
    (status, res.json().await.unwrap_or(serde_json::Value::Null))
}

async fn unlink(
    app: &TestApp,
    tenant_id: Uuid,
    project_id: Uuid,
    task_id: Uuid,
    pull_request_id: &str,
    token: &str,
) -> u16 {
    app.client()
        .delete(format!(
            "{}{}/{pull_request_id}",
            app.base_url(),
            pulls_url(tenant_id, project_id, task_id)
        ))
        .bearer_auth(token)
        .send()
        .await
        .expect("delete request")
        .status()
        .as_u16()
}

async fn activities(app: &TestApp, task_id: Uuid, event_type: &str) -> Vec<task_activities::Model> {
    task_activities::Entity::find()
        .filter(task_activities::Column::TaskId.eq(task_id))
        .filter(task_activities::Column::EventType.eq(event_type))
        .all(&app.state.db)
        .await
        .expect("query activities")
}

async fn forge_repository(
    app: &TestApp,
    tenant_id: Uuid,
    project_id: Uuid,
    task_id: Uuid,
    token: &str,
) -> serde_json::Value {
    let res = app
        .get_with_bearer(
            &format!("/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{task_id}/forge"),
            token,
        )
        .await;
    assert_eq!(res.status().as_u16(), 200);
    res.json::<serde_json::Value>().await.expect("json")["repository"].clone()
}

/// PR 取得 API の応答（関係するフィールドだけ）
fn api_pull_request(number: i32, title: &str, body: &str, updated_at: &str) -> serde_json::Value {
    serde_json::json!({
        "number": number,
        "state": "open",
        "title": title,
        "body": body,
        "user": { "login": "octocat" },
        "html_url": format!("https://github.com/{REPO_OWNER}/{REPO_NAME}/pull/{number}"),
        "updated_at": updated_at,
        "merged_at": null,
        "head": { "ref": "feat/oauth", "sha": "a3f92c1e7b81d4000000000000000000000000aa" }
    })
}

/// 手動リンクはホストから PR を取って行を埋め、`manual` 行として結ぶ。履歴は初回だけで、操作者が主語。
/// 外すと全参照元の行が消えて PR 行は残り、本文の `KEY-N` で戻っても `linked` の履歴は増えない。
/// `manual` 行は webhook の再構築で消えない。
#[tokio::test]
async fn manual_link_and_unlink() {
    let mock_server = github_mock().await;
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let key = &fx.key;
    let task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    let other = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 2).await;
    Mock::given(method("GET"))
        .and(path(format!("/repos/{REPO_OWNER}/{REPO_NAME}/pulls/87")))
        .respond_with(ResponseTemplate::new(200).set_body_json(api_pull_request(
            87,
            "feat: OAuth",
            &format!("{key}-2"),
            "2026-10-01T00:00:00Z",
        )))
        .mount(&mock_server)
        .await;
    let token = app
        .insert_pat(fx.owner_id, fx.tp.tenant_id, vec![Scope::WriteTask], None)
        .await;

    let (status, pr) = link(
        &app,
        fx.tp.tenant_id,
        fx.tp.project_id,
        task,
        serde_json::json!({ "number": 87, "closes": true }),
        &token,
    )
    .await;
    assert_eq!(status, 201, "{pr}");
    assert_eq!(pr["number"], 87);
    assert_eq!(pr["title"], "feat: OAuth");
    assert_eq!(pr["author_handle"], "octocat");
    assert_eq!(pr["state"], "open");
    assert_eq!(pr["repo_owner"], REPO_OWNER);
    assert_eq!(pr["sources"], serde_json::json!(["manual"]));
    assert_eq!(pr["closes"], true);
    let pull_request_id = pr["id"].as_str().expect("id").to_owned();
    assert_eq!(links(&app, task).await, vec![("manual".to_string(), true)]);
    // PR の本文は webhook と同じ共通処理で解決される
    assert_eq!(links(&app, other).await, vec![("body".to_string(), false)]);

    let linked = activities(&app, task, PULL_REQUEST_LINKED_EVENT).await;
    assert_eq!(linked.len(), 1);
    assert_eq!(linked[0].user_id, Some(fx.owner_id), "主語は操作者");
    assert_eq!(linked[0].payload["source"], "manual");
    assert_eq!(
        linked[0].dedupe_key.as_deref(),
        Some(format!("{PULL_REQUEST_LINKED_EVENT}:{pull_request_id}:{task}").as_str())
    );

    // 付け直しは closes を更新するだけで、履歴は増えない
    let (status, pr) = link(
        &app,
        fx.tp.tenant_id,
        fx.tp.project_id,
        task,
        serde_json::json!({ "number": 87 }),
        &token,
    )
    .await;
    assert_eq!(status, 201);
    assert_eq!(pr["closes"], false);
    assert_eq!(
        activities(&app, task, PULL_REQUEST_LINKED_EVENT)
            .await
            .len(),
        1
    );

    // 本文由来の行があるタスクでも、外すと全参照元の行が消える
    let (status, pr) = link(
        &app,
        fx.tp.tenant_id,
        fx.tp.project_id,
        other,
        serde_json::json!({ "number": 87 }),
        &token,
    )
    .await;
    assert_eq!(status, 201);
    assert_eq!(pr["sources"], serde_json::json!(["body", "manual"]));
    assert_eq!(
        unlink(
            &app,
            fx.tp.tenant_id,
            fx.tp.project_id,
            other,
            &pull_request_id,
            &token
        )
        .await,
        204
    );
    assert!(links(&app, other).await.is_empty());
    assert!(
        forge_pull_requests::Entity::find_by_id(Uuid::parse_str(&pull_request_id).unwrap())
            .one(&app.state.db)
            .await
            .expect("query pull request")
            .is_some(),
        "PR 行は残す"
    );
    let unlinked = activities(&app, other, PULL_REQUEST_UNLINKED_EVENT).await;
    assert_eq!(unlinked.len(), 1);
    assert_eq!(unlinked[0].user_id, Some(fx.owner_id));
    assert_eq!(unlinked[0].dedupe_key, None);
    assert_eq!(
        unlinked[0].payload,
        serde_json::json!({
            "host": "github",
            "number": 87,
            "html_url": format!("https://github.com/{REPO_OWNER}/{REPO_NAME}/pull/87"),
            "pull_request_id": pull_request_id,
        })
    );
    assert_eq!(
        unlink(
            &app,
            fx.tp.tenant_id,
            fx.tp.project_id,
            other,
            &pull_request_id,
            &token
        )
        .await,
        404,
        "リンクが無ければ 404"
    );

    // 本文の KEY-N で戻っても linked の履歴は増えない。task の manual 行は再構築で消えない
    let edited = pr_payload(
        fx.installation_id,
        "edited",
        87,
        "feat: OAuth",
        Some(&format!("{key}-2")),
        "2026-10-01T00:10:00Z",
    );
    deliver(&app, &fx, &edited).await.expect("edited");
    assert_eq!(links(&app, other).await, vec![("body".to_string(), false)]);
    assert_eq!(
        activities(&app, other, PULL_REQUEST_LINKED_EVENT)
            .await
            .len(),
        1
    );
    assert_eq!(links(&app, task).await, vec![("manual".to_string(), false)]);

    // 手の操作なので、もう一度外せば履歴も 2 行になる
    assert_eq!(
        unlink(
            &app,
            fx.tp.tenant_id,
            fx.tp.project_id,
            other,
            &pull_request_id,
            &token
        )
        .await,
        204
    );
    assert_eq!(
        activities(&app, other, PULL_REQUEST_UNLINKED_EVENT)
            .await
            .len(),
        2
    );

    forget_github_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// PR 取得 API が引けなくても（404・障害）`state = unknown` で作ってリンクする。
#[tokio::test]
async fn manual_link_without_host_data_is_unknown() {
    let mock_server = github_mock().await;
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    Mock::given(method("GET"))
        .and(path(format!("/repos/{REPO_OWNER}/{REPO_NAME}/pulls/91")))
        .respond_with(ResponseTemplate::new(502))
        .mount(&mock_server)
        .await;
    let token = app
        .insert_pat(fx.owner_id, fx.tp.tenant_id, vec![Scope::WriteTask], None)
        .await;

    // 90 は 404（モックに無い）、91 は 502
    for number in [90, 91] {
        let (status, pr) = link(
            &app,
            fx.tp.tenant_id,
            fx.tp.project_id,
            task,
            serde_json::json!({ "number": number }),
            &token,
        )
        .await;
        assert_eq!(status, 201, "{pr}");
        assert_eq!(pr["state"], "unknown");
        assert_eq!(pr["title"], "");
        assert_eq!(
            pr["html_url"],
            format!("https://github.com/{REPO_OWNER}/{REPO_NAME}/pull/{number}")
        );
        assert_eq!(pr["sources"], serde_json::json!(["manual"]));
    }
    let linked = activities(&app, task, PULL_REQUEST_LINKED_EVENT).await;
    assert_eq!(linked.len(), 2);
    assert!(linked.iter().all(|a| a.payload["state"] == "unknown"));

    // 後から届いた webhook で中身が埋まり、manual 行は残る
    let opened = pr_payload(
        fx.installation_id,
        "opened",
        90,
        "feat: later",
        None,
        "2026-10-01T00:00:00Z",
    );
    deliver(&app, &fx, &opened).await.expect("opened");
    let row = forge_pull_requests::Entity::find()
        .filter(forge_pull_requests::Column::ProjectId.eq(fx.tp.project_id))
        .filter(forge_pull_requests::Column::Number.eq(90))
        .one(&app.state.db)
        .await
        .expect("query pull request")
        .expect("pull request row");
    assert_eq!(
        row.state,
        entity::forge_pull_requests::PullRequestState::Open
    );
    assert_eq!(row.title, "feat: later");
    assert_eq!(links(&app, task).await.len(), 2);

    forget_github_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// 連携なしは 409、メンバー外・write:task なしは 403、他プロジェクトのタスクは 404。
/// 対照としてオーナーは 201 / 204。PR 取得 API は認可を通るまで呼ばない。
#[tokio::test]
async fn manual_link_authorization() {
    let mock_server = github_mock().await;
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    let body = serde_json::json!({ "number": 87 });

    let outsider = app.insert_user(false, false).await;
    let outsider_token = app
        .insert_pat(outsider.id, fx.tp.tenant_id, vec![Scope::WriteTask], None)
        .await;
    let (status, _) = link(
        &app,
        fx.tp.tenant_id,
        fx.tp.project_id,
        task,
        body.clone(),
        &outsider_token,
    )
    .await;
    assert_eq!(status, 403, "テナントのメンバー外");

    let read_only = app
        .insert_pat(fx.owner_id, fx.tp.tenant_id, vec![Scope::ReadTask], None)
        .await;
    let (status, _) = link(
        &app,
        fx.tp.tenant_id,
        fx.tp.project_id,
        task,
        body.clone(),
        &read_only,
    )
    .await;
    assert_eq!(status, 403, "write:task が無い");

    let token = app
        .insert_pat(fx.owner_id, fx.tp.tenant_id, vec![Scope::WriteTask], None)
        .await;
    // 同じテナントの、連携していない別プロジェクト
    let second_key = format!("S{}", &fx.key[1..]);
    let second_project = insert_project(&app, fx.tp.tenant_id, &second_key).await;
    let (status, _) = link(
        &app,
        fx.tp.tenant_id,
        second_project,
        task,
        body.clone(),
        &token,
    )
    .await;
    assert_eq!(status, 404, "他プロジェクトのタスク");
    let second_status = insert_status(&app, second_project).await;
    let second_task = insert_task(&app, second_project, second_status, fx.owner_id, 1).await;
    let (status, error) = link(
        &app,
        fx.tp.tenant_id,
        second_project,
        second_task,
        body.clone(),
        &token,
    )
    .await;
    assert_eq!(status, 409, "連携が無い");
    assert_eq!(error["message"], "github-integration-missing");

    // 連携先はタスクを読めるだけの PAT にも返る（ボタンの可否に使う）。連携が無ければ null
    assert_eq!(
        forge_repository(&app, fx.tp.tenant_id, fx.tp.project_id, task, &read_only).await,
        serde_json::json!({
            "host": "github",
            "host_url": "https://github.com",
            "repo_owner": REPO_OWNER,
            "repo_name": REPO_NAME,
            "html_url": format!("https://github.com/{REPO_OWNER}/{REPO_NAME}"),
        })
    );
    assert_eq!(
        forge_repository(
            &app,
            fx.tp.tenant_id,
            second_project,
            second_task,
            &read_only
        )
        .await,
        serde_json::Value::Null
    );
    let (status, _) = link(
        &app,
        fx.tp.tenant_id,
        fx.tp.project_id,
        task,
        serde_json::json!({ "number": 0 }),
        &token,
    )
    .await;
    assert_eq!(status, 400, "PR 番号は 1 以上");
    assert!(
        mock_server
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty(),
        "拒否した要求で GitHub を呼ばない"
    );

    let (status, pr) = link(&app, fx.tp.tenant_id, fx.tp.project_id, task, body, &token).await;
    assert_eq!(status, 201);
    let pull_request_id = pr["id"].as_str().expect("id").to_owned();

    assert_eq!(
        unlink(
            &app,
            fx.tp.tenant_id,
            fx.tp.project_id,
            task,
            &pull_request_id,
            &outsider_token
        )
        .await,
        403
    );
    assert_eq!(
        unlink(
            &app,
            fx.tp.tenant_id,
            fx.tp.project_id,
            task,
            &pull_request_id,
            &read_only
        )
        .await,
        403
    );
    assert_eq!(
        unlink(
            &app,
            fx.tp.tenant_id,
            second_project,
            task,
            &pull_request_id,
            &token
        )
        .await,
        404
    );
    assert_eq!(
        unlink(
            &app,
            fx.tp.tenant_id,
            fx.tp.project_id,
            task,
            &pull_request_id,
            &token
        )
        .await,
        204
    );

    forget_github_mock();
    app.cleanup_user(outsider.id).await;
    app.cleanup_user(fx.owner_id).await;
}

const GITLAB_REPO_ID: i64 = 747;

struct GitlabFx {
    app: TestApp,
    gitlab: GitlabMock,
    tp: TestTenantProject,
    task: Uuid,
    token: String,
}

/// `{mock}/gitlab` のサブパスにある、入れ子の group のプロジェクトを連携する。
async fn gitlab_fx(app: TestApp, gitlab: GitlabMock) -> GitlabFx {
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let status_id = insert_status(&app, tp.project_id).await;
    let task = insert_task(&app, tp.project_id, status_id, owner.id, 1).await;
    crate::common::insert_gitlab_integration(
        &app.state.db,
        tp.project_id,
        &gitlab.url,
        "group/sub",
        "app",
        GITLAB_REPO_ID,
        owner.id,
    )
    .await;
    let token = app
        .insert_pat(owner.id, tp.tenant_id, vec![Scope::WriteTask], None)
        .await;
    GitlabFx {
        app,
        gitlab,
        tp,
        task,
        token,
    }
}

impl GitlabFx {
    async fn link(&self, number: i32) -> serde_json::Value {
        let (status, pr) = link(
            &self.app,
            self.tp.tenant_id,
            self.tp.project_id,
            self.task,
            serde_json::json!({ "number": number }),
            &self.token,
        )
        .await;
        assert_eq!(status, 201, "{pr}");
        pr
    }

    fn merge_request_path(&self, number: i32) -> String {
        self.gitlab.api(&format!(
            "/projects/{GITLAB_REPO_ID}/merge_requests/{number}"
        ))
    }

    fn expected_url(&self, number: i32) -> String {
        format!(
            "{}/group/sub/app/-/merge_requests/{number}",
            self.gitlab.url
        )
    }

    async fn requested_paths(&self) -> Vec<String> {
        self.gitlab
            .server
            .received_requests()
            .await
            .expect("requests")
            .iter()
            .map(|r| r.url.path().to_string())
            .collect()
    }
}

/// GitLab から MR を取れなくても、サブパスと入れ子の group を保った MR の URL で結ぶ。
/// 問い合わせは連携のインスタンスへの bot の 1 回だけ。
#[tokio::test]
async fn a_gitlab_link_keeps_the_merge_request_url_when_the_fetch_fails() {
    let gitlab = GitlabMock::start().await;
    let app = TestApp::new_with_gitlab(&gitlab.url).await;
    let fx = gitlab_fx(app, gitlab).await;
    assert!(fx.gitlab.url.ends_with("/gitlab"), "サブパスの instance");
    let pr = fx.link(7).await;
    assert_eq!(pr["html_url"], fx.expected_url(7));
    assert_eq!(pr["state"], "unknown");
    assert_eq!(pr["host"], "gitlab");
    assert_eq!(fx.requested_paths().await, vec![fx.merge_request_path(7)]);
}

/// GitHub App と Forgejo も設定した構成で、GitLab の連携の紐付けは GitLab にだけ問い、
/// 中身を埋める。配信で控えた head のリポジトリは、取り直しで消さない。
#[tokio::test]
async fn a_gitlab_link_asks_only_gitlab_when_every_forge_is_configured() {
    let github = github_mock().await;
    let forgejo = MockServer::start().await;
    let gitlab = GitlabMock::start().await;
    let app = TestApp::new_with_every_forge(&gitlab.url, &forgejo.uri()).await;
    let fx = gitlab_fx(app, gitlab).await;

    // 1 回目は取れず、行だけできる。配信が head のリポジトリを控えた状態にする
    fx.link(7).await;
    fx.app
        .state
        .db
        .execute_unprepared(&format!(
            "UPDATE forge_pull_requests SET head_repo_owner = 'fork/ns', head_repo_name = 'app' \
             WHERE project_id = '{}'",
            fx.tp.project_id
        ))
        .await
        .expect("set head repo");

    Mock::given(method("GET"))
        .and(path(fx.merge_request_path(7)))
        .and(header("private-token", GITLAB_BOT_TOKEN))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 9007, "iid": 7, "project_id": GITLAB_REPO_ID,
            "source_project_id": 99, "target_project_id": GITLAB_REPO_ID, "title": "GitLab の題",
            "description": null, "state": "opened", "draft": false,
            "sha": "a3f92c1e7b81d4000000000000000000000000aa",
            "source_branch": "feat/x", "target_branch": "main",
            "web_url": fx.expected_url(7),
            "author": { "id": 1, "username": "alice", "name": "Alice" },
            "updated_at": "2026-10-01T00:00:00Z", "merged_at": null,
        })))
        .mount(&fx.gitlab.server)
        .await;
    let pr = fx.link(7).await;
    assert_eq!(pr["title"], "GitLab の題");
    assert_eq!(pr["author_handle"], "alice");
    assert_eq!(pr["state"], "open");
    assert_eq!(pr["html_url"], fx.expected_url(7));

    let row = forge_pull_requests::Entity::find()
        .filter(forge_pull_requests::Column::ProjectId.eq(fx.tp.project_id))
        .one(&fx.app.state.db)
        .await
        .expect("query")
        .expect("row");
    assert_eq!(
        (
            row.head_repo_owner.as_deref(),
            row.head_repo_name.as_deref()
        ),
        (Some("fork/ns"), Some("app"))
    );
    assert_eq!(
        fx.requested_paths().await,
        vec![fx.merge_request_path(7), fx.merge_request_path(7)]
    );
    assert!(github.received_requests().await.unwrap().is_empty());
    assert!(forgejo.received_requests().await.unwrap().is_empty());
    forget_github_mock();
}

async fn task_status(app: &TestApp, task_id: Uuid) -> Uuid {
    entity::tasks::Entity::find_by_id(task_id)
        .one(&app.state.db)
        .await
        .expect("query task")
        .expect("task")
        .status_id
}

/// 手動リンクでも、作者に write 権限のある PR だけがタスクを動かす。権限の答えが一時的に取れなければ、
/// PR の取得の失敗と同じく手動リンクだけを作る（TASK-875）。
#[tokio::test]
async fn a_manual_link_moves_tasks_only_for_authors_with_write_permission() {
    let mock_server = github_mock().await;
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let review =
        crate::forgejo_webhook_integration::insert_state_status(&app, fx.tp.project_id, true).await;
    let task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    let token = app
        .insert_pat(fx.owner_id, fx.tp.tenant_id, vec![Scope::WriteTask], None)
        .await;
    for (number, login, response) in [
        (
            92,
            "reader",
            ResponseTemplate::new(200).set_body_json(serde_json::json!({ "permission": "read" })),
        ),
        (93, "flaky", ResponseTemplate::new(503)),
        (
            94,
            "writer",
            ResponseTemplate::new(200).set_body_json(serde_json::json!({ "permission": "write" })),
        ),
    ] {
        let mut pr = api_pull_request(
            number,
            "feat",
            &format!("Closes {}-1", fx.key),
            "2026-10-01T00:00:00Z",
        );
        pr["draft"] = false.into();
        pr["user"]["login"] = login.into();
        pr["head"]["repo"] =
            serde_json::json!({ "name": REPO_NAME, "owner": { "login": REPO_OWNER } });
        Mock::given(method("GET"))
            .and(path(format!(
                "/repos/{REPO_OWNER}/{REPO_NAME}/pulls/{number}"
            )))
            .respond_with(ResponseTemplate::new(200).set_body_json(pr))
            .mount(&mock_server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!(
                "/repos/{REPO_OWNER}/{REPO_NAME}/collaborators/{login}/permission"
            )))
            .respond_with(response)
            .mount(&mock_server)
            .await;
        let (status, linked) = link(
            &app,
            fx.tp.tenant_id,
            fx.tp.project_id,
            task,
            serde_json::json!({ "number": number }),
            &token,
        )
        .await;
        assert_eq!(status, 201, "{linked}");
        let (state, sources, expected) = match login {
            "reader" => ("open", serde_json::json!(["body", "manual"]), fx.status_id),
            "flaky" => ("unknown", serde_json::json!(["manual"]), fx.status_id),
            _ => ("open", serde_json::json!(["body", "manual"]), review),
        };
        assert_eq!(linked["state"], state, "{login}");
        assert_eq!(linked["sources"], sources, "{login}");
        assert_eq!(task_status(&app, task).await, expected, "{login}");
    }
    forget_github_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// 観測済みの PR の手動リンクはタスクを動かさないので権限を聞かず、権限の API が落ちていても
/// 本文のリンクを今の内容に揃える（TASK-875）。
#[tokio::test]
async fn a_manual_link_of_an_observed_pull_request_does_not_need_the_permission() {
    let mock_server = github_mock().await;
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let first = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    let second = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 2).await;
    let third = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 3).await;
    let mut opened = pr_payload(
        fx.installation_id,
        "opened",
        95,
        "feat",
        Some(&format!("{}-1", fx.key)),
        "2026-10-01T00:00:00Z",
    );
    opened["pull_request"]["draft"] = false.into();
    deliver(&app, &fx, &opened).await.expect("opened");
    assert_eq!(links(&app, first).await, vec![("body".to_string(), false)]);

    // 作者が本文の参照先を変えたが、その webhook はまだ届いていない
    let mut pr = api_pull_request(95, "feat", &format!("{}-2", fx.key), "2026-10-01T00:10:00Z");
    pr["draft"] = false.into();
    pr["head"]["repo"] = serde_json::json!({ "name": REPO_NAME, "owner": { "login": REPO_OWNER } });
    Mock::given(method("GET"))
        .and(path(format!("/repos/{REPO_OWNER}/{REPO_NAME}/pulls/95")))
        .respond_with(ResponseTemplate::new(200).set_body_json(pr))
        .mount(&mock_server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/repos/{REPO_OWNER}/{REPO_NAME}/collaborators/octocat/permission"
        )))
        .respond_with(ResponseTemplate::new(503))
        .expect(0)
        .mount(&mock_server)
        .await;
    let token = app
        .insert_pat(fx.owner_id, fx.tp.tenant_id, vec![Scope::WriteTask], None)
        .await;
    let (status, linked) = link(
        &app,
        fx.tp.tenant_id,
        fx.tp.project_id,
        third,
        serde_json::json!({ "number": 95 }),
        &token,
    )
    .await;
    assert_eq!(status, 201, "{linked}");
    assert!(links(&app, first).await.is_empty(), "外れた参照先");
    assert_eq!(links(&app, second).await, vec![("body".to_string(), false)]);
    assert_eq!(
        links(&app, third).await,
        vec![("manual".to_string(), false)]
    );
    mock_server.verify().await;
    forget_github_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// 配信を一度も受けていない GitLab の MR でも、同じプロジェクトの MR で作者が今 Developer 以上なら
/// 手動リンクで動く（TASK-875）。
#[tokio::test]
async fn a_manual_link_moves_the_task_for_an_unseen_merge_request_of_the_same_project() {
    let gitlab = GitlabMock::start().await;
    let app = TestApp::new_with_gitlab(&gitlab.url).await;
    let fx = gitlab_fx(app, gitlab).await;
    let review =
        crate::forgejo_webhook_integration::insert_state_status(&fx.app, fx.tp.project_id, true)
            .await;
    let todo = task_status(&fx.app, fx.task).await;
    let key = entity::projects::Entity::find_by_id(fx.tp.project_id)
        .one(&fx.app.state.db)
        .await
        .expect("query project")
        .expect("project")
        .key;
    // 作者 1 は Developer、作者 2 は Reporter
    for (author, level) in [(1, 30), (2, 20)] {
        fx.gitlab
            .mount_member(
                GITLAB_REPO_ID,
                author,
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "access_level": level, "state": "active" })),
            )
            .await;
    }
    for (number, source_project_id, author, expected) in [
        (8, 99, 1, todo),
        (10, GITLAB_REPO_ID, 2, todo),
        (9, GITLAB_REPO_ID, 1, review),
    ] {
        Mock::given(method("GET"))
            .and(path(fx.merge_request_path(number)))
            .and(header("private-token", GITLAB_BOT_TOKEN))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 9000 + number, "iid": number, "project_id": GITLAB_REPO_ID,
                "source_project_id": source_project_id, "target_project_id": GITLAB_REPO_ID,
                "title": "feat", "description": format!("Closes {key}-1"),
                "state": "opened", "draft": false,
                "sha": "a3f92c1e7b81d4000000000000000000000000aa",
                "source_branch": "feat/x", "target_branch": "main",
                "web_url": fx.expected_url(number),
                "author": { "id": author, "username": "alice", "name": "Alice" },
                "updated_at": "2026-10-01T00:00:00Z", "merged_at": null,
            })))
            .mount(&fx.gitlab.server)
            .await;
        fx.link(number).await;
        assert_eq!(task_status(&fx.app, fx.task).await, expected, "!{number}");
    }
}
