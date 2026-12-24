//! リポジトリの行（`forge_repositories`）の作られ方と寿命（TASK-700、
//! docs/dev/features/tasks/github-tasks/index.md の「forge_repositories」）。
//!
//! - 行は `(project_id, host, host_url, owner, name)` ごとに 1 行で、書き込む経路だけが作る
//! - 連携の切り替え・解除・改名は、古い行と、それを指す PR の行に触れない

use crate::common::TestApp;
use crate::forge_commit_links_integration::{
    Fixture, REPO_NAME, REPO_OWNER, insert_project, insert_status, insert_task, setup,
};
use crate::forge_pull_request_links_integration::{get_forge, repo};
use entity::{
    forge_branch_links, forge_commits, forge_integrations, forge_pull_requests, forge_repositories,
    scopes::Scope,
};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder};
use service::forge::events::{ForgeCommit, ForgeRepo};
use service::forge::integration;
use service::forge::pull_requests::{PullRequestSnapshot, apply_pull_request};
use uuid::Uuid;

const FORGEJO_URL: &str = "https://code.example";

fn repo_named(name: &str) -> ForgeRepo {
    ForgeRepo {
        repo_name: name.into(),
        ..repo()
    }
}

fn forgejo_repo(name: &str) -> ForgeRepo {
    ForgeRepo {
        host: "forgejo".into(),
        host_url: FORGEJO_URL.into(),
        repo_owner: "org".into(),
        repo_name: name.into(),
    }
}

fn snapshot(title: &str, updated_at: &str) -> PullRequestSnapshot {
    PullRequestSnapshot {
        title: title.into(),
        body: String::new(),
        author_handle: "yupix".into(),
        state: "open".into(),
        draft: Some(false),
        merged_at: None,
        head_sha: "a3f92c1e7b81d4000000000000000000000000aa".into(),
        head_branch: "feat".into(),
        head_repo: None,
        html_url: "https://example.test/pr".into(),
        updated_at: updated_at.parse().expect("timestamp"),
    }
}

async fn apply(
    app: &TestApp,
    project_id: Uuid,
    repo: &ForgeRepo,
    number: i32,
    event: PullRequestSnapshot,
    generation: Option<Uuid>,
) -> bool {
    apply_pull_request(
        &app.state.db,
        project_id,
        repo,
        number,
        event,
        false,
        generation,
        || async { Err::<PullRequestSnapshot, _>(anyhow::anyhow!("取り直しは起きない")) },
        |_| async { Ok(true) },
    )
    .await
    .expect("apply pull request")
}

fn commit(message: &str) -> ForgeCommit {
    ForgeCommit {
        sha: format!("{:040x}", Uuid::new_v4().as_u128() >> 8),
        message: message.into(),
        author_handle: "yupix".into(),
        author_name: "Yupix".into(),
        committed_at: chrono::Utc::now(),
        html_url: "https://example.test/commit".into(),
    }
}

/// プロジェクトのリポジトリの行の `(id, name)`。名前の順
async fn repositories(app: &TestApp, project_id: Uuid) -> Vec<(Uuid, String)> {
    forge_repositories::Entity::find()
        .filter(forge_repositories::Column::ProjectId.eq(project_id))
        .order_by_asc(forge_repositories::Column::Name)
        .all(&app.state.db)
        .await
        .expect("query repositories")
        .into_iter()
        .map(|row| (row.id, row.name))
        .collect()
}

async fn pull_requests(app: &TestApp, project_id: Uuid) -> Vec<forge_pull_requests::Model> {
    forge_pull_requests::Entity::find()
        .filter(forge_pull_requests::Column::ProjectId.eq(project_id))
        .order_by_asc(forge_pull_requests::Column::Number)
        .order_by_asc(forge_pull_requests::Column::CreatedAt)
        .all(&app.state.db)
        .await
        .expect("query pull requests")
}

async fn forge_of(app: &TestApp, fx: &Fixture, task_id: Uuid) -> serde_json::Value {
    let token = app
        .insert_pat(fx.owner_id, fx.tp.tenant_id, vec![Scope::ReadTask], None)
        .await;
    let (status, forge) = get_forge(app, fx.tp.tenant_id, fx.tp.project_id, task_id, &token).await;
    assert_eq!(status, 200, "{forge}");
    forge
}

fn names(row: &serde_json::Value) -> [&str; 4] {
    ["host", "host_url", "repo_owner", "repo_name"].map(|key| row[key].as_str().expect(key))
}

