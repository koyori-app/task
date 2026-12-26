//! m20261225000000_legacy_enum_value_checks。以前から enum で読む 7 列に CHECK を足す。
mod support;

use migration::Migrator;
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, DatabaseConnection};
use support::{position, rows, scratch_db, steps_down_to};

const TARGET: &str = "m20261225000000_legacy_enum_value_checks";

const FINDING_STATES: &[&str] = &[
    "open",
    "fixing",
    "help_wanted",
    "fixed",
    "verified",
    "deferred",
    "rejected",
];

/// (表, 列, 値)
const EXPECTED: [(&str, &str, &[&str]); 7] = [
    ("drive_files", "storage_type", &["s3", "local"]),
    ("drive_folder_shares", "permission", &["viewer"]),
    ("review_finding_transitions", "from_state", FINDING_STATES),
    ("review_finding_transitions", "to_state", FINDING_STATES),
    (
        "review_findings",
        "severity",
        &["high", "medium", "low", "nit"],
    ),
    ("review_findings", "state", FINDING_STATES),
    (
        "tasks",
        "priority",
        &[
            "critical_fire",
            "critical",
            "high",
            "medium",
            "low",
            "trivial",
        ],
    ),
];

fn id(n: u32) -> String {
    format!("00000000-0000-0000-0000-{n:012}")
}

/// 7 本のうち、在る制約の数
async fn constraint_count(db: &DatabaseConnection) -> usize {
    let names = EXPECTED
        .iter()
        .map(|(table, column, _)| format!("'{table}_{column}_check'"))
        .collect::<Vec<_>>()
        .join(", ");
    rows(
        db,
        &format!("SELECT conname::text FROM pg_constraint WHERE conname IN ({names})"),
    )
    .await
    .len()
}

/// 対象の 7 列の値（変わっていないことの確認に使う）
async fn values(db: &DatabaseConnection) -> Vec<String> {
    rows(
        db,
        "SELECT 'priority ' || priority FROM tasks
         UNION ALL SELECT 'severity ' || severity || ' ' || state FROM review_findings
         UNION ALL SELECT 'from ' || COALESCE(from_state, 'NULL') || ' ' || to_state
           FROM review_finding_transitions
         UNION ALL SELECT 'storage ' || storage_type FROM drive_files
         UNION ALL SELECT 'permission ' || permission FROM drive_folder_shares
         ORDER BY 1",
    )
    .await
}

/// 対象の手前まで流した DB に、7 列の行を入れる。遷移は `from_state` が NULL の行を含む
async fn existing_db(label: &str) -> DatabaseConnection {
    let db = scratch_db(label).await;
    Migrator::up(&db, Some(position(TARGET)))
        .await
        .expect("up to before");
    db.execute_unprepared(&format!(
        "INSERT INTO users (id, username, email) VALUES ('{u}', 'u1', 'u1@example.com');
         INSERT INTO tenants (id, display_id, name) VALUES ('{t}', 't1', 't1');
         INSERT INTO projects (id, name, tenant_id, key) VALUES ('{p}', 'p', '{t}', 'KP');
         INSERT INTO project_statuses (id, project_id, name, color, \"position\", category)
           VALUES ('{s}', '{p}', 'todo', '#000000', 0, 'todo');
         INSERT INTO tasks (id, project_id, seq_id, title, status_id, created_by)
           VALUES ('{k}', '{p}', 1, 'a', '{s}', '{u}');
         INSERT INTO forge_repositories (id, project_id, host, host_url, owner, name)
           VALUES ('{r}', '{p}', 'github', 'https://github.com', 'org', 'app');
         INSERT INTO forge_pull_requests (id, project_id, repository_id, number, state)
           VALUES ('{pr}', '{p}', '{r}', 1, 'open');
         INSERT INTO reviews (id, project_id, pull_request_id, round, head_sha, reviewer_id)
           VALUES ('{re}', '{p}', '{pr}', 1, 'abc', '{u}');
         INSERT INTO review_findings (id, review_id, severity, title, body, state)
           VALUES ('{f}', '{re}', 'nit', 'x', 'y', 'help_wanted');
         INSERT INTO review_finding_transitions (id, finding_id, actor_id, from_state, to_state)
           VALUES ('{t1}', '{f}', '{u}', NULL, 'open'),
                  ('{t2}', '{f}', '{u}', 'open', 'help_wanted');
         INSERT INTO drive_folders (id, name, tenant_id, created_by)
           VALUES ('{d}', 'd', '{t}', '{u}');
         INSERT INTO drive_files (id, name, size, mime_type, storage_type, storage_key, tenant_id, uploader_id)
           VALUES ('{df}', 'f', 1, 'text/plain', 'local', 'k', '{t}', '{u}');
         INSERT INTO drive_folder_shares (id, folder_id, shared_with_user_id, permission, created_by)
           VALUES ('{ds}', '{d}', '{u}', 'viewer', '{u}')",
        u = id(1),
        t = id(101),
        p = id(201),
        s = id(301),
        k = id(401),
        r = id(501),
        pr = id(601),
        re = id(701),
        f = id(801),
        t1 = id(901),
        t2 = id(902),
        d = id(1001),
        df = id(1101),
        ds = id(1201),
    ))
    .await
    .expect("seed");
    db
}

#[tokio::test]
async fn adds_checks_without_touching_existing_rows() {
    let db = existing_db("legacy_checks_up").await;
    let before = values(&db).await;
    assert_eq!(constraint_count(&db).await, 0);
    Migrator::up(&db, None).await.expect("up");
    assert_eq!(constraint_count(&db).await, 7);
    assert_eq!(values(&db).await, before);
    assert!(
        before.contains(&"from NULL open".to_string()),
        "NULL の行を含む: {before:?}"
    );
}

#[tokio::test]
async fn stops_on_out_of_range_values_without_adding_any_check() {
    let db = existing_db("legacy_checks_stop").await;
    db.execute_unprepared("UPDATE tasks SET priority = 'urgent'")
        .await
        .expect("dirty row");

    let err = Migrator::up(&db, None).await.expect_err("out of range");
    assert!(err.to_string().contains("tasks.priority: urgent"), "{err}");
    assert_eq!(constraint_count(&db).await, 0, "止まるときは何も書かない");

    db.execute_unprepared("UPDATE tasks SET priority = 'high'")
        .await
        .expect("fix row");
    Migrator::up(&db, None).await.expect("up after fix");
    assert_eq!(constraint_count(&db).await, 7);
}

#[tokio::test]
async fn checks_accept_only_the_enum_values() {
    let db = existing_db("legacy_checks_reject").await;
    Migrator::up(&db, None).await.expect("up");

    for (table, column, allowed) in EXPECTED {
        let err = db
            .execute_unprepared(&format!("UPDATE {table} SET {column} = 'outside'"))
            .await
            .expect_err("outside the set");
        assert!(
            err.to_string().contains(&format!("{table}_{column}_check")),
            "{err}"
        );
        for value in allowed {
            db.execute_unprepared(&format!("UPDATE {table} SET {column} = '{value}'"))
                .await
                .unwrap_or_else(|e| panic!("{table}.{column} = {value}: {e}"));
        }
    }
}

#[tokio::test]
async fn fresh_database_gets_the_checks_and_down_drops_them() {
    let db = scratch_db("legacy_checks_fresh").await;
    Migrator::up(&db, None).await.expect("up");
    assert_eq!(constraint_count(&db).await, 7);

    Migrator::down(&db, Some(steps_down_to(TARGET)))
        .await
        .expect("down");
    assert_eq!(constraint_count(&db).await, 0);
}
