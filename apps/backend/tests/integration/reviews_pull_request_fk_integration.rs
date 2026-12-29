//! `reviews` は `pull_request_id` で PR 行（`forge_pull_requests`）を指し、題・作者・head は PR 行だけが持つ
//! （TASK-701、docs/dev/features/review-findings/index.md の「PR を指すキー」）。

use crate::common::{TestApp, TestTenantProject, TestUser, json_body};
use crate::forge_commit_links_integration::{REPO_NAME, REPO_OWNER, setup};
use crate::review_summary_integration::{
    PR_NUMBER, REVIEWED_HEAD, author_notifications, job_state, link_integration, mount_mocks_by,
    seed_statuses,
};
use axum::http::StatusCode;
use entity::{forge_pull_requests, forge_repositories, notifications, reviews, scopes::Scope};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{Value, json};
use service::forge::events::ForgeRepo;
use service::forge::pull_requests::{PullRequestSnapshot, apply_pull_request};
use uuid::Uuid;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HEAD: &str = "60cdd7795f94fa4e4148ce996c2efb4c363e3f5e";
const PUSHED: &str = "b17cd9000000000000000000000000000000000b";

fn github(name: &str) -> ForgeRepo {
    ForgeRepo {
        host: "github".into(),
        host_url: "https://github.com".into(),
        repo_owner: REPO_OWNER.into(),
        repo_name: name.into(),
    }
}

fn reviews_path(tp: &TestTenantProject) -> String {
    format!(
        "/v1/tenants/{}/projects/{}/reviews",
        tp.tenant_id, tp.project_id
    )
}

async fn token(app: &TestApp, user_id: Uuid, tp: &TestTenantProject) -> String {
    app.insert_pat(
        user_id,
        tp.tenant_id,
        vec![Scope::WriteReview, Scope::ReadReview],
        None,
    )
    .await
}

async fn submit_raw(
    app: &TestApp,
    tp: &TestTenantProject,
    token: &str,
    pr: i32,
) -> (StatusCode, Value) {
    let res = app
        .post_json_with_bearer(
            &reviews_path(tp),
            json!({ "pr_number": pr, "head_sha": HEAD, "summary": "総評", "findings": [] }),
            token,
        )
        .await;
    (res.status(), json_body(res).await)
}

/// ラウンドを 1 本起票し、応答（ラウンドの項目は平らに入る）を返す
async fn submit(app: &TestApp, tp: &TestTenantProject, token: &str, pr: i32) -> Value {
    let (status, body) = submit_raw(app, tp, token, pr).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body
}

