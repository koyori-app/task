//! push webhook → コミットのリンクとアクティビティ（TASK-140、docs/dev/features/tasks/github-tasks/webhook.md）。

// 受け入れ条件（docs/dev/features/tasks/github-tasks/webhook.md から移した。テストの無い条件はページの「未実装と既知の制限」に残す）
// - webhook: `Push` で 1 コミット / 複数コミット / `KEY-N` 無し / 同じ delivery の再送（行が増えない・アクティビティが増えない）/ 別テナントのキー（リンクされない）
// - 署名検証: 署名が不正なリクエストは 403 で、`forge_webhook_deliveries` の行もジョブも作られない。その後に同じ `delivery_id` の正当なイベントが届いたら初回として処理される
// - アクティビティの冪等: 手で行う操作の履歴は `dedupe_key` が NULL のままで、同じ操作を 2 回すれば 2 行積まれる

use crate::common::{TestApp, TestTenantProject};
use apalis::prelude::Data;
use entity::{
    forge_commit_links, forge_commits, forge_webhook_deliveries, oauth_connections,
    project_members, project_statuses, projects, task_activities, tasks,
};
use hmac::{Hmac, KeyInit, Mac};
use job::github_webhook::{GithubWebhookJob, QUEUE_NAME};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseBackend, EntityTrait,
    PaginatorTrait, QueryFilter, Statement, TransactionTrait,
};
use service::forge::commits::{COMMIT_LINKED_EVENT, apply_push};
use service::forge::events::{ForgeCommit, ForgeEvent, ForgeRepo};
use sha2::Sha256;
use uuid::Uuid;
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// `load_github_test_env` が設定する webhook シークレット
const WEBHOOK_SECRET: &str = "webhook-secret";
pub(crate) const REPO_OWNER: &str = "acme";
pub(crate) const REPO_NAME: &str = "backend";

pub(crate) fn sign(body: &[u8]) -> String {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(WEBHOOK_SECRET.as_bytes()).expect("HMAC key of any size");
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

pub(crate) fn unique_installation_id() -> i64 {
    500_000_000_000_i64 + (Uuid::new_v4().as_u128() % 400_000_000_000) as i64
}

fn sha() -> String {
    format!("{:x}", Uuid::new_v4().as_u128())
        .chars()
        .chain(std::iter::repeat('0'))
        .take(40)
        .collect()
}

pub(crate) struct Fixture {
    pub(crate) owner_id: Uuid,
    pub(crate) tp: TestTenantProject,
    pub(crate) key: String,
    pub(crate) status_id: Uuid,
    pub(crate) installation_id: i64,
}

pub(crate) async fn setup(app: &TestApp) -> Fixture {
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let key = projects::Entity::find_by_id(tp.project_id)
        .one(&app.state.db)
        .await
        .expect("query project")
        .expect("project row")
        .key;
    let status_id = insert_status(app, tp.project_id).await;
    let installation_id = unique_installation_id();
    insert_integration(app, tp.project_id, installation_id, owner.id).await;
    Fixture {
        owner_id: owner.id,
        tp,
        key,
        status_id,
        installation_id,
    }
}

/// プロジェクトを `REPO_OWNER/REPO_NAME` に連携する。
pub(crate) async fn insert_integration(
    app: &TestApp,
    project_id: Uuid,
    installation_id: i64,
    created_by: Uuid,
) {
    crate::common::insert_github_integration(
        &app.state.db,
        project_id,
        installation_id,
        REPO_OWNER,
        REPO_NAME,
        created_by,
    )
    .await;
}

/// Task ユーザーに GitHub を連携させる（OAuth ログインの代わりに接続行を直に入れる）。
pub(crate) async fn link_github_login(app: &TestApp, user_id: Uuid, login: &str) {
    let now = chrono::Utc::now();
    oauth_connections::ActiveModel {
        id: Set(Uuid::new_v4()),
        user_id: Set(user_id),
        provider: Set("github".into()),
        provider_user_id: Set(Uuid::new_v4().to_string()),
        provider_email: Set(None),
        instance_url: Set(None),
        access_token_enc: Set(None),
        refresh_token_enc: Set(None),
        token_expires_at: Set(None),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        provider_login: Set(Some(login.to_lowercase())),
    }
    .insert(&app.state.db)
    .await
    .expect("insert oauth connection");
}

pub(crate) async fn insert_status(app: &TestApp, project_id: Uuid) -> Uuid {
    crate::common::insert_status(
        &app.state.db,
        Uuid::new_v4(),
        project_id,
        "Todo",
        "#888888",
        0,
        project_statuses::StatusCategory::Todo,
        true,
        false,
    )
    .await
    .expect("insert status")
    .id
}

/// テナントに 2 つ目のプロジェクトを足す（キーはテナント内で一意）。
pub(crate) async fn insert_project(app: &TestApp, tenant_id: Uuid, key: &str) -> Uuid {
    projects::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set("second".into()),
        description: Set(String::new()),
        tenant_id: Set(tenant_id),
        icon_emoji: Set(None),
        icon_url: Set(None),
        icon_storage_key: Set(None),
        key: Set(key.into()),
        personal_owner_id: Set(None),
        inherit_tenant_members: Set(true),
        default_status_id: Set(None),
        default_done_status_id: Set(None),
        is_public: Set(false),
        public_attachments: Set(false),
        public_reviews: Set(false),
        auto_progress_on_done: Set(false),
    }
    .insert(&app.state.db)
    .await
    .expect("insert project")
    .id
}

pub(crate) async fn insert_task(
    app: &TestApp,
    project_id: Uuid,
    status_id: Uuid,
    created_by: Uuid,
    seq_id: i32,
) -> Uuid {
    let now = chrono::Utc::now();
    tasks::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id),
        seq_id: Set(seq_id),
        title: Set(format!("task {seq_id}")),
        description: Set(None),
        status_id: Set(status_id),
        priority: Set(tasks::TaskPriority::Medium),
        progress_pct: Set(0),
        progress_before_done: Set(None),
        parent_task_id: Set(None),
        milestone_id: Set(None),
        sprint_id: Set(None),
        soft_deadline: Set(None),
        hard_deadline: Set(None),
        planned_start_on: Set(None),
        require_all_assignees_done: Set(false),
        task_type_id: Set(None),
        estimated_minutes: Set(None),
        is_archived: Set(false),
        created_by: Set(created_by),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        completed_at: Set(None),
        deleted_at: Set(None),
        members_only: Set(false),
        created_via: Set(None),
    }
    .insert(&app.state.db)
    .await
    .expect("insert task")
    .id
}

