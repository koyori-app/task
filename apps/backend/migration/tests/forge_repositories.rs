//! m20261210140000_forge_repositories。リポジトリの 4 列を `forge_repositories` に寄せ、4 表は FK で指す。
mod support;

use migration::Migrator;
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, DatabaseConnection};
use support::{after, position, rows, scratch_db};

const CHILDREN: [&str; 4] = [
    "forge_branch_links",
    "forge_commits",
    "forge_integrations",
    "forge_pull_requests",
];
const UNIQUES: &str = "SELECT pg_get_constraintdef(oid) FROM pg_constraint
    WHERE conname IN ('uq_forge_branch_links_task_branch', 'uq_forge_commits_repo_sha',
                      'uq_forge_pull_requests_repo_number') ORDER BY conname";
const NEW_UNIQUES: [&str; 3] = [
    "UNIQUE (task_id, repository_id, branch)",
    "UNIQUE (repository_id, sha)",
    "UNIQUE (repository_id, number)",
];
const OLD_UNIQUES: [&str; 3] = [
    "UNIQUE (task_id, host, host_url, repo_owner, repo_name, branch)",
    "UNIQUE (project_id, host, host_url, repo_owner, repo_name, sha)",
    "UNIQUE (project_id, host, host_url, repo_owner, repo_name, number)",
];
const GITHUB: &str = "'github', 'https://github.com'";
const FORGEJO: &str = "'forgejo', 'https://code.example'";

fn id(n: u32) -> String {
    format!("00000000-0000-0000-0000-{n:012}")
}

async fn columns(db: &DatabaseConnection, table: &str) -> Vec<String> {
    rows(
        db,
        &format!(
            "SELECT column_name::text FROM information_schema.columns
              WHERE table_schema = 'public' AND table_name = '{table}' ORDER BY 1"
        ),
    )
    .await
}

/// 4 表の全行の `表|id|project_id|host|host_url|owner|name`。`up` の前は行の列から読む
async fn snapshot_before(db: &DatabaseConnection) -> Vec<String> {
    let mut all = Vec::new();
    for table in CHILDREN {
        all.extend(
            rows(
                db,
                &format!(
                    "SELECT concat_ws('|', '{table}', id, project_id, host, host_url, repo_owner, repo_name)
                       FROM {table} ORDER BY id"
                ),
            )
            .await,
        );
    }
    all
}

/// `up` の後は `repository_id` を辿って読む。リポジトリの行の `project_id` が行と違えば、その行は出ない
async fn snapshot_after(db: &DatabaseConnection) -> Vec<String> {
    let mut all = Vec::new();
    for table in CHILDREN {
        all.extend(
            rows(
                db,
                &format!(
                    "SELECT concat_ws('|', '{table}', t.id, t.project_id, r.host, r.host_url, r.owner, r.name)
                       FROM {table} t
                       JOIN forge_repositories r ON r.id = t.repository_id AND r.project_id = t.project_id
                      ORDER BY t.id"
                ),
            )
            .await,
        );
    }
    all
}

async fn count(db: &DatabaseConnection, from: &str) -> String {
    rows(db, &format!("SELECT count(*)::text FROM {from}"))
        .await
        .remove(0)
}

async fn pull_request(
    db: &DatabaseConnection,
    n: u32,
    project: u32,
    repo: &str,
    number: i32,
) -> Result<(), DbErr> {
    db.execute_unprepared(&format!(
        "INSERT INTO forge_pull_requests (id, project_id, host, host_url, repo_owner, repo_name, number)
         VALUES ('{}', '{}', {repo}, {number})",
        id(n),
        id(project),
    ))
    .await
    .map(|_| ())
}