async fn get(app: &TestApp, tp: &TestTenantProject, token: &str, suffix: &str) -> Value {
    let res = app
        .get_with_bearer(&format!("{}{suffix}", reviews_path(tp)), token)
        .await;
    let status = res.status();
    let body = json_body(res).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn round(app: &TestApp, review: &Value) -> reviews::Model {
    let id: Uuid = review["id"].as_str().expect("review id").parse().unwrap();
    reviews::Entity::find_by_id(id)
        .one(&app.state.db)
        .await
        .expect("query round")
        .expect("round row")
}

async fn pull_request(app: &TestApp, id: Uuid) -> forge_pull_requests::Model {
    forge_pull_requests::Entity::find_by_id(id)
        .one(&app.state.db)
        .await
        .expect("query pull request")
        .expect("pull request row")
}

async fn pull_request_count(app: &TestApp, project_id: Uuid) -> usize {
    forge_pull_requests::Entity::find()
        .filter(forge_pull_requests::Column::ProjectId.eq(project_id))
        .all(&app.state.db)
        .await
        .expect("query pull requests")
        .len()
}

/// PR の webhook が届いたのと同じ反映をする
async fn webhook(
    app: &TestApp,
    project_id: Uuid,
    repo: &ForgeRepo,
    number: i32,
    head_sha: &str,
    updated_at: &str,
    merged: bool,
) {
    webhook_by(
        app, project_id, repo, number, head_sha, updated_at, merged, "yupix",
    )
    .await;
}

/// 作者を `author` にした `webhook`
#[allow(clippy::too_many_arguments)]
async fn webhook_by(
    app: &TestApp,
    project_id: Uuid,
    repo: &ForgeRepo,
    number: i32,
    head_sha: &str,
    updated_at: &str,
    merged: bool,
    author: &str,
) {
    let updated_at: chrono::DateTime<chrono::Utc> = updated_at.parse().expect("timestamp");
    let event = PullRequestSnapshot {
        title: "hook title".into(),
        body: String::new(),
        author_handle: author.into(),
        state: if merged { "closed" } else { "open" }.into(),
        draft: Some(false),
        merged_at: merged.then_some(updated_at),
        head_sha: head_sha.into(),
        head_branch: "feat".into(),
        head_repo: None,
        html_url: "https://example.test/pr".into(),
        updated_at,
    };
    let applied = apply_pull_request(
        &app.state.db,
        project_id,
        repo,
        number,
        event,
        false,
        None,
        || async { Err::<PullRequestSnapshot, _>(anyhow::anyhow!("取り直しは起きない")) },
        |_| async { Ok(true) },
    )
    .await
    .expect("apply pull request");
    assert!(applied);
}

/// 現在の連携先を `REPO_OWNER/<name>` へ替える（リポジトリの行と PR 行は残る）
async fn relink(app: &TestApp, project_id: Uuid, name: &str) {
    let repository_id = crate::common::ensure_forge_repository(
        &app.state.db,
        project_id,
        "github",
        "https://github.com",
        REPO_OWNER,
        name,
    )
    .await;
    entity::forge_integrations::Entity::update_many()
        .col_expr(
            entity::forge_integrations::Column::RepositoryId,
            sea_orm::sea_query::Expr::value(repository_id),
        )
        .filter(entity::forge_integrations::Column::ProjectId.eq(project_id))
        .exec(&app.state.db)
        .await
        .expect("relink integration");
}

/// 連携の無いプロジェクトのラウンドは、4 つの値が空のリポジトリの行に属す PR 行を指す。
/// その PR 行は、応答には PR 行として出ない
#[tokio::test]
async fn rounds_of_an_unlinked_project_share_a_pull_request_row_that_is_not_exposed() {
    let app = TestApp::new().await;
    let user = app.insert_user_default().await;
    let tp = app.insert_tenant_project(user.id).await;
    let token = token(&app, user.id, &tp).await;

    let first = submit(&app, &tp, &token, 5).await;
    let second = submit(&app, &tp, &token, 5).await;
    assert_eq!(
        (first["round"].as_i64(), second["round"].as_i64()),
        (Some(1), Some(2))
    );
    assert_eq!(second["pr_number"], 5);

    let (first, second) = (round(&app, &first).await, round(&app, &second).await);
    assert_eq!(first.pull_request_id, second.pull_request_id);
    assert_eq!(pull_request_count(&app, tp.project_id).await, 1);
    let row = pull_request(&app, first.pull_request_id).await;
    assert_eq!(
        (row.project_id, row.number, row.state.to_string().as_str()),
        (tp.project_id, 5, "unknown")
    );
    let repository = forge_repositories::Entity::find_by_id(row.repository_id)
        .one(&app.state.db)
        .await
        .expect("query repository")
        .expect("repository row");
    assert_eq!(
        [
            repository.host,
            repository.host_url,
            repository.owner,
            repository.name
        ],
        ["", "", "", ""]
    );

    // 別の PR 番号は別の PR 行で、round は 1 から
    let other = submit(&app, &tp, &token, 6).await;
    assert_eq!(other["round"], 1);
    assert_ne!(
        round(&app, &other).await.pull_request_id,
        first.pull_request_id
    );

    let listed = get(&app, &tp, &token, "/pull-requests").await;
    let listed = listed.as_array().expect("array");
    assert_eq!(listed.len(), 2);
    for row in listed {
        assert_eq!(row["pull_request_id"], Value::Null, "{row}");
        assert_eq!(row["host"], Value::Null, "{row}");
        assert_eq!(row["host_url"], Value::Null, "{row}");
        assert_eq!(row["html_url"], Value::Null, "{row}");
        assert_eq!(row["repository"], Value::Null, "{row}");
        assert_eq!(row["state"], "unknown", "{row}");
    }
    // 既定の読み取りと、`repo=`（連携前の指定）の読み取りの両方でラウンドが返る
    for suffix in ["?pr=5", "?pr=5&repo="] {
        let rounds = get(&app, &tp, &token, suffix).await;
        assert_eq!(rounds.as_array().expect("array").len(), 2, "{suffix}");
    }
    assert_eq!(
        get(&app, &tp, &token, "?pr=6")
            .await
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

/// webhook が先に作った PR 行にラウンドが結ばれ、題・作者・head は PR 行の値で返る。
/// push の webhook で head が進むと、要約ジョブを回さなくても応答の head が進む
#[tokio::test]
async fn a_round_joins_the_webhook_row_and_the_head_follows_pushes() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let token = token(&app, fx.owner_id, &fx.tp).await;
    let repo = github(REPO_NAME);
    webhook(
        &app,
        fx.tp.project_id,
        &repo,
        87,
        HEAD,
        "2026-10-01T00:00:00Z",
        false,
    )
    .await;
    assert_eq!(pull_request_count(&app, fx.tp.project_id).await, 1);

    let review = submit(&app, &fx.tp, &token, 87).await;
    assert_eq!(review["pr_title"], "hook title");
    assert_eq!(review["pr_author"], "yupix");
    assert_eq!(
        pull_request_count(&app, fx.tp.project_id).await,
        1,
        "PR 行は増えない"
    );
    let row = pull_request(&app, round(&app, &review).await.pull_request_id).await;
    assert_eq!((row.state.to_string().as_str(), row.number), ("open", 87));

    let rounds = get(&app, &fx.tp, &token, "?pr=87").await;
    assert_eq!(rounds[0]["pr_title"], "hook title");
    assert_eq!(rounds[0]["pr_author"], "yupix");
    let summary = get(&app, &fx.tp, &token, "/summary?pr=87").await;
    assert_eq!(summary["cached_pr_head_sha"], HEAD);
    let checked_at = summary["pr_head_checked_at"]
        .as_str()
        .expect("checked at")
        .to_owned();

    webhook(
        &app,
        fx.tp.project_id,
        &repo,
        87,
        PUSHED,
        "2026-10-02T00:00:00Z",
        false,
    )
    .await;
    let summary = get(&app, &fx.tp, &token, "/summary?pr=87").await;
    assert_eq!(summary["cached_pr_head_sha"], PUSHED);
    assert!(summary["pr_head_checked_at"].as_str().expect("checked at") > checked_at.as_str());
    assert_eq!(summary["gate"], "outdated");

    let listed = get(&app, &fx.tp, &token, "/pull-requests").await;
    assert_eq!(listed[0]["pull_request_id"], row.id.to_string());
    assert_eq!(listed[0]["state"], "open");
    assert_eq!(listed[0]["host"], "github");
}

/// 連携先を替えた後の同じ番号の PR は別の PR 行で、round は 1 から。古いラウンドは `repo` の指定で読める
#[tokio::test]
async fn switching_the_repository_starts_a_new_pull_request_row() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let token = token(&app, fx.owner_id, &fx.tp).await;
    let old = submit(&app, &fx.tp, &token, 10).await;
    submit(&app, &fx.tp, &token, 10).await;

    relink(&app, fx.tp.project_id, "next").await;
    let new = submit(&app, &fx.tp, &token, 10).await;
    assert_eq!(new["round"], 1);
    assert_ne!(
        round(&app, &new).await.pull_request_id,
        round(&app, &old).await.pull_request_id
    );

    let ids = |rounds: Value| -> Vec<String> {
        rounds
            .as_array()
            .expect("array")
            .iter()
            .map(|r| format!("{}:{}", r["round"], r["id"].as_str().unwrap()))
            .collect()
    };
    // 既定の読み取りは現在の連携先だけ
    assert_eq!(
        ids(get(&app, &fx.tp, &token, "?pr=10").await),
        [format!("1:{}", new["id"].as_str().unwrap())]
    );
    let historical = get(
        &app,
        &fx.tp,
        &token,
        &format!("?pr=10&repo={REPO_OWNER}/{REPO_NAME}"),
    )
    .await;
    assert_eq!(historical.as_array().unwrap().len(), 2);
    assert_eq!(historical[1]["id"], old["id"]);
    let listed = get(&app, &fx.tp, &token, "/pull-requests").await;
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["rounds"], 1);
    assert_eq!(listed[0]["repository"], format!("{REPO_OWNER}/next"));
}