fn push_payload(installation_id: i64, commits: &[(&str, &str)]) -> serde_json::Value {
    let after = commits
        .last()
        .map_or("0000000000000000000000000000000000000000", |(sha, _)| *sha);
    push_payload_with_range(
        installation_id,
        commits,
        "0000000000000000000000000000000000000000",
        after,
    )
}

/// 切り詰められた push では、先頭コミットは `commits` に載らない
fn push_payload_with_range(
    installation_id: i64,
    commits: &[(&str, &str)],
    before: &str,
    after: &str,
) -> serde_json::Value {
    serde_json::json!({
        "ref": "refs/heads/main",
        "forced": false,
        "created": before.chars().all(|c| c == '0'),
        "before": before,
        "after": after,
        "repository": { "name": REPO_NAME, "owner": { "login": REPO_OWNER } },
        "installation": { "id": installation_id },
        "sender": { "login": "yupix", "id": 20 },
        "commits": commits.iter().map(|(sha, message)| serde_json::json!({
            "id": sha,
            "message": message,
            "timestamp": "2026-09-10T03:00:00Z",
            "url": format!("https://github.com/{REPO_OWNER}/{REPO_NAME}/commit/{sha}"),
            "author": { "name": "Yupix", "email": "yupix@example.com", "username": "yupix" },
        })).collect::<Vec<_>>(),
    })
}

fn repo() -> ForgeRepo {
    ForgeRepo {
        host: "github".into(),
        host_url: "https://github.com".into(),
        repo_owner: REPO_OWNER.into(),
        repo_name: REPO_NAME.into(),
    }
}

fn commit(message: &str) -> ForgeCommit {
    let sha = sha();
    ForgeCommit {
        html_url: format!("https://github.com/{REPO_OWNER}/{REPO_NAME}/commit/{sha}"),
        sha,
        message: message.into(),
        author_handle: "yupix".into(),
        author_name: "Yupix".into(),
        committed_at: chrono::Utc::now(),
    }
}

async fn post_push(
    app: &TestApp,
    delivery_id: &str,
    body: &serde_json::Value,
    signature: Option<&str>,
) -> u16 {
    let body = serde_json::to_vec(body).expect("serialize body");
    let signature = signature.map_or_else(|| sign(&body), str::to_owned);
    app.client()
        .post(format!("{}/v1/github/webhook", app.base_url()))
        .header("content-type", "application/json")
        .header("X-GitHub-Event", "push")
        .header("X-GitHub-Delivery", delivery_id)
        .header("X-Hub-Signature-256", signature)
        .body(body)
        .send()
        .await
        .expect("post webhook")
        .status()
        .as_u16()
}

async fn delivery_rows(app: &TestApp, delivery_id: &str) -> u64 {
    forge_webhook_deliveries::Entity::find()
        .filter(forge_webhook_deliveries::Column::DeliveryId.eq(delivery_id))
        .count(&app.state.db)
        .await
        .expect("count deliveries")
}

/// このプロジェクト宛てに積まれた webhook ジョブ（apalis.jobs.job は JSON の bytea）。
pub(crate) async fn queued_jobs(app: &TestApp, project_id: Uuid) -> Vec<GithubWebhookJob> {
    app.state
        .db
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT convert_from(job, 'UTF8') AS job FROM apalis.jobs \
             WHERE job_type = $1 AND convert_from(job, 'UTF8') LIKE $2 \
             ORDER BY run_at, id",
            [QUEUE_NAME.into(), format!("%{project_id}%").into()],
        ))
        .await
        .expect("query jobs")
        .iter()
        .map(|row| {
            let raw: String = row.try_get("", "job").expect("job column");
            serde_json::from_str(&raw).expect("decode job")
        })
        .collect()
}

/// ワーカーの代わりにジョブを処理する（処理本体はワーカーと同じ関数）。
async fn run_jobs(app: &TestApp, jobs: &[GithubWebhookJob]) {
    for job in jobs {
        let Some(ForgeEvent::Push { repo, commits, .. }) = &job.forge_event else {
            panic!("push ジョブは正規化イベントを持つ");
        };
        apply_push(&app.state.db, job.project_id, repo, commits)
            .await
            .expect("apply push");
    }
}

async fn project_commit_rows(app: &TestApp, project_id: Uuid) -> u64 {
    forge_commits::Entity::find()
        .filter(forge_commits::Column::ProjectId.eq(project_id))
        .count(&app.state.db)
        .await
        .expect("count commits")
}

async fn link_rows(app: &TestApp, task_id: Uuid) -> u64 {
    forge_commit_links::Entity::find()
        .filter(forge_commit_links::Column::TaskId.eq(task_id))
        .count(&app.state.db)
        .await
        .expect("count links")
}

async fn commit_activities(app: &TestApp, task_id: Uuid) -> Vec<task_activities::Model> {
    task_activities::Entity::find()
        .filter(task_activities::Column::TaskId.eq(task_id))
        .filter(task_activities::Column::EventType.eq(COMMIT_LINKED_EVENT))
        .all(&app.state.db)
        .await
        .expect("query activities")
}

/// GitHub が push の `commits` に載せる上限。これに達した push は新しい側が欠けている。
const COMMITS_CAP: usize = 2048;

pub(crate) fn job_state(app: &TestApp) -> job::JobState {
    job::JobState {
        settings: app.state.settings.clone(),
        db: app.state.db.clone(),
        redis_client: app.state.redis_client.clone(),
        smtp_client: app.state.smtp_client.clone(),
        http_client: app.state.http_client.clone(),
        review_summary_storage: app.state.review_summary_storage.clone(),
        github_issue_sync_storage: app.state.github_issue_sync_storage.clone(),
        pg_pool: app.state.pg_pool.clone(),
        oauth_settings: app.state.oauth_settings.clone(),
    }
}

/// List commits API が返すコミット 1 件。
pub(crate) fn api_commit(sha: &str, message: &str) -> serde_json::Value {
    serde_json::json!({
        "sha": sha,
        "html_url": format!("https://github.com/{REPO_OWNER}/{REPO_NAME}/commit/{sha}"),
        "commit": {
            "message": message,
            "author": {
                "name": "Yupix",
                "email": "yupix@example.com",
                "date": "2026-09-10T03:00:00Z"
            }
        },
        "author": { "login": "yupix" }
    })
}