#[tokio::test]
async fn events_of_one_repository_share_one_row_and_the_response_keeps_its_shape() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let project_id = fx.tp.project_id;
    let task = insert_task(&app, project_id, fx.status_id, fx.owner_id, 1).await;
    let reference = format!("{}-1", fx.key);

    assert!(
        apply(
            &app,
            project_id,
            &repo(),
            7,
            snapshot(&format!("feat {reference}"), "2026-10-01T00:00:00Z"),
            None,
        )
        .await
    );
    service::forge::commits::apply_push(
        &app.state.db,
        project_id,
        &repo(),
        &[commit(&format!("fix: {reference}"))],
    )
    .await
    .expect("apply push");
    service::forge::branches::apply_branch_created(
        &app.state.db,
        project_id,
        &repo(),
        &format!("feat/{reference}"),
        "https://example.test/tree",
    )
    .await
    .expect("branch created");

    // 連携の接続が作った行を、3 つの表が指す
    let rows = repositories(&app, project_id).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let repository_id = rows[0].0;
    let integration_row = forge_integrations::Entity::find()
        .filter(forge_integrations::Column::ProjectId.eq(project_id))
        .one(&app.state.db)
        .await
        .expect("query integration")
        .expect("integration row");
    assert_eq!(integration_row.repository_id, repository_id);
    assert_eq!(
        pull_requests(&app, project_id).await[0].repository_id,
        repository_id
    );
    let commits = forge_commits::Entity::find()
        .filter(forge_commits::Column::ProjectId.eq(project_id))
        .all(&app.state.db)
        .await
        .expect("query commits");
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].repository_id, repository_id);
    let branches = forge_branch_links::Entity::find()
        .filter(forge_branch_links::Column::TaskId.eq(task))
        .all(&app.state.db)
        .await
        .expect("query branches");
    assert_eq!(branches.len(), 1);
    assert_eq!(branches[0].repository_id, repository_id);

    let forge = forge_of(&app, &fx, task).await;
    let expected = ["github", "https://github.com", REPO_OWNER, REPO_NAME];
    for list in ["pull_requests", "commits", "branches"] {
        assert_eq!(forge[list].as_array().map(Vec::len), Some(1), "{list}");
        assert_eq!(names(&forge[list][0]), expected, "{list}");
    }
    assert_eq!(names(&forge["repository"]), expected);
}

#[tokio::test]
async fn concurrent_first_events_create_one_repository_row() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let project_id = fx.tp.project_id;
    let fresh = repo_named("fresh");

    // 接続を先に 8 本開く。開いていないと、最初の 1 件が確定してから残りが繋がり、競合しない
    futures::future::join_all(
        (0..8).map(|_| app.state.db.execute_unprepared("SELECT pg_sleep(0.05)")),
    )
    .await
    .into_iter()
    .collect::<Result<Vec<_>, _>>()
    .expect("warm up the pool");

    // 行の無いリポジトリへ、番号の違う PR が同時に届く（PR ごとの advisory lock は互いを待たない）
    let applied = futures::future::join_all((1..=8).map(|number| {
        apply(
            &app,
            project_id,
            &fresh,
            number,
            snapshot("first", "2026-10-01T00:00:00Z"),
            None,
        )
    }))
    .await;
    assert_eq!(applied, [true; 8]);

    let rows = repositories(&app, project_id).await;
    let fresh_rows: Vec<_> = rows.iter().filter(|(_, name)| name == "fresh").collect();
    assert_eq!(fresh_rows.len(), 1, "{rows:?}");
    let stored = pull_requests(&app, project_id).await;
    assert_eq!(stored.len(), 8);
    assert!(
        stored
            .iter()
            .all(|row| row.repository_id == fresh_rows[0].0)
    );
}

#[tokio::test]
async fn pushes_naming_two_projects_in_opposite_order_do_not_deadlock() {
    use sea_orm::TransactionTrait;

    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let mut targets = Vec::new();
    for key in ["AAA", "BBB"] {
        let project = insert_project(&app, fx.tp.tenant_id, key).await;
        let status = insert_status(&app, project).await;
        insert_task(&app, project, status, fx.owner_id, 1).await;
        targets.push(project);
    }
    futures::future::join_all(
        (0..2).map(|_| app.state.db.execute_unprepared("SELECT pg_sleep(0.05)")),
    )
    .await
    .into_iter()
    .collect::<Result<Vec<_>, _>>()
    .expect("warm up the pool");

    // 行の無いリポジトリへ、2 つのプロジェクトを逆の順に指す push が同時に届く。競合は時機しだい
    // なので、リポジトリを替えて繰り返す（順を揃える前は、この回数のうちにデッドロックで落ちた）
    for round in 0..20 {
        let fresh = repo_named(&format!("round-{round}"));
        let push = |messages: [&'static str; 2]| {
            let fresh = fresh.clone();
            let db = app.state.db.clone();
            async move {
                let txn = db.begin().await?;
                service::forge::commits::apply_push(
                    &txn,
                    fx.tp.project_id,
                    &fresh,
                    &messages.map(commit),
                )
                .await?;
                txn.commit().await?;
                anyhow::Ok(())
            }
        };
        let (a, b) = tokio::join!(
            push(["fix: AAA-1", "fix: BBB-1"]),
            push(["fix: BBB-1", "fix: AAA-1"])
        );
        a.expect("push A");
        b.expect("push B");
    }
    for project in targets {
        assert_eq!(repositories(&app, project).await.len(), 20);
    }
}