/// 同じ PR への同時の起票は、round が 1 から連番で重複せず、PR 行は 1 行
#[tokio::test]
async fn concurrent_rounds_get_distinct_numbers_on_one_pull_request_row() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let token = token(&app, fx.owner_id, &fx.tp).await;

    let results =
        futures::future::join_all((0..8).map(|_| submit_raw(&app, &fx.tp, &token, 42))).await;

    let mut rounds = Vec::new();
    for (status, body) in results {
        match status {
            StatusCode::CREATED => rounds.push(body["round"].as_i64().unwrap()),
            StatusCode::CONFLICT => {}
            other => panic!("201 か 409 のはず: {other} {body}"),
        }
    }
    rounds.sort_unstable();
    assert!(!rounds.is_empty());
    assert_eq!(rounds, (1..=rounds.len() as i64).collect::<Vec<_>>());
    assert_eq!(pull_request_count(&app, fx.tp.project_id).await, 1);
}

/// マージの通知は、その PR 行のラウンドの作成者に届く。別のリポジトリの同じ番号の PR のラウンドの作成者には届かない
#[tokio::test]
async fn merge_notifies_the_reviewers_of_that_pull_request_row_only() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let old_reviewer = app.insert_user_default().await;
    let new_reviewer = app.insert_user_default().await;
    for user in [&old_reviewer, &new_reviewer] {
        crate::common::ensure_tenant_member_for_project(&app.state.db, fx.tp.project_id, user.id)
            .await;
    }
    let old_token = token(&app, old_reviewer.id, &fx.tp).await;
    let new_token = token(&app, new_reviewer.id, &fx.tp).await;

    submit(&app, &fx.tp, &old_token, 10).await;
    relink(&app, fx.tp.project_id, "next").await;
    submit(&app, &fx.tp, &new_token, 10).await;

    webhook(
        &app,
        fx.tp.project_id,
        &github("next"),
        10,
        HEAD,
        "2026-10-03T00:00:00Z",
        true,
    )
    .await;

    let merged = |user_id: Uuid| {
        let db = app.state.db.clone();
        async move {
            notifications::Entity::find()
                .filter(notifications::Column::UserId.eq(user_id))
                .filter(notifications::Column::NotificationType.eq("pr_merged"))
                .all(&db)
                .await
                .expect("query notifications")
                .len()
        }
    };
    assert_eq!(merged(new_reviewer.id).await, 1);
    assert_eq!(merged(old_reviewer.id).await, 0);
}