/// 上限で切り詰められた push は、`before...after` の差分だけを取り直してリンクする。
///
/// - `after` からの履歴を辿ると、マージで別の親から辿れる push 前のコミットまで混ざる
/// - 取り直しは 1 ジョブ 1 ページ。続きは次のジョブへ引き継ぐので、大きな push でも進む
/// - 取り直せない間はジョブを成功させない（配信は受信済みなので、成功にすると二度と処理されない）
// serial: GITHUB_API_BASE_URL を差し替えるため、他の GitHub テストと並列に走らせない。
#[serial_test::serial]
#[tokio::test]
async fn truncated_push_backfills_only_the_pushed_range() {
    let mock_server = MockServer::start().await;
    // SAFETY: serial アトリビュートにより他テストとの並列実行を防いでいる。
    unsafe {
        std::env::set_var("GITHUB_API_BASE_URL", mock_server.uri());
    }
    Mock::given(method("POST"))
        .and(path_regex(r"^/app/installations/\d+/access_tokens$"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "token": "ghs_test_installation_token",
            "expires_at": "2030-01-01T00:00:00Z"
        })))
        .mount(&mock_server)
        .await;

    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let pushed_task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    let outside_task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 2).await;

    // 届くのは上限ちょうど。KEY-N を含むコミットは欠けた側にしかない
    let delivered: Vec<(String, String)> = (0..COMMITS_CAP)
        .map(|i| (sha(), format!("chore: 関係のないコミット {i}")))
        .collect();
    let before_sha = sha();
    let head_sha = sha();
    let linked_sha = sha();
    let linked = api_commit(&linked_sha, &format!("fix: ログイン修正 {}-1", fx.key));
    // 差分の 1 ページ目（KEY-N は無い）。2 ページ目に続く件数にする
    let per_page = service::github::commits::PER_PAGE;
    let first_page: Vec<serde_json::Value> = (0..per_page)
        .map(|i| api_commit(&sha(), &format!("chore: 差分 {i}")))
        .collect();
    let total_commits = per_page + 1;

    let compare_path = format!("/repos/{REPO_OWNER}/{REPO_NAME}/compare/{before_sha}...{head_sha}");
    // 最初の 1 回は一時障害にして、成功扱いにならないことを見る
    Mock::given(method("GET"))
        .and(path(compare_path.clone()))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&mock_server)
        .await;
    Mock::given(method("GET"))
        .and(path(compare_path))
        .respond_with(move |req: &wiremock::Request| {
            let page = req
                .url
                .query_pairs()
                .find(|(key, _)| key == "page")
                .and_then(|(_, value)| value.parse::<u32>().ok())
                .unwrap_or(1);
            let commits = if page == 1 {
                first_page.clone()
            } else {
                vec![linked.clone()]
            };
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "total_commits": total_commits,
                "commits": commits,
            }))
        })
        .mount(&mock_server)
        .await;

    // 履歴を辿ると出てくるが、この push には含まれないコミット（別の親から辿れる古いもの）
    Mock::given(method("GET"))
        .and(path(format!("/repos/{REPO_OWNER}/{REPO_NAME}/commits")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([api_commit(
                &sha(),
                &format!("fix: push の外 {}-2", fx.key)
            )])),
        )
        .mount(&mock_server)
        .await;

    let delivered_refs: Vec<(&str, &str)> = delivered
        .iter()
        .map(|(sha, message)| (sha.as_str(), message.as_str()))
        .collect();
    let body = push_payload_with_range(fx.installation_id, &delivered_refs, &before_sha, &head_sha);
    let delivery = Uuid::new_v4().to_string();
    assert_eq!(post_push(&app, &delivery, &body, None).await, 200);

    let jobs = queued_jobs(&app, fx.tp.project_id).await;
    assert_eq!(jobs.len(), 1);

    assert!(
        job::github_webhook::process(jobs[0].clone(), Data::new(job_state(&app)))
            .await
            .is_err(),
        "取り直せない push を成功扱いにしない（再試行させる）"
    );
    assert_eq!(link_rows(&app, pushed_task).await, 0);

    // 1 ページ目。KEY-N は 2 ページ目にあるので、この時点ではまだ結ばれない
    job::github_webhook::process(jobs[0].clone(), Data::new(job_state(&app)))
        .await
        .expect("first backfill page");
    assert_eq!(link_rows(&app, pushed_task).await, 0);

    let continuations: Vec<GithubWebhookJob> = queued_jobs(&app, fx.tp.project_id)
        .await
        .into_iter()
        .filter(|queued| queued.backfill_page.is_some())
        .collect();
    assert_eq!(continuations.len(), 1, "続きのページはジョブとして積む");
    assert_eq!(continuations[0].backfill_page, Some(2));

    // 続きを積んだあと、完了が記録される前にワーカーが落ちるとこのジョブは再実行される。
    // そのとき同じ続きを積み直すと、続きのジョブがページごとに増えていく
    job::github_webhook::process(jobs[0].clone(), Data::new(job_state(&app)))
        .await
        .expect("first backfill page again");
    assert_eq!(
        queued_jobs(&app, fx.tp.project_id)
            .await
            .iter()
            .filter(|queued| queued.backfill_page.is_some())
            .count(),
        1,
        "再実行で続きのジョブを増やさない"
    );

    // 2 ページ目。ここで結ばれ、続きは積まれない
    job::github_webhook::process(continuations[0].clone(), Data::new(job_state(&app)))
        .await
        .expect("second backfill page");
    assert_eq!(link_rows(&app, pushed_task).await, 1);
    assert_eq!(commit_activities(&app, pushed_task).await.len(), 1);
    assert_eq!(
        queued_jobs(&app, fx.tp.project_id)
            .await
            .iter()
            .filter(|queued| queued.backfill_page.is_some())
            .count(),
        1,
        "終端では続きを積まない"
    );

    let commit_row = forge_commits::Entity::find()
        .filter(forge_commits::Column::ProjectId.eq(fx.tp.project_id))
        .one(&app.state.db)
        .await
        .expect("query commit")
        .expect("commit row");
    assert_eq!(
        commit_row.sha, linked_sha,
        "欠けていたコミットを差分から取り直して結ぶ"
    );
    assert_eq!(
        link_rows(&app, outside_task).await,
        0,
        "push に含まれないコミットは結ばない"
    );

    app.cleanup_user(fx.owner_id).await;
}