#[tokio::test]
async fn a_commit_for_another_project_gets_a_repository_row_in_that_project() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    // 連携の無い 2 つ目のプロジェクト
    let other = insert_project(&app, fx.tp.tenant_id, "OTHR").await;
    let other_status = insert_status(&app, other).await;
    insert_task(&app, other, other_status, fx.owner_id, 1).await;

    service::forge::commits::apply_push(
        &app.state.db,
        fx.tp.project_id,
        &repo(),
        &[commit("fix: OTHR-1")],
    )
    .await
    .expect("apply push");

    let linked = repositories(&app, fx.tp.project_id).await;
    let target = repositories(&app, other).await;
    assert_eq!((linked.len(), target.len()), (1, 1));
    assert_ne!(linked[0].0, target[0].0, "プロジェクトごとに別の行");
    assert_eq!(target[0].1, REPO_NAME);
    let commits = forge_commits::Entity::find()
        .filter(forge_commits::Column::ProjectId.eq(other))
        .all(&app.state.db)
        .await
        .expect("query commits");
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].repository_id, target[0].0);
}

#[tokio::test]
async fn read_only_paths_do_not_create_repository_rows() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let project_id = fx.tp.project_id;
    let unknown = repo_named("unknown");
    let before = repositories(&app, project_id).await;

    service::forge::branches::apply_branch_deleted(&app.state.db, project_id, &unknown, "feat")
        .await
        .expect("branch deleted");
    service::forge::pull_request_commits::sync_pull_request_commits(
        &app.state.db,
        project_id,
        &unknown,
        1,
        None,
        |_| async {
            Err::<service::forge::pull_request_commits::PullRequestCommitsPage, _>(anyhow::anyhow!(
                "PR 行が無いので読みに行かない"
            ))
        },
    )
    .await
    .expect("sync commits");
    let effects = service::forge::merge_effects::apply_merge_effects(
        &app.state.db,
        project_id,
        &unknown,
        1,
        &snapshot("merged", "2026-10-01T00:00:00Z"),
        None,
    )
    .await
    .expect("merge effects");
    assert_eq!(effects, None);

    assert_eq!(repositories(&app, project_id).await, before);
}

#[tokio::test]
async fn switching_or_disconnecting_keeps_the_old_repository_and_its_pull_requests() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let project_id = fx.tp.project_id;
    let task = insert_task(&app, project_id, fx.status_id, fx.owner_id, 1).await;
    let title = format!("feat {}-1", fx.key);
    apply(
        &app,
        project_id,
        &repo(),
        7,
        snapshot(&title, "2026-10-01T00:00:00Z"),
        None,
    )
    .await;
    let old_repository_id = repositories(&app, project_id).await[0].0;

    // 連携先を acme/next に替える
    let row = integration::find_github_for_project(&app.state.db, project_id)
        .await
        .expect("query integration")
        .expect("integration");
    let written = integration::update_github(
        &app.state.db,
        row.id,
        project_id,
        row.installation_id,
        REPO_OWNER,
        "next",
        "enc".into(),
        chrono::Utc::now().into(),
    )
    .await
    .expect("update github");
    assert_eq!(written, 1);

    let after_switch = repositories(&app, project_id).await;
    assert_eq!(
        after_switch
            .iter()
            .map(|(_, name)| name.as_str())
            .collect::<Vec<_>>(),
        [REPO_NAME, "next"]
    );
    assert_eq!(after_switch[0].0, old_repository_id, "古い行は書き換えない");
    let forge = forge_of(&app, &fx, task).await;
    assert_eq!(forge["repository"]["repo_name"], "next");
    assert_eq!(forge["pull_requests"][0]["repo_name"], REPO_NAME);

    // 新しい連携先の同じ番号の PR は別の行になる
    apply(
        &app,
        project_id,
        &repo_named("next"),
        7,
        snapshot(&title, "2026-10-02T00:00:00Z"),
        None,
    )
    .await;
    let stored = pull_requests(&app, project_id).await;
    assert_eq!(stored.len(), 2);
    assert_eq!(
        stored
            .iter()
            .filter(|row| row.repository_id == old_repository_id)
            .count(),
        1
    );

    // 解除しても、リポジトリの行と PR の行は残る
    integration::delete(&app.state.db, row.id)
        .await
        .expect("disconnect");
    assert_eq!(repositories(&app, project_id).await, after_switch);
    let forge = forge_of(&app, &fx, task).await;
    assert!(forge["repository"].is_null());
    let listed: Vec<_> = forge["pull_requests"]
        .as_array()
        .expect("pull requests")
        .iter()
        .map(|row| row["repo_name"].as_str().expect("repo_name"))
        .collect();
    assert_eq!(listed.len(), 2);
    assert!(listed.contains(&REPO_NAME) && listed.contains(&"next"));
}