/// ラウンドと PR 行の在るプロジェクトを消せる（`reviews` → PR 行の FK で止まらない）
#[tokio::test]
async fn a_project_with_rounds_can_be_deleted() {
    let mut app = TestApp::new_with_github().await;
    let owner = app.insert_user_default().await;
    let tp = app.insert_tenant_project(owner.id).await;
    link_integration(&app, tp.project_id, owner.id).await;
    let token = token(&app, owner.id, &tp).await;
    submit(&app, &tp, &token, 7).await;
    webhook(
        &app,
        tp.project_id,
        &github(REPO_NAME),
        7,
        HEAD,
        "2026-10-01T00:00:00Z",
        false,
    )
    .await;
    assert_eq!(pull_request_count(&app, tp.project_id).await, 1);

    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    let deleted = app
        .delete_with_session(&format!(
            "/v1/tenants/{}/projects/{}",
            tp.tenant_id, tp.project_id
        ))
        .await;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    assert_eq!(pull_request_count(&app, tp.project_id).await, 0);
}

struct JobFixture {
    app: TestApp,
    mock_server: MockServer,
    reviewer: TestUser,
    /// モックの PR 作者（`author_login`）に結んだ利用者
    author: TestUser,
    /// 試験ごとに一意な PR 作者の login（固定値は 1 つの DB を共有する実行で接続の UNIQUE に当たる）
    author_login: String,
    tp: TestTenantProject,
    reviewer_token: String,
}