/// 署名済みの push が受信記録 1 行・ジョブ 1 件になり、処理するとコミットがタスクに結ばれる。
/// 同じ配信の再送・ジョブの再試行・別配信での同じコミットでは行もアクティビティも増えない。
#[tokio::test]
async fn push_webhook_links_commit_once() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let task_id = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;

    let sha = sha();
    let message = format!("fix: ログイン修正 {}-1\n\n本文", fx.key);
    let body = push_payload(fx.installation_id, &[(sha.as_str(), message.as_str())]);
    let delivery = Uuid::new_v4().to_string();

    assert_eq!(post_push(&app, &delivery, &body, None).await, 200);
    assert_eq!(delivery_rows(&app, &delivery).await, 1);
    assert_eq!(queued_jobs(&app, fx.tp.project_id).await.len(), 1);

    // ホストの再送（同じ配信 ID）は受け取るが何も積まない
    assert_eq!(post_push(&app, &delivery, &body, None).await, 200);
    assert_eq!(delivery_rows(&app, &delivery).await, 1);
    let jobs = queued_jobs(&app, fx.tp.project_id).await;
    assert_eq!(jobs.len(), 1, "同じ配信の再送でジョブを積まない");
    assert!(
        jobs[0].payload.is_null(),
        "正規化したイベントのジョブにホストのペイロードを残さない"
    );

    run_jobs(&app, &jobs).await;
    assert_eq!(project_commit_rows(&app, fx.tp.project_id).await, 1);
    assert_eq!(link_rows(&app, task_id).await, 1);
    let activities = commit_activities(&app, task_id).await;
    assert_eq!(activities.len(), 1);
    let commit_row = forge_commits::Entity::find()
        .filter(forge_commits::Column::ProjectId.eq(fx.tp.project_id))
        .one(&app.state.db)
        .await
        .expect("query commit")
        .expect("commit row");
    assert_eq!(commit_row.sha, sha);
    assert_eq!(commit_row.message, message, "実体はメッセージ全文を持つ");
    let activity = &activities[0];
    // 作者（yupix）に GitHub を連携した Task ユーザーはいない
    assert_eq!(activity.user_id, None);
    assert_eq!(
        activity.dedupe_key.as_deref(),
        Some(format!("{COMMIT_LINKED_EVENT}:{}:{task_id}", commit_row.id).as_str())
    );
    assert_eq!(
        activity.payload,
        serde_json::json!({
            "host": "github",
            "sha": sha,
            "message": format!("fix: ログイン修正 {}-1", fx.key),
            "author_handle": "yupix",
            "author_name": "Yupix",
            "html_url": format!("https://github.com/{REPO_OWNER}/{REPO_NAME}/commit/{sha}"),
        })
    );

    // ワーカーの再試行
    run_jobs(&app, &jobs).await;
    // 同じコミットを含む別の配信（別ブランチへの push など）
    let other_delivery = Uuid::new_v4().to_string();
    assert_eq!(post_push(&app, &other_delivery, &body, None).await, 200);
    let jobs = queued_jobs(&app, fx.tp.project_id).await;
    assert_eq!(jobs.len(), 2, "別の配信は初回として積む");
    run_jobs(&app, &jobs).await;

    assert_eq!(project_commit_rows(&app, fx.tp.project_id).await, 1);
    assert_eq!(link_rows(&app, task_id).await, 1);
    assert_eq!(commit_activities(&app, task_id).await.len(), 1);

    app.cleanup_user(fx.owner_id).await;
}

/// 署名が不正な配信は受信記録もジョブも残さない。同じ配信 ID の正当な配信は初回として積まれる
/// （先取りされた配信 ID で本物が重複扱いにならない）。
#[tokio::test]
async fn invalid_signature_leaves_no_delivery_record() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let sha = sha();
    let message = format!("{}-1", fx.key);
    let body = push_payload(fx.installation_id, &[(sha.as_str(), message.as_str())]);
    let delivery = Uuid::new_v4().to_string();

    assert_eq!(
        post_push(&app, &delivery, &body, Some("sha256=deadbeef")).await,
        403
    );
    assert_eq!(delivery_rows(&app, &delivery).await, 0);
    assert!(queued_jobs(&app, fx.tp.project_id).await.is_empty());

    assert_eq!(post_push(&app, &delivery, &body, None).await, 200);
    assert_eq!(delivery_rows(&app, &delivery).await, 1);
    assert_eq!(queued_jobs(&app, fx.tp.project_id).await.len(), 1);

    app.cleanup_user(fx.owner_id).await;
}

/// 同じリポジトリを同じテナントの 2 プロジェクトへ連携しても、1 回の push で同じタスクへのリンクと
/// 履歴は 1 つだけ。連携ごとにジョブが積まれ、キーはテナント全体で解決されるので、両方のジョブが
/// 同じタスクに届く。
#[tokio::test]
async fn same_repository_linked_to_two_projects_links_once() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let task_id = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    let second_project = insert_project(&app, fx.tp.tenant_id, &format!("Q{}", &fx.key[1..])).await;
    insert_integration(&app, second_project, fx.installation_id, fx.owner_id).await;

    let sha = sha();
    let message = format!("fix: {}-1", fx.key);
    let body = push_payload(fx.installation_id, &[(sha.as_str(), message.as_str())]);
    let delivery = Uuid::new_v4().to_string();
    assert_eq!(post_push(&app, &delivery, &body, None).await, 200);

    let mut jobs = queued_jobs(&app, fx.tp.project_id).await;
    jobs.extend(queued_jobs(&app, second_project).await);
    assert_eq!(jobs.len(), 2, "連携ごとにジョブが積まれる");
    run_jobs(&app, &jobs).await;

    assert_eq!(link_rows(&app, task_id).await, 1);
    assert_eq!(commit_activities(&app, task_id).await.len(), 1);
    assert_eq!(project_commit_rows(&app, fx.tp.project_id).await, 1);
    assert_eq!(
        project_commit_rows(&app, second_project).await,
        0,
        "コミット行は受信した連携ではなくリンク先タスクのプロジェクトに置く"
    );

    app.cleanup_user(fx.owner_id).await;
}