async fn connect_forgejo(
    app: &TestApp,
    project_id: Uuid,
    user_id: Uuid,
) -> forge_integrations::Model {
    integration::insert_forgejo(
        &app.state.db,
        project_id,
        FORGEJO_URL,
        "org",
        "app",
        42,
        9,
        "secret".into(),
        user_id,
    )
    .await
    .expect("insert forgejo")
}

#[tokio::test]
async fn reconnecting_the_same_repository_reuses_its_row() {
    let app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let app_repo = forgejo_repo("app");

    let first = connect_forgejo(&app, tp.project_id, owner.id).await;
    assert!(
        apply(
            &app,
            tp.project_id,
            &app_repo,
            1,
            snapshot("before", "2026-10-01T00:00:00Z"),
            Some(first.id),
        )
        .await
    );
    integration::delete(&app.state.db, first.id)
        .await
        .expect("disconnect");
    let second = connect_forgejo(&app, tp.project_id, owner.id).await;

    assert_ne!(second.id, first.id, "接続の世代は変わる");
    assert_eq!(second.repository_id, first.repository_id);
    // 前の世代のイベントは書かれず、今の世代のイベントは既存の PR 行を更新する
    assert!(
        !apply(
            &app,
            tp.project_id,
            &app_repo,
            1,
            snapshot("stale", "2026-10-02T00:00:00Z"),
            Some(first.id),
        )
        .await
    );
    assert!(
        apply(
            &app,
            tp.project_id,
            &app_repo,
            1,
            snapshot("after", "2026-10-03T00:00:00Z"),
            Some(second.id),
        )
        .await
    );
    let stored = pull_requests(&app, tp.project_id).await;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].title, "after");
    assert_eq!(stored[0].repository_id, first.repository_id);
    assert_eq!(repositories(&app, tp.project_id).await.len(), 1);

    app.cleanup_user(owner.id).await;
}

#[tokio::test]
async fn a_rename_moves_the_integration_to_a_new_row_and_keeps_the_old_one() {
    let app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let connected = connect_forgejo(&app, tp.project_id, owner.id).await;
    apply(
        &app,
        tp.project_id,
        &forgejo_repo("app"),
        1,
        snapshot("before", "2026-10-01T00:00:00Z"),
        Some(connected.id),
    )
    .await;
    let row = integration::find_forgejo_for_project(&app.state.db, tp.project_id)
        .await
        .expect("query integration")
        .expect("integration");

    integration::rename_forgejo(&app.state.db, &row, "org", "renamed")
        .await
        .expect("rename");

    let renamed = integration::find_forgejo_for_project(&app.state.db, tp.project_id)
        .await
        .expect("query integration")
        .expect("integration");
    assert_eq!(renamed.id, row.id, "接続の世代は変わらない");
    assert_eq!(
        (renamed.repo_owner.as_str(), renamed.repo_name.as_str()),
        ("org", "renamed")
    );
    let rows = repositories(&app, tp.project_id).await;
    assert_eq!(
        rows.iter()
            .map(|(_, name)| name.as_str())
            .collect::<Vec<_>>(),
        ["app", "renamed"]
    );
    assert_eq!(
        rows[0].0, connected.repository_id,
        "古い名前の行は書き換えない"
    );
    let stored = pull_requests(&app, tp.project_id).await;
    assert_eq!(stored.len(), 1);
    assert_eq!(
        stored[0].repository_id, rows[1].0,
        "旧い名前の PR の行は新しい名前の行へ移る"
    );

    app.cleanup_user(owner.id).await;
}

#[tokio::test]
async fn snippet_candidates_match_the_repository_name_case_insensitively() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let find = |owner: &'static str, name: &'static str| {
        service::github::snippets::find_integrations(&app.state.db, fx.owner_id, owner, name)
    };

    let found = find("ACME", "Backend").await.expect("find");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].0.project_id, fx.tp.project_id);
    assert_eq!(found[0].1, fx.tp.tenant_id);
    // 対照: 別のリポジトリ名・別の owner では引けない
    assert!(find("acme", "frontend").await.expect("find").is_empty());
    assert!(find("other", "backend").await.expect("find").is_empty());
}