/// 要約ジョブを回せる連携つきのプロジェクト。呼ぶテストは serial にする（`GITHUB_API_BASE_URL` を差し替える）
async fn job_fixture() -> JobFixture {
    let mock_server = MockServer::start().await;
    // SAFETY: 呼び出し元のテストは serial アトリビュートで他テストとの並列実行を防いでいる。
    unsafe {
        std::env::set_var("GITHUB_API_BASE_URL", mock_server.uri());
    }
    let app = TestApp::new_with_github().await;
    let reviewer = app.insert_user_default().await;
    let author = app.insert_user_default().await;
    let tp = app.insert_tenant_project(reviewer.id).await;
    seed_statuses(&app, tp.project_id).await;
    link_integration(&app, tp.project_id, reviewer.id).await;
    crate::common::ensure_tenant_member_for_project(&app.state.db, tp.project_id, author.id).await;
    let author_login = format!("yupix-{}", Uuid::new_v4().simple());
    let now = chrono::Utc::now();
    entity::oauth_connections::ActiveModel {
        id: Set(Uuid::new_v4()),
        user_id: Set(author.id),
        provider: Set("github".into()),
        provider_user_id: Set(format!("gh-{}", author.id)),
        provider_email: Set(None),
        instance_url: Set(None),
        access_token_enc: Set(None),
        refresh_token_enc: Set(None),
        token_expires_at: Set(None),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        provider_login: Set(Some(author_login.clone())),
    }
    .insert(&app.state.db)
    .await
    .expect("insert oauth connection");
    let marker = service::github::pr_comments::summary_marker(tp.project_id);
    mount_mocks_by(&mock_server, false, &marker, &author_login).await;
    let reviewer_token = token(&app, reviewer.id, &tp).await;
    JobFixture {
        app,
        mock_server,
        reviewer,
        author,
        author_login,
        tp,
        reviewer_token,
    }
}

impl JobFixture {
    async fn run_job(&self) {
        job::review_summary::process(
            job::ReviewSummaryJob {
                project_id: self.tp.project_id,
                pr_number: PR_NUMBER,
                repo_owner: REPO_OWNER.into(),
                repo_name: REPO_NAME.into(),
                host: "github".into(),
                host_url: "https://github.com".into(),
            },
            apalis::prelude::Data::new(job_state(&self.app)),
        )
        .await
        .expect("review summary job");
    }

    async fn submit(&self) -> reviews::Model {
        let review = submit(&self.app, &self.tp, &self.reviewer_token, PR_NUMBER).await;
        round(&self.app, &review).await
    }

    async fn notices(&self) -> u64 {
        author_notifications(&self.app, self.author.id).await
    }

    async fn notified_at(&self, review: &reviews::Model) -> bool {
        reviews::Entity::find_by_id(review.id)
            .one(&self.app.state.db)
            .await
            .expect("query round")
            .expect("round row")
            .author_notified_at
            .is_some()
    }

    async fn webhook(&self) {
        webhook_by(
            &self.app,
            self.tp.project_id,
            &github(REPO_NAME),
            PR_NUMBER,
            REVIEWED_HEAD,
            "2026-10-01T00:00:00Z",
            false,
            &self.author_login,
        )
        .await;
    }

    async fn cleanup(self) {
        self.app.cleanup_user(self.reviewer.id).await;
        self.app.cleanup_user(self.author.id).await;
    }
}