/// コミット作者のログイン名が Task ユーザーの GitHub 接続に一致すれば、履歴をそのユーザーの操作にする。
/// 大文字小文字は区別しない。接続が無い作者と、リンク先のプロジェクトに入れない人は NULL のまま。
/// テナントに所属せず共有プロジェクトに明示参加しているゲストは、そのプロジェクトでだけ解決される。
#[tokio::test]
async fn commit_author_resolves_to_linked_user_who_can_view_the_project() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let unique = Uuid::new_v4().simple().to_string()[..8].to_string();

    let member = app.insert_user(false, false).await;
    crate::common::ensure_tenant_member_for_project(&app.state.db, fx.tp.project_id, member.id)
        .await;
    let outsider = app.insert_user(false, false).await;
    link_github_login(&app, member.id, &format!("member-{unique}")).await;
    link_github_login(&app, fx.owner_id, &format!("owner-{unique}")).await;
    link_github_login(&app, outsider.id, &format!("outsider-{unique}")).await;

    // テナントには居ない、共有プロジェクトへ明示参加しただけのゲスト。メンバー指定のあるプロジェクトは
    // テナントメンバーに閉じるので、上のメンバーのケースと混ざらないよう別プロジェクトにする
    let guest = app.insert_user(false, false).await;
    link_github_login(&app, guest.id, &format!("guest-{unique}")).await;
    let guest_key = format!("Q{}", &fx.key[1..]);
    let guest_project = insert_project(&app, fx.tp.tenant_id, &guest_key).await;
    let guest_status = insert_status(&app, guest_project).await;
    project_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(guest_project),
        user_id: Set(guest.id),
        role: Set(project_members::ProjectRole::Member),
    }
    .insert(&app.state.db)
    .await
    .expect("insert guest project member");

    let main = (fx.tp.project_id, fx.status_id, fx.key.clone());
    let guests = (guest_project, guest_status, guest_key);
    let cases = [
        // 大文字小文字違いでも一致する
        (
            &main,
            format!("Member-{}", unique.to_uppercase()),
            Some(member.id),
        ),
        // テナントオーナーはどのプロジェクトも見られる
        (&main, format!("owner-{unique}"), Some(fx.owner_id)),
        // GitHub を連携した Task ユーザーがいない
        (&main, format!("nobody-{unique}"), None),
        // 連携はしているが、リンク先のプロジェクトに入れない
        (&main, format!("outsider-{unique}"), None),
        // 作者のメールアドレスが GitHub アカウントに結び付いていない
        (&main, String::new(), None),
        // ゲストは明示参加した共有プロジェクトで解決される
        (&guests, format!("guest-{unique}"), Some(guest.id)),
        // 対照: ゲストはテナント全体に開いたプロジェクトには入れない
        (&main, format!("guest-{unique}"), None),
    ];
    let mut commits = Vec::new();
    let mut expected = Vec::new();
    for (i, ((project_id, status_id, key), author, user_id)) in cases.into_iter().enumerate() {
        let seq = i as i32 + 1;
        let task_id = insert_task(&app, *project_id, *status_id, fx.owner_id, seq).await;
        let mut authored = commit(&format!("fix: {key}-{seq}"));
        authored.author_handle = author.clone();
        commits.push(authored);
        expected.push((task_id, author, user_id));
    }
    apply_push(&app.state.db, fx.tp.project_id, &repo(), &commits)
        .await
        .expect("apply push");

    for (task_id, author, user_id) in expected {
        let activities = commit_activities(&app, task_id).await;
        assert_eq!(activities.len(), 1, "author_handle = {author:?}");
        assert_eq!(activities[0].user_id, user_id, "author_handle = {author:?}");
    }

    app.cleanup_user(member.id).await;
    app.cleanup_user(outsider.id).await;
    app.cleanup_user(guest.id).await;
    app.cleanup_user(fx.owner_id).await;
}

/// SHA-256 の repo のコミット（64 桁の SHA）も切らずに保存する（TASK-129）。
/// 列が 40 桁のままだと長さの違反で書けない。40 桁目までが同じ別のコミットも別の行になる。
#[tokio::test]
async fn a_sha_256_commit_is_stored_whole() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let task_id = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;

    let sha256 = format!("{}{}", sha(), &sha()[..24]);
    let twin = format!("{}{}", &sha256[..40], "f".repeat(24));
    assert_ne!(sha256, twin);
    let commits: Vec<ForgeCommit> = [&sha256, &twin]
        .iter()
        .map(|full| {
            let mut c = commit(&format!("fix: {}-1", fx.key));
            c.sha = full.to_string();
            c.html_url = format!("https://github.com/{REPO_OWNER}/{REPO_NAME}/commit/{full}");
            c
        })
        .collect();
    apply_push(&app.state.db, fx.tp.project_id, &repo(), &commits)
        .await
        .expect("apply push");

    let mut stored: Vec<String> = forge_commits::Entity::find()
        .filter(forge_commits::Column::ProjectId.eq(fx.tp.project_id))
        .all(&app.state.db)
        .await
        .expect("select")
        .into_iter()
        .map(|row| row.sha)
        .collect();
    stored.sort();
    let mut expected = vec![sha256.clone(), twin.clone()];
    expected.sort();
    assert_eq!(stored, expected);
    assert_eq!(link_rows(&app, task_id).await, 2);

    app.cleanup_user(fx.owner_id).await;
}

/// GitHub の SHA-256 の repo（2026-12 から preview）の push も、webhook から取り込んで
/// 64 桁の SHA を切らずに保存する（TASK-129）
#[tokio::test]
async fn a_sha_256_push_webhook_is_taken_in_whole() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let task_id = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;

    let sha256 = format!("{}{}", sha(), &sha()[..24]);
    assert_eq!(sha256.len(), 64);
    let message = format!("fix: ログイン修正 {}-1", fx.key);
    let mut body = push_payload(
        fx.installation_id,
        &[(sha256.to_uppercase().as_str(), message.as_str())],
    );
    // ブランチを作った push の before は 64 桁のゼロ SHA
    body["before"] = "0".repeat(64).into();
    let delivery = Uuid::new_v4().to_string();

    assert_eq!(post_push(&app, &delivery, &body, None).await, 200);
    let jobs = queued_jobs(&app, fx.tp.project_id).await;
    assert_eq!(jobs.len(), 1);
    run_jobs(&app, &jobs).await;

    let commit_row = forge_commits::Entity::find()
        .filter(forge_commits::Column::ProjectId.eq(fx.tp.project_id))
        .one(&app.state.db)
        .await
        .expect("query commit")
        .expect("commit row");
    assert_eq!(commit_row.sha, sha256);
    assert_eq!(link_rows(&app, task_id).await, 1);

    app.cleanup_user(fx.owner_id).await;
}