/// 対象の手前まで流した DB（既存の DB の形）に 4 表の行を入れる。`up` の前の控えも返す
async fn existing_db(label: &str) -> (DatabaseConnection, Vec<String>) {
    let db = scratch_db(label).await;
    Migrator::up(&db, Some(position("m20261210140000_forge_repositories")))
        .await
        .expect("up to 699");
    assert!(columns(&db, "forge_repositories").await.is_empty());
    let (a, b, c, user, task) = (id(301), id(302), id(303), id(1), id(501));
    db.execute_unprepared(&format!(
        "INSERT INTO users (id, username, email) VALUES ('{user}', 'u1', 'u1@example.com');
         INSERT INTO tenants (id, display_id, name, owner_id) VALUES ('{t}', 't1', 't1', '{user}');
         INSERT INTO projects (id, name, tenant_id, key) VALUES
           ('{a}', 'a', '{t}', 'KA'), ('{b}', 'b', '{t}', 'KB'), ('{c}', 'c', '{t}', 'KC');
         INSERT INTO project_statuses (id, project_id, name, color, position)
           VALUES ('{status}', '{a}', 'open', '#000000', 0);
         INSERT INTO tasks (id, project_id, seq_id, title, status_id, created_by)
           VALUES ('{task}', '{a}', 1, 'task', '{status}', '{user}');

         INSERT INTO forge_integrations (id, project_id, host, host_url, repo_owner, repo_name,
                                         created_by, installation_id, access_token_enc, token_expires_at)
           VALUES ('{i1}', '{a}', {GITHUB}, 'org', 'app', '{user}', 7, 'enc', now()),
                  ('{i3}', '{c}', {GITHUB}, 'org', 'empty', '{user}', 7, 'enc', now());
         INSERT INTO forge_integrations (id, project_id, host, host_url, repo_owner, repo_name,
                                         created_by, repo_id, webhook_id, webhook_secret_enc)
           VALUES ('{i2}', '{b}', {FORGEJO}, 'org', 'app', '{user}', 42, 9, 'secret');

         INSERT INTO forge_commits (id, project_id, host, host_url, repo_owner, repo_name, sha,
                                    message, author_name, committed_at, html_url)
           VALUES ('{c1}', '{a}', {GITHUB}, 'org', 'app', 'a1', 'm', 'n', now(), ''),
                  -- 連携先でないリポジトリ（B と同じ Forgejo の org/app）のコミット
                  ('{c2}', '{c}', {FORGEJO}, 'org', 'app', 'c1', 'm', 'n', now(), '');
         INSERT INTO forge_branch_links (id, project_id, task_id, host, host_url, repo_owner,
                                         repo_name, branch, html_url)
           VALUES ('{b1}', '{a}', '{task}', {GITHUB}, 'org', 'app', 'feat', ''),
                  -- owner の大文字と小文字だけが違う行は、別のリポジトリのまま
                  ('{b2}', '{a}', '{task}', {GITHUB}, 'Org', 'app', 'feat', '');",
        t = id(101),
        status = id(401),
        i1 = id(601),
        i2 = id(602),
        i3 = id(603),
        c1 = id(701),
        c2 = id(702),
        b1 = id(801),
        b2 = id(802),
    ))
    .await
    .expect("seed");
    let app = format!("{GITHUB}, 'org', 'app'");
    // 古い連携先（org/old）の PR は、番号が org/app の PR と同じ
    for (n, project, repo, number) in [
        (901, 301, app.as_str(), 1),
        (902, 301, app.as_str(), 2),
        (903, 301, &format!("{GITHUB}, 'org', 'old'"), 1),
        (904, 302, &format!("{FORGEJO}, 'org', 'app'"), 1),
    ] {
        pull_request(&db, n, project, repo, number)
            .await
            .expect("pull request");
    }
    let before = snapshot_before(&db).await;
    assert_eq!(before.len(), 11);
    (db, before)
}

async fn assert_migrated(db: &DatabaseConnection, before: &[String]) {
    assert_eq!(snapshot_after(db).await, before);
    // A に org/app・org/old・Org/app、B に 1 行、C に org/empty と Forgejo の org/app
    assert_eq!(
        rows(
            db,
            "SELECT count(*)::text FROM forge_repositories GROUP BY project_id ORDER BY project_id",
        )
        .await,
        ["3", "1", "2"]
    );
    assert_eq!(rows(db, UNIQUES).await, NEW_UNIQUES);
}

#[tokio::test]
async fn fresh_database_gets_the_new_shape() {
    let db = scratch_db("forge_repo_fresh").await;
    Migrator::up(&db, None).await.expect("up");

    assert_eq!(
        columns(&db, "forge_repositories").await,
        [
            "created_at",
            "host",
            "host_url",
            "id",
            "name",
            "owner",
            "project_id"
        ]
    );
    assert_eq!(rows(&db, UNIQUES).await, NEW_UNIQUES);
    for table in ["forge_pull_requests", "forge_commits", "forge_branch_links"] {
        let columns = columns(&db, table).await;
        assert!(columns.contains(&"repository_id".to_owned()), "{table}");
        for gone in ["host", "host_url", "repo_owner", "repo_name"] {
            assert!(!columns.contains(&gone.to_owned()), "{table}.{gone}");
        }
    }
    let integrations = columns(&db, "forge_integrations").await;
    assert!(integrations.contains(&"repository_id".to_owned()));
    assert!(integrations.contains(&"host".to_owned()));
    assert!(integrations.contains(&"host_url".to_owned()));
    assert!(!integrations.contains(&"repo_owner".to_owned()));
    assert_eq!(
        rows(
            &db,
            "SELECT indexname::text FROM pg_indexes WHERE indexname LIKE 'idx_forge_%repo%' ORDER BY 1",
        )
        .await,
        [
            "idx_forge_integrations_repo_id",
            "idx_forge_integrations_repository",
            "idx_forge_repositories_repo",
        ]
    );
}