/// 要約ジョブは、ホストから読んだ題・作者・head を PR 行に書く。webhook の持ち物（state・html_url・
/// host_updated_at）には触れない。head が取れなかった実行は、PR 行の head を消さない
#[serial_test::serial]
#[tokio::test]
async fn the_summary_job_records_the_pull_request_meta_on_the_pull_request_row() {
    let fx = job_fixture().await;
    let review = fx.submit().await;
    let before = pull_request(&fx.app, review.pull_request_id).await;
    assert_eq!(
        (
            before.title.as_str(),
            before.author_handle.as_str(),
            &before.head_sha
        ),
        ("", "", &None)
    );

    fx.run_job().await;

    let after = pull_request(&fx.app, review.pull_request_id).await;
    assert_eq!(after.title, "feat: レビュー指摘管理");
    assert_eq!(after.author_handle, fx.author_login);
    assert_eq!(after.head_sha.as_deref(), Some(REVIEWED_HEAD));
    assert!(after.updated_at > before.updated_at);
    assert_eq!(
        (
            after.state.to_string().as_str(),
            after.html_url.as_str(),
            after.host_updated_at,
            after.merged_at
        ),
        ("unknown", "", None, None)
    );
    let summary = get(
        &fx.app,
        &fx.tp,
        &fx.reviewer_token,
        &format!("/summary?pr={PR_NUMBER}"),
    )
    .await;
    assert_eq!(summary["cached_pr_head_sha"], REVIEWED_HEAD);

    // ホストが head を返さない
    fx.mock_server.reset().await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/repos/{REPO_OWNER}/{REPO_NAME}/pulls/{PR_NUMBER}"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "title": "改題",
            "user": { "login": fx.author_login },
            "state": "open"
        })))
        .with_priority(1)
        .mount(&fx.mock_server)
        .await;
    let marker = service::github::pr_comments::summary_marker(fx.tp.project_id);
    mount_mocks_by(&fx.mock_server, false, &marker, &fx.author_login).await;

    fx.run_job().await;

    let kept = pull_request(&fx.app, review.pull_request_id).await;
    assert_eq!(kept.title, "改題");
    assert_eq!(kept.head_sha.as_deref(), Some(REVIEWED_HEAD));
    assert_eq!(
        kept.updated_at, after.updated_at,
        "head を確かめていないので時刻は進めない"
    );

    fx.cleanup().await;
}

/// 作者が分からない PR のラウンドは、要約ジョブが作者を知ったときに 1 度だけ作者へ知らせる。
/// 判定が済んだ印はラウンドに残るので、通知の行が消えた後（保持期間の後）も送り直さない
#[serial_test::serial]
#[tokio::test]
async fn the_author_notice_is_sent_once_even_after_the_notification_is_purged() {
    let fx = job_fixture().await;
    let review = fx.submit().await;
    assert_eq!(fx.notices().await, 0, "起票の時点では作者が分からない");
    assert!(!fx.notified_at(&review).await);

    fx.run_job().await;
    assert_eq!(fx.notices().await, 1);
    assert!(fx.notified_at(&review).await);

    fx.run_job().await;
    assert_eq!(fx.notices().await, 1);

    notifications::Entity::delete_many()
        .filter(notifications::Column::UserId.eq(fx.author.id))
        .exec(&fx.app.state.db)
        .await
        .expect("purge notifications");
    fx.run_job().await;
    assert_eq!(fx.notices().await, 0, "保持期間の後に送り直さない");

    fx.cleanup().await;
}

/// webhook が先に作者を入れた PR では、起票の時点で作者に届く。要約ジョブは 2 通目を出さず、印だけ付ける
#[serial_test::serial]
#[tokio::test]
async fn an_author_known_from_the_webhook_is_notified_at_submission() {
    let fx = job_fixture().await;
    fx.webhook().await;

    let review = fx.submit().await;
    assert_eq!(fx.notices().await, 1);
    assert!(!fx.notified_at(&review).await);

    fx.run_job().await;
    assert_eq!(fx.notices().await, 1);
    assert!(fx.notified_at(&review).await);

    fx.cleanup().await;
}

/// 起票（作者不明）の後に webhook が作者を入れても、要約ジョブはそのラウンドを作者へ知らせる
/// （「PR 行の作者が空だったか」を印の代わりにすると、このラウンドが抜ける）
#[serial_test::serial]
#[tokio::test]
async fn a_round_submitted_before_the_author_was_known_is_still_notified() {
    let fx = job_fixture().await;
    let review = fx.submit().await;
    assert_eq!(fx.notices().await, 0);
    fx.webhook().await;
    assert_eq!(fx.notices().await, 0);

    fx.run_job().await;
    assert_eq!(fx.notices().await, 1);
    assert!(fx.notified_at(&review).await);

    fx.cleanup().await;
}

