//! 改名の追随で、ラウンドと PR の行の名前が移ることを見る試験の部品（Forgejo と GitLab が使う）。

use chrono::Utc;
use entity::review_findings::{FindingSeverity, FindingState};
use entity::{
    forge_integrations, forge_pull_request_links, forge_pull_requests, review_findings, reviews,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use uuid::Uuid;

use crate::common::{TestApp, insert_extra_project, review_pull_request};

/// 試験で使う PR の番号
pub(crate) const PR: i32 = 5;

/// 置いた行。`moved` は連携と同じプロジェクト・ホスト・名前の行（改名で移る）、
/// `kept` は巻き込まない写し（別のホストの同名・別のプロジェクトの同名）
pub(crate) struct Seed {
    moved_rounds: Vec<Uuid>,
    moved_pull_requests: Vec<Uuid>,
    kept_rounds: Vec<Uuid>,
    kept_pull_requests: Vec<Uuid>,
}

/// マージ可否と未解決の件数（`GET .../reviews/summary` と課題の PR 欄と同じ関数で読む）
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct View {
    pub rounds: i32,
    pub blocking: u64,
    pub gate: String,
    pub task_blocking: Vec<i64>,
}

async fn round(
    app: &TestApp,
    project_id: Uuid,
    reviewer: Uuid,
    host: (&str, &str),
    name: (&str, &str),
    number: i32,
) -> Uuid {
    let id = Uuid::new_v4();
    let pull_request_id = review_pull_request(
        &app.state.db,
        project_id,
        host.0,
        host.1,
        name.0,
        name.1,
        number,
    )
    .await;
    reviews::ActiveModel {
        id: Set(id),
        project_id: Set(project_id),
        pull_request_id: Set(pull_request_id),
        reviewer_id: Set(reviewer),
        round: Set(1),
        head_sha: Set("a".repeat(40)),
        summary: Set(String::new()),
        created_at: Set(Utc::now().into()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .expect("insert round");
    // マージを塞ぐ指摘を 1 件
    review_findings::ActiveModel {
        id: Set(Uuid::new_v4()),
        review_id: Set(id),
        severity: Set(FindingSeverity::High),
        state: Set(FindingState::Open),
        title: Set("塞ぐ指摘".into()),
        body: Set("本文".into()),
        created_at: Set(Utc::now().into()),
        updated_at: Set(Utc::now().into()),
        ..Default::default()
    }
    .insert(&app.state.db)
    .await
    .expect("insert finding");
    id
}

async fn pull_request(
    app: &TestApp,
    project_id: Uuid,
    host: (&str, &str),
    name: (&str, &str),
    number: i32,
) -> Uuid {
    // ラウンドが先に作った行があればそれを使う
    let id = review_pull_request(
        &app.state.db,
        project_id,
        host.0,
        host.1,
        name.0,
        name.1,
        number,
    )
    .await;
    forge_pull_requests::ActiveModel {
        id: Set(id),
        state: Set(entity::forge_pull_requests::PullRequestState::Open),
        // 同じリポジトリの枝からの PR
        head_repo_owner: Set(Some(name.0.into())),
        head_repo_name: Set(Some(name.1.into())),
        ..Default::default()
    }
    .update(&app.state.db)
    .await
    .expect("update pull request");
    id
}

/// 連携行の今の名前で、ラウンド（塞ぐ指摘つき）と課題に結んだ PR の行を置き、写しも置く。
/// 繋ぎ直す前の同じリポジトリのラウンド（`integration_id` が `NULL`）も一つ置く。
pub(crate) async fn seed(
    app: &TestApp,
    row: &forge_integrations::Model,
    tenant_id: Uuid,
    task_id: Uuid,
    reviewer: Uuid,
) -> Seed {
    let repo = service::forge::repository::get(&app.state.db, row.repository_id)
        .await
        .expect("repository");
    let host = (row.host.as_str(), row.host_url.as_str());
    let name = (repo.repo_owner.as_str(), repo.repo_name.as_str());
    let moved_rounds = vec![
        round(app, row.project_id, reviewer, host, name, PR).await,
        round(app, row.project_id, reviewer, host, name, PR + 1).await,
    ];
    let moved_pull_request = pull_request(app, row.project_id, host, name, PR).await;
    forge_pull_request_links::ActiveModel {
        pull_request_id: Set(moved_pull_request),
        task_id: Set(task_id),
        closes: Set(false),
        source: Set(entity::forge_pull_request_links::LinkSource::Body),
        created_at: Set(Utc::now().into()),
    }
    .insert(&app.state.db)
    .await
    .expect("link pull request");

    // 写し: 同じプロジェクトの別のホストの同名と、同じホストの別のプロジェクトの同名
    let other_host = ("github", "https://github.com");
    let other_project = insert_extra_project(app, tenant_id).await;
    let kept_rounds = vec![
        round(app, row.project_id, reviewer, other_host, name, PR).await,
        round(app, other_project, reviewer, host, name, PR).await,
    ];
    let kept_pull_requests = vec![
        pull_request(app, row.project_id, other_host, name, PR).await,
        pull_request(app, other_project, host, name, PR).await,
    ];
    Seed {
        moved_rounds,
        moved_pull_requests: vec![moved_pull_request],
        kept_rounds,
        kept_pull_requests,
    }
}

async fn round_name(app: &TestApp, id: Uuid) -> (String, String) {
    let row = reviews::Entity::find_by_id(id)
        .one(&app.state.db)
        .await
        .expect("query round")
        .expect("round");
    let pull_request = forge_pull_requests::Entity::find_by_id(row.pull_request_id)
        .one(&app.state.db)
        .await
        .expect("query pull request")
        .expect("pull request");
    let repo = service::forge::repository::get(&app.state.db, pull_request.repository_id)
        .await
        .expect("repository");
    (repo.repo_owner, repo.repo_name)
}

async fn pull_request_name(app: &TestApp, id: Uuid) -> (String, String) {
    let row = forge_pull_requests::Entity::find_by_id(id)
        .one(&app.state.db)
        .await
        .expect("query pull request")
        .expect("pull request");
    let repo = service::forge::repository::get(&app.state.db, row.repository_id)
        .await
        .expect("repository");
    assert_eq!(
        (
            row.head_repo_owner.as_deref(),
            row.head_repo_name.as_deref()
        ),
        (
            Some(repo.repo_owner.as_str()),
            Some(repo.repo_name.as_str())
        ),
        "head のリポジトリも同じ名前へ"
    );
    (repo.repo_owner, repo.repo_name)
}

impl Seed {
    /// 移る行は `new` の名前に、写しは `old` の名前のまま
    pub(crate) async fn assert_names(&self, app: &TestApp, new: (&str, &str), old: (&str, &str)) {
        let new = (new.0.to_owned(), new.1.to_owned());
        let old = (old.0.to_owned(), old.1.to_owned());
        for id in &self.moved_rounds {
            assert_eq!(round_name(app, *id).await, new, "移るラウンド");
        }
        for id in &self.moved_pull_requests {
            assert_eq!(pull_request_name(app, *id).await, new, "移る PR の行");
        }
        for id in &self.kept_rounds {
            assert_eq!(round_name(app, *id).await, old, "巻き込まないラウンド");
        }
        for id in &self.kept_pull_requests {
            assert_eq!(
                pull_request_name(app, *id).await,
                old,
                "巻き込まない PR の行"
            );
        }
    }
}

/// 今の連携先から見た PR のマージ可否と、課題に結んだ PR の行ごとの未解決の件数
pub(crate) async fn view(app: &TestApp, project_id: Uuid, task_id: Uuid) -> View {
    let db = &app.state.db;
    let repo = service::reviews::current_repo(db, project_id)
        .await
        .expect("current repo");
    let counts = service::reviews::severity_state_counts(db, project_id, &repo, PR)
        .await
        .expect("counts");
    let blocking = service::reviews::blocking_count(&counts);
    let rounds = service::reviews::round_count(db, project_id, &repo, PR)
        .await
        .expect("rounds");
    let latest = service::reviews::latest_head_sha(db, project_id, &repo, PR)
        .await
        .expect("latest head");
    let (cached, _) = service::reviews::cached_pr_head(db, project_id, &repo, PR)
        .await
        .expect("cached head");
    let gate = service::reviews::review_gate(
        repo.is_linked(),
        rounds,
        blocking,
        cached.as_deref(),
        latest.as_deref(),
    );
    let task_blocking =
        service::reviews::blocking_by_task_pull_request(db, task_id, project_id, true)
            .await
            .expect("task blocking")
            .into_values()
            .collect();
    View {
        rounds,
        blocking,
        gate: format!("{gate:?}"),
        task_blocking,
    }
}