/// 複数コミット・複数参照はそれぞれリンクし、同じテナントの別プロジェクトにも結ぶ。
/// キーの無いコミット、存在しないタスク、別テナントのキーはリンクしない。
#[tokio::test]
async fn push_links_each_reference_within_the_tenant() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let task1 = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    let task2 = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 2).await;

    // 同じテナントの別プロジェクト（対照: テナント内ならプロジェクトをまたいで結ぶ）
    let sibling_key = format!("Q{}", &fx.key[1..]);
    let sibling_project = insert_project(&app, fx.tp.tenant_id, &sibling_key).await;
    let sibling_status = insert_status(&app, sibling_project).await;
    let sibling_task = insert_task(&app, sibling_project, sibling_status, fx.owner_id, 1).await;

    // 別テナント
    let other = setup(&app).await;
    let other_task = insert_task(
        &app,
        other.tp.project_id,
        other.status_id,
        other.owner_id,
        1,
    )
    .await;

    let key = &fx.key;
    let commits = vec![
        commit(&format!("feat: {key}-1")),
        commit(&format!("fix: {key}-1 Closes {key}-2 {sibling_key}-1")),
        commit("chore: キーの無いコミット"),
        commit(&format!("chore: 存在しないタスク {key}-999")),
        commit(&format!("chore: 別テナントのキー {}-1", other.key)),
    ];
    apply_push(&app.state.db, fx.tp.project_id, &repo(), &commits)
        .await
        .expect("apply push");

    assert_eq!(
        project_commit_rows(&app, fx.tp.project_id).await,
        2,
        "タスクに結ばないコミットは積まない"
    );
    assert_eq!(
        project_commit_rows(&app, sibling_project).await,
        1,
        "別プロジェクトのタスクに結ぶコミットの行はそのプロジェクトに置く"
    );
    assert_eq!(link_rows(&app, task1).await, 2);
    assert_eq!(link_rows(&app, task2).await, 1);
    assert_eq!(link_rows(&app, sibling_task).await, 1);
    assert_eq!(
        link_rows(&app, other_task).await,
        0,
        "別テナントには結ばない"
    );
    assert_eq!(commit_activities(&app, task1).await.len(), 2);
    assert_eq!(commit_activities(&app, task2).await.len(), 1);
    assert_eq!(commit_activities(&app, sibling_task).await.len(), 1);
    assert!(commit_activities(&app, other_task).await.is_empty());

    // 同じ push をもう一度処理しても増えない
    apply_push(&app.state.db, fx.tp.project_id, &repo(), &commits)
        .await
        .expect("apply push again");
    assert_eq!(project_commit_rows(&app, fx.tp.project_id).await, 2);
    assert_eq!(link_rows(&app, task1).await, 2);
    assert_eq!(commit_activities(&app, task1).await.len(), 2);
    assert_eq!(commit_activities(&app, task2).await.len(), 1);

    // 手で行う操作の履歴は dedupe_key が NULL のままで、同じ操作を 2 回すれば 2 行積まれる
    for _ in 0..2 {
        service::events::task::dispatch(
            &app.state.db,
            &service::events::task::TaskEventContext {
                project_id: fx.tp.project_id,
                task_id: task1,
                actor_id: Some(fx.owner_id),
                notify: false,
            },
            service::events::task::TaskEvent::StatusChanged {
                from: "Backlog".into(),
                to: "Todo".into(),
            },
        )
        .await
        .expect("record manual activity");
    }
    let manual = task_activities::Entity::find()
        .filter(task_activities::Column::TaskId.eq(task1))
        .filter(task_activities::Column::EventType.eq("status_changed"))
        .all(&app.state.db)
        .await
        .expect("query manual activities");
    assert_eq!(manual.len(), 2);
    assert!(manual.iter().all(|a| a.dedupe_key.is_none()));

    app.cleanup_user(fx.owner_id).await;
    app.cleanup_user(other.owner_id).await;
}