/// 作者が自分で出したラウンドは知らせず、印だけ付ける
#[serial_test::serial]
#[tokio::test]
async fn the_author_is_not_notified_of_their_own_round() {
    let fx = job_fixture().await;
    let author_token = token(&fx.app, fx.author.id, &fx.tp).await;
    let review = submit(&fx.app, &fx.tp, &author_token, PR_NUMBER).await;
    let review = round(&fx.app, &review).await;

    fx.run_job().await;
    assert_eq!(fx.notices().await, 0);
    assert!(fx.notified_at(&review).await);

    fx.cleanup().await;
}

/// 起票（プロジェクト行 → PR 行）と要約ジョブ（PR 行 → プロジェクト行）が同じ PR で重なっても循環しない。
/// 在る PR 行に INSERT を試すと、ジョブの UPDATE の確定を待って deadlock になる
#[tokio::test]
async fn submitting_does_not_deadlock_with_the_summary_job_on_an_existing_pull_request() {
    use sea_orm::{QuerySelect, TransactionTrait};

    let app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    let tp = app.insert_tenant_project(owner.id).await;
    let token = token(&app, owner.id, &tp).await;
    let review = submit(&app, &tp, &token, 7).await;
    let row = pull_request(&app, round(&app, &review).await.pull_request_id).await;
    let repo = service::reviews::RepoRef::unlinked();

    // 起票の側: プロジェクト行を掴む
    let submit_txn = app.state.db.begin().await.expect("begin submit");
    service::reviews::next_round(&submit_txn, tp.project_id, &repo, 7)
        .await
        .expect("next round");

    // ジョブの側: PR 行を更新してから、プロジェクト行を待つ
    let (updated, wait_updated) = tokio::sync::oneshot::channel();
    let db = app.state.db.clone();
    let job = tokio::spawn(async move {
        let txn = db.begin().await?;
        service::reviews::record_pull_request_meta(&txn, row.id, row.updated_at, "題", None, None)
            .await?;
        updated.send(()).expect("signal");
        entity::projects::Entity::find_by_id(tp.project_id)
            .lock(sea_orm::sea_query::LockType::Update)
            .one(&txn)
            .await?;
        txn.commit().await
    });
    wait_updated
        .await
        .expect("job updated the pull request row");

    let id = service::reviews::ensure_pull_request_row(&submit_txn, tp.project_id, &repo, 7)
        .await
        .expect("ensure must not wait for the job");
    assert_eq!(id, row.id);
    submit_txn.commit().await.expect("commit submit");
    job.await.expect("join").expect("the job must not deadlock");
    assert_eq!(pull_request(&app, row.id).await.title, "題");
}

/// ホストから読む間に PR 行が変わっていたら（webhook が新しい head を書いた）、ジョブのメタは書かない
#[tokio::test]
async fn pull_request_meta_is_not_written_over_a_row_that_changed_since_it_was_read() {
    let app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    let tp = app.insert_tenant_project(owner.id).await;
    let token = token(&app, owner.id, &tp).await;
    let review = submit(&app, &tp, &token, 7).await;
    let seen = pull_request(&app, round(&app, &review).await.pull_request_id).await;
    webhook(
        &app,
        tp.project_id,
        &ForgeRepo {
            host: String::new(),
            host_url: String::new(),
            repo_owner: String::new(),
            repo_name: String::new(),
        },
        7,
        HEAD,
        "2026-10-01T00:00:00Z",
        false,
    )
    .await;
    let pushed = pull_request(&app, seen.id).await;
    assert!(pushed.updated_at > seen.updated_at);

    let record = |seen_updated_at| {
        service::reviews::record_pull_request_meta(
            &app.state.db,
            seen.id,
            seen_updated_at,
            "古い題",
            Some("someone"),
            Some("0000000000000000000000000000000000000000"),
        )
    };
    record(seen.updated_at).await.expect("stale write");
    assert_eq!(pull_request(&app, seen.id).await, pushed);

    // 対照: 読んでから変わっていなければ書く
    record(pushed.updated_at).await.expect("fresh write");
    let after = pull_request(&app, seen.id).await;
    assert_eq!(after.title, "古い題");
    assert_ne!(after.head_sha, pushed.head_sha);
}