#[tokio::test]
async fn existing_rows_keep_their_repository() {
    let (db, before) = existing_db("forge_repo_rows").await;

    Migrator::up(&db, None).await.expect("up");

    assert_migrated(&db, &before).await;
}

#[tokio::test]
async fn constraints_refuse_duplicates_and_dangling_rows_only() {
    let (db, _) = existing_db("forge_repo_constraints").await;
    Migrator::up(&db, None).await.expect("up");
    let refused = |result: Result<_, DbErr>, constraint: &str| {
        let err = result.map(|_| ()).expect_err(constraint);
        assert!(err.to_string().contains(constraint), "{err}");
    };
    let pull_request = |n: u32, repository: String| {
        format!(
            "INSERT INTO forge_pull_requests (id, project_id, repository_id, number)
             VALUES ('{}', '{}', {repository}, 1)",
            id(n),
            id(301),
        )
    };
    let repository_of =
        |name: &str| format!("(SELECT id FROM forge_repositories WHERE name = '{name}')");
    let repository = |n: u32, project: u32| {
        format!(
            "INSERT INTO forge_repositories (id, project_id, host, host_url, owner, name)
             VALUES ('{}', '{}', {GITHUB}, 'org', 'next')",
            id(n),
            id(project),
        )
    };

    db.execute_unprepared(&repository(1001, 301))
        .await
        .expect("new repository");
    refused(
        db.execute_unprepared(&repository(1002, 301)).await,
        "uq_forge_repositories_project_repo",
    );
    // 対照: 別のプロジェクトの同じ 4 つの値は入る
    db.execute_unprepared(&repository(1003, 302))
        .await
        .expect("other project");

    refused(
        db.execute_unprepared(&pull_request(911, repository_of("old")))
            .await,
        "uq_forge_pull_requests_repo_number",
    );
    // 対照: 別のリポジトリの同じ番号は入る
    db.execute_unprepared(&pull_request(912, format!("'{}'", id(1001))))
        .await
        .expect("same number in another repository");
    refused(
        db.execute_unprepared(&pull_request(913, format!("'{}'", id(9999))))
            .await,
        "forge_pull_requests_repository_id_fkey",
    );
}

#[tokio::test]
async fn deleting_a_project_removes_its_repositories_and_rows() {
    let (db, _) = existing_db("forge_repo_cascade").await;
    Migrator::up(&db, None).await.expect("up");

    db.execute_unprepared(&format!("DELETE FROM projects WHERE id = '{}'", id(301)))
        .await
        .expect("delete project A");

    assert_eq!(count(&db, "forge_repositories").await, "3");
    assert_eq!(count(&db, "forge_pull_requests").await, "1");
    assert_eq!(count(&db, "forge_commits").await, "1");
    assert_eq!(count(&db, "forge_branch_links").await, "0");
    assert_eq!(count(&db, "forge_integrations").await, "2");
    // 残った行は、残ったリポジトリの行を指している
    assert_eq!(snapshot_after(&db).await.len(), 4);
}

#[tokio::test]
async fn down_restores_the_columns_and_up_migrates_again() {
    let (db, before) = existing_db("forge_repo_round_trip").await;
    Migrator::up(&db, None).await.expect("up");

    // 後ろの増分（reviews の FK・オーナーの所属行・ステータスの区分・種別の CHECK・is_personal の削除）と合わせて 6 本戻す
    Migrator::down(&db, Some(after("m20261210140000_forge_repositories")))
        .await
        .expect("down");

    assert!(columns(&db, "forge_repositories").await.is_empty());
    assert_eq!(snapshot_before(&db).await, before);
    assert_eq!(rows(&db, UNIQUES).await, OLD_UNIQUES);
    assert_eq!(
        rows(
            &db,
            "SELECT indexname::text FROM pg_indexes WHERE indexname LIKE 'idx_forge_%repo%' ORDER BY 1",
        )
        .await,
        ["idx_forge_integrations_repo", "idx_forge_integrations_repo_id"]
    );
    for table in CHILDREN {
        assert!(
            !columns(&db, table)
                .await
                .contains(&"repository_id".to_owned()),
            "{table}"
        );
    }

    Migrator::up(&db, None).await.expect("up again");
    assert_migrated(&db, &before).await;
}