/// TASK-628: 同じキーを繰り返し含む push は、参照をまとめて 1 回で解決し、コミットの実体は
/// コミットとリンク先のプロジェクトの組ごとに 1 回だけ UPSERT する。作者の照合と表示の可否も
/// 同じ入力では 1 回だけ見る。プロジェクトをまたぐ場合のリンク・履歴・作者の表示と、再配送で
/// 増えないことは今までどおり。修正前はコミットごとに解決し、リンク先のタスクごとに UPSERT していた — 赤。
#[tokio::test]
async fn push_resolves_repeated_refs_once_and_upserts_per_commit_and_project() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let unique = Uuid::new_v4().simple().to_string()[..8].to_string();
    let task1 = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    let task2 = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 2).await;
    // 同じテナントの別プロジェクト。テナントのメンバーを受け継がせず、作者（テナントメンバー）を入れない
    let sibling_key = format!("Q{}", &fx.key[1..]);
    let sibling_project = insert_project(&app, fx.tp.tenant_id, &sibling_key).await;
    let sibling_status = insert_status(&app, sibling_project).await;
    let sibling_task = insert_task(&app, sibling_project, sibling_status, fx.owner_id, 1).await;
    let member = app.insert_user(false, false).await;
    crate::common::ensure_tenant_member_for_project(&app.state.db, fx.tp.project_id, member.id)
        .await;
    app.state
        .db
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "UPDATE projects SET inherit_tenant_members = false WHERE id = $1",
            [sibling_project.into()],
        ))
        .await
        .expect("restrict sibling project");
    let login = format!("member-{unique}");
    link_github_login(&app, member.id, &login).await;

    // 5 つのコミットが同じ 3 つのタスク（本プロジェクトの 2 件と別プロジェクトの 1 件）を指す。
    // 1 つの本文に同じキーが二度出るものも混ぜる
    let key = &fx.key;
    let commits: Vec<ForgeCommit> = (0..5)
        .map(|i| {
            let mut c = commit(&format!(
                "fix: {key}-1 {key}-2 {sibling_key}-1{}",
                if i % 2 == 0 {
                    format!(" refs {key}-1")
                } else {
                    String::new()
                }
            ));
            c.author_handle = login.clone();
            c
        })
        .collect();

    let count = |sql: &[String], needle: &str| sql.iter().filter(|s| s.contains(needle)).count();
    app.clear_sql_log();
    apply_push(&app.state.db, fx.tp.project_id, &repo(), &commits)
        .await
        .expect("apply push");
    let sql = app.sql_since_clear();
    // 参照の解決はプロジェクトのキーで 1 本、プロジェクトごとのタスクで 2 本
    assert_eq!(count(&sql, r#"FROM "tasks""#), 2, "{sql:#?}");
    // 実体は 5 コミット × 2 プロジェクト（タスクの数 3 ではない）
    assert_eq!(count(&sql, "INSERT INTO forge_commits"), 10, "{sql:#?}");
    // 作者の照合は 1 回
    assert_eq!(count(&sql, r#"FROM "oauth_connections""#), 1, "{sql:#?}");
    // 表示の可否はプロジェクトごとに 1 回（所属行のロールの照合が入口）
    assert_eq!(
        count(
            &sql,
            r#"SELECT "tenant_members"."role" FROM "tenant_members""#
        ),
        2,
        "{sql:#?}"
    );
    // リンクと履歴はコミットとタスクの組ごと（5 × 3）
    assert_eq!(
        count(&sql, "INSERT INTO forge_commit_links"),
        15,
        "{sql:#?}"
    );

    assert_eq!(project_commit_rows(&app, fx.tp.project_id).await, 5);
    assert_eq!(project_commit_rows(&app, sibling_project).await, 5);
    for task_id in [task1, task2, sibling_task] {
        assert_eq!(link_rows(&app, task_id).await, 5);
        assert_eq!(commit_activities(&app, task_id).await.len(), 5);
    }
    // 作者は本プロジェクトでは表示し、入れない別プロジェクトでは表示しない
    for task_id in [task1, task2] {
        assert!(
            commit_activities(&app, task_id)
                .await
                .iter()
                .all(|a| a.user_id == Some(member.id))
        );
    }
    assert!(
        commit_activities(&app, sibling_task)
            .await
            .iter()
            .all(|a| a.user_id.is_none())
    );

    // 再配送しても増えない
    apply_push(&app.state.db, fx.tp.project_id, &repo(), &commits)
        .await
        .expect("apply push again");
    assert_eq!(project_commit_rows(&app, fx.tp.project_id).await, 5);
    assert_eq!(project_commit_rows(&app, sibling_project).await, 5);
    for task_id in [task1, task2, sibling_task] {
        assert_eq!(link_rows(&app, task_id).await, 5);
        assert_eq!(commit_activities(&app, task_id).await.len(), 5);
    }

    app.cleanup_user(member.id).await;
    app.cleanup_user(fx.owner_id).await;
}

/// 保持期間（30 日）を超えた受信記録は掃除され、キューの既存ジョブを消さずに
/// 同じ配信 ID の再送を新規として受け入れる（期限超過でも削除前は重複扱い）。
#[tokio::test]
async fn forge_webhook_delivery_retention_purges_old_and_allows_redelivery() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;

    let sha = sha();
    let message = format!("fix: {}-1", fx.key);
    let body = push_payload(fx.installation_id, &[(sha.as_str(), message.as_str())]);
    let delivery = Uuid::new_v4().to_string();

    assert_eq!(post_push(&app, &delivery, &body, None).await, 200);
    assert_eq!(delivery_rows(&app, &delivery).await, 1);
    assert_eq!(queued_jobs(&app, fx.tp.project_id).await.len(), 1);

    // 受信記録の作成時刻だけを 31 日前に戻す
    app.state
        .db
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "UPDATE forge_webhook_deliveries \
             SET created_at = CURRENT_TIMESTAMP - INTERVAL '31 days' \
             WHERE delivery_id = $1",
            [delivery.clone().into()],
        ))
        .await
        .expect("backdate delivery row");

    // 期限超過後でも削除前は重複扱いとなり、ジョブは増えない
    assert_eq!(post_push(&app, &delivery, &body, None).await, 200);
    assert_eq!(delivery_rows(&app, &delivery).await, 1);
    assert_eq!(queued_jobs(&app, fx.tp.project_id).await.len(), 1);

    let deleted = job::forge_webhook_retention::purge_once(&app.state.db)
        .await
        .expect("purge old forge webhook deliveries");
    assert!(deleted >= 1, "30 日を超えた受信記録が 1 件以上消える");

    assert_eq!(
        delivery_rows(&app, &delivery).await,
        0,
        "30 日を超えた受信記録は掃除で消える"
    );
    assert_eq!(
        queued_jobs(&app, fx.tp.project_id).await.len(),
        1,
        "掃除でキュー内の既存ジョブは消さない"
    );

    // 削除後に同じ配信 ID を 2 回再送すると、1 回目だけ新規投入され 2 回目は重複になる
    assert_eq!(post_push(&app, &delivery, &body, None).await, 200);
    assert_eq!(post_push(&app, &delivery, &body, None).await, 200);
    assert_eq!(delivery_rows(&app, &delivery).await, 1);
    assert_eq!(queued_jobs(&app, fx.tp.project_id).await.len(), 2);

    app.cleanup_user(fx.owner_id).await;
}

/// 保持期間（30 × 24 時間）の境界ちょうどは残し、1 マイクロ秒でも超えた行だけを消す。
/// 異なる host_url の同一配信 ID、連携 ID 付きの鍵、元配信と backfill 鍵の寿命が互いに独立であることを確かめる。
#[tokio::test]
async fn forge_webhook_delivery_retention_boundary_and_key_isolation() {
    use std::collections::BTreeSet;

    // 仕様の保持期間（30 × 24 時間）を実装定数に頼らずマイクロ秒で持つ
    const RETENTION_US: i64 = 30 * 24 * 60 * 60 * 1_000_000;

    let app = TestApp::new().await;
    let tx = app.state.db.begin().await.expect("begin tx");

    // 同一 DB を共有する先行テスト由来の期限超過行があれば基準前に片付ける
    job::forge_webhook_retention::purge_once(&tx)
        .await
        .expect("baseline purge");

    let tag = Uuid::new_v4();
    let int_id = Uuid::new_v4();
    let proj_id = Uuid::new_v4();

    // (host, host_url, delivery_id, CURRENT_TIMESTAMP からの経過マイクロ秒, 削除されるべきか)
    let cases: Vec<(&str, &str, String, i64, bool)> = vec![
        (
            "github",
            "https://github.com",
            format!("exact-{tag}"),
            RETENTION_US,
            false,
        ),
        (
            "github",
            "https://github.com",
            format!("older-1us-{tag}"),
            RETENTION_US + 1,
            true,
        ),
        (
            "github",
            "https://github.com",
            format!("newer-1us-{tag}"),
            RETENTION_US - 1,
            false,
        ),
        // 異なる host_url の同一配信 ID: 古い側だけ消え、新しい側は残る
        (
            "github",
            "https://github.com",
            format!("shared-{tag}"),
            RETENTION_US + 60_000_000,
            true,
        ),
        (
            "github",
            "https://ghe.example.com",
            format!("shared-{tag}"),
            RETENTION_US - 60_000_000,
            false,
        ),
        // 連携 ID 付きの鍵（Forgejo / GitLab）
        (
            "forgejo",
            "https://code.example.com",
            format!("{int_id}:old-{tag}"),
            RETENTION_US + 1,
            true,
        ),
        (
            "forgejo",
            "https://code.example.com",
            format!("{int_id}:exact-{tag}"),
            RETENTION_US,
            false,
        ),
        (
            "gitlab",
            "https://gitlab.example.com",
            format!("{int_id}:old-{tag}"),
            RETENTION_US + 1,
            true,
        ),
        (
            "gitlab",
            "https://gitlab.example.com",
            format!("{int_id}:new-{tag}"),
            RETENTION_US - 1,
            false,
        ),
        // 古い元配信と新しい backfill 鍵、古い backfill 鍵（寿命は独立）
        (
            "github",
            "https://github.com",
            format!("orig-{tag}"),
            RETENTION_US + 3_600_000_000,
            true,
        ),
        (
            "github",
            "https://github.com",
            format!("backfill:orig-{tag}:{int_id}:{proj_id}:deadbeef:2"),
            RETENTION_US - 3_600_000_000,
            false,
        ),
        (
            "github",
            "https://github.com",
            format!("backfill:orig-{tag}:{int_id}:{proj_id}:deadbeef:3"),
            RETENTION_US + 1,
            true,
        ),
    ];

    let mut inserted_ids = Vec::with_capacity(cases.len());
    let mut expected_deleted = 0u64;
    let mut expected_remaining = BTreeSet::new();

    for (host, host_url, delivery_id, age_us, should_delete) in cases {
        let id = Uuid::new_v4();
        inserted_ids.push(id);
        if should_delete {
            expected_deleted += 1;
        } else {
            expected_remaining.insert(id);
        }
        tx.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "INSERT INTO forge_webhook_deliveries (id, host, host_url, delivery_id, created_at) \
             VALUES ($1, $2, $3, $4, CURRENT_TIMESTAMP - ($5::bigint * INTERVAL '1 microsecond'))",
            [
                id.into(),
                host.into(),
                host_url.into(),
                delivery_id.into(),
                age_us.into(),
            ],
        ))
        .await
        .expect("insert delivery case");
    }

    let deleted = job::forge_webhook_retention::purge_once(&tx)
        .await
        .expect("purge_once in tx");
    assert_eq!(deleted, expected_deleted, "期限超過の行だけを削除する");

    let remaining: BTreeSet<Uuid> = forge_webhook_deliveries::Entity::find()
        .filter(forge_webhook_deliveries::Column::Id.is_in(inserted_ids))
        .all(&tx)
        .await
        .expect("query remaining deliveries")
        .into_iter()
        .map(|row| row.id)
        .collect();
    assert_eq!(
        remaining, expected_remaining,
        "境界ちょうど・期限内の行と独立した新しい鍵だけが残る"
    );

    let deleted_again = job::forge_webhook_retention::purge_once(&tx)
        .await
        .expect("second purge_once in tx");
    assert_eq!(deleted_again, 0, "再実行では追加削除が起きない");

    tx.rollback().await.expect("rollback tx");
}

/// スイーパーを複数同時起動しても初回の掃除で古い行だけを消し、新しい行は残し、
/// shutdown 通知で両方とも終了する。また DB 接続エラー時は Err を返す。
#[tokio::test]
async fn forge_webhook_delivery_retention_sweeper_lifecycle_and_db_error() {
    use std::time::Duration;

    let app = TestApp::new().await;
    let old_id = Uuid::new_v4();
    let fresh_id = Uuid::new_v4();
    let tag = Uuid::new_v4();

    app.state
        .db
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "INSERT INTO forge_webhook_deliveries (id, host, host_url, delivery_id, created_at) \
             VALUES ($1, 'github', 'https://github.com', $2, CURRENT_TIMESTAMP - INTERVAL '31 days'), \
                    ($3, 'github', 'https://github.com', $4, CURRENT_TIMESTAMP)",
            [
                old_id.into(),
                format!("sweeper-old-{tag}").into(),
                fresh_id.into(),
                format!("sweeper-fresh-{tag}").into(),
            ],
        ))
        .await
        .expect("insert sweeper test rows");

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let sweeper1 = tokio::spawn(job::forge_webhook_retention::run_sweeper(
        job_state(&app),
        shutdown_rx.clone(),
    ));
    let sweeper2 = tokio::spawn(job::forge_webhook_retention::run_sweeper(
        job_state(&app),
        shutdown_rx,
    ));

    // 固定 sleep に頼らず、期限付きで古い行の削除完了を待つ
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let exists = forge_webhook_deliveries::Entity::find_by_id(old_id)
                .one(&app.state.db)
                .await
                .expect("query old row")
                .is_some();
            if !exists {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("sweeper should purge expired row on startup");

    shutdown_tx.send(true).expect("send shutdown");
    tokio::time::timeout(Duration::from_secs(5), async {
        sweeper1.await.expect("sweeper 1 joined");
        sweeper2.await.expect("sweeper 2 joined");
    })
    .await
    .expect("both sweepers should stop on shutdown");

    assert!(
        forge_webhook_deliveries::Entity::find_by_id(fresh_id)
            .one(&app.state.db)
            .await
            .expect("query fresh row")
            .is_some(),
        "新しい行は複数スイーパーの同時実行でも消えない"
    );

    forge_webhook_deliveries::Entity::delete_by_id(fresh_id)
        .exec(&app.state.db)
        .await
        .expect("cleanup fresh row");

    // 共有プールを閉じずに専用接続を閉じて DB エラーを確かめる
    let dedicated = sea_orm::Database::connect(&app.state.settings.database_url)
        .await
        .expect("connect dedicated db");
    let closed = dedicated.clone();
    dedicated.close().await.expect("close dedicated db");
    let err = job::forge_webhook_retention::purge_once(&closed)
        .await
        .expect_err("purge_once on closed connection should return Err");
    assert!(!err.to_string().is_empty());

    // 共有プールは引き続き使える
    forge_webhook_deliveries::Entity::find()
        .count(&app.state.db)
        .await
        .expect("shared pool remains usable");
}

/// 1 つのコミットメッセージから拾う参照は 50 件までで、51 件目のタスクにはリンクも履歴も付かない（TASK-875）。
#[tokio::test]
async fn commit_message_references_stop_at_the_limit() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let mut tasks = Vec::new();
    for seq in 1..=51 {
        tasks.push(insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, seq).await);
    }
    let message: String = (1..=51).map(|seq| format!("{}-{seq} ", fx.key)).collect();
    apply_push(
        &app.state.db,
        fx.tp.project_id,
        &repo(),
        &[commit(&message)],
    )
    .await
    .expect("apply push");

    for (index, task) in tasks.iter().enumerate() {
        let expected = u64::from(index < 50);
        assert_eq!(link_rows(&app, *task).await, expected, "{} 件目", index + 1);
        assert_eq!(
            commit_activities(&app, *task).await.len() as u64,
            expected,
            "{} 件目",
            index + 1
        );
    }
    app.cleanup_user(fx.owner_id).await;
}
