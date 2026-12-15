//! m20261210180000_enum_value_checks。種別の 9 列に CHECK を足す。
mod support;

use migration::Migrator;
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, DatabaseConnection};
use support::{position, rows, scratch_db, steps_down_to};

/// 足す 9 本の制約（名前順）
const CONSTRAINTS: &str = "SELECT conname || ' ' || pg_get_constraintdef(oid) FROM pg_constraint
     WHERE conname IN ('forge_pull_requests_state_check', 'forge_pull_request_links_source_check',
                       'forge_pull_request_roles_role_check', 'task_attachments_source_check',
                       'oauth_tokens_kind_check', 'project_task_views_view_type_check',
                       'github_issue_links_github_state_check', 'reactions_target_type_check',
                       'audit_logs_actor_type_check')
     ORDER BY 1";

/// 制約の名前と値（`pg_get_constraintdef` の値の並び）
const EXPECTED: [(&str, &str, &[&str]); 9] = [
    (
        "audit_logs_actor_type_check",
        "actor_type",
        &["user", "system"],
    ),
    (
        "forge_pull_request_links_source_check",
        "source",
        &["title", "body", "branch", "manual"],
    ),
    (
        "forge_pull_request_roles_role_check",
        "role",
        &["implementation", "mention"],
    ),
    (
        "forge_pull_requests_state_check",
        "state",
        &["open", "closed", "merged", "unknown"],
    ),
    (
        "github_issue_links_github_state_check",
        "github_state",
        &["open", "closed", "unknown"],
    ),
    ("oauth_tokens_kind_check", "kind", &["access", "refresh"]),
    (
        "project_task_views_view_type_check",
        "view_type",
        &["board", "list", "table"],
    ),
    (
        "reactions_target_type_check",
        "target_type",
        &["task", "comment"],
    ),
    (
        "task_attachments_source_check",
        "source",
        &["manual", "body"],
    ),
];

fn id(n: u32) -> String {
    format!("00000000-0000-0000-0000-{n:012}")
}

/// 9 本の制約が在り、どれも列を決めた値に縛っている
async fn assert_constraints(db: &DatabaseConnection) {
    let defs = rows(db, CONSTRAINTS).await;
    assert_eq!(defs.len(), 9, "{defs:?}");
    for ((name, column, values), def) in EXPECTED.iter().zip(&defs) {
        assert!(def.starts_with(&format!("{name} CHECK")), "{def}");
        assert!(def.contains(column), "{def}");
        for value in *values {
            assert!(def.contains(&format!("'{value}'")), "{def}");
        }
    }
}

/// 対象の手前（703）まで流した DB に、PR・リアクション・監査ログを 1 行ずつ入れる
async fn existing_db(label: &str) -> DatabaseConnection {
    let db = scratch_db(label).await;
    Migrator::up(&db, Some(position("m20261210180000_enum_value_checks")))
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
         INSERT INTO reactions (id, task_id, target_type, target_id, user_id, emoji, created_at)
           VALUES ('{re}', '{k}', 'task', '{k}', '{u}', '+1', now());
         INSERT INTO audit_logs (id, actor_type, action, resource_type, resource_id)
           VALUES ('{a}', 'user', 'x', 'y', 'z')",
        u = id(1),
        t = id(101),
        p = id(201),
        s = id(301),
        k = id(401),
        r = id(501),
        pr = id(601),
        re = id(701),
        a = id(801),
    ))
    .await
    .expect("seed");
    db
}

#[tokio::test]
async fn stops_on_out_of_range_values_then_runs_after_the_fix() {
    let db = existing_db("enum_checks_stop").await;
    db.execute_unprepared(
        "UPDATE forge_pull_requests SET state = 'draft';
         UPDATE reactions SET target_type = 'file'",
    )
    .await
    .expect("dirty rows");

    let err = Migrator::up(&db, None).await.expect_err("out of range");
    let message = err.to_string();
    for needle in [
        "forge_pull_requests.state",
        "draft",
        "reactions.target_type",
        "file",
    ] {
        assert!(message.contains(needle), "{message}");
    }
    assert!(
        rows(&db, CONSTRAINTS).await.is_empty(),
        "止まるときは何も書かない"
    );

    db.execute_unprepared(
        "UPDATE forge_pull_requests SET state = 'unknown';
         UPDATE reactions SET target_type = 'task'",
    )
    .await
    .expect("fix rows");
    Migrator::up(&db, None).await.expect("up after fix");
    assert_constraints(&db).await;
}

#[tokio::test]
async fn constraints_reject_values_outside_the_set() {
    let db = existing_db("enum_checks_reject").await;
    Migrator::up(&db, None).await.expect("up");

    for (sql, table) in [
        (
            "UPDATE forge_pull_requests SET state = 'draft'",
            "forge_pull_requests",
        ),
        ("UPDATE reactions SET target_type = 'file'", "reactions"),
        ("UPDATE audit_logs SET actor_type = 'bot'", "audit_logs"),
    ] {
        let err = db.execute_unprepared(sql).await.expect_err(sql);
        assert!(err.to_string().contains(&format!("{table}_")), "{err}");
    }
    // 対照: 値の中は通る
    db.execute_unprepared(
        "UPDATE forge_pull_requests SET state = 'merged';
         UPDATE reactions SET target_type = 'comment';
         UPDATE audit_logs SET actor_type = 'system'",
    )
    .await
    .expect("values in range");
}

#[tokio::test]
async fn fresh_database_gets_the_same_constraints() {
    let db = scratch_db("enum_checks_fresh").await;
    Migrator::up(&db, None).await.expect("up");
    assert_constraints(&db).await;
}

#[tokio::test]
async fn down_drops_the_constraints() {
    let db = existing_db("enum_checks_down").await;
    Migrator::up(&db, None).await.expect("up");
    Migrator::down(
        &db,
        Some(steps_down_to("m20261210180000_enum_value_checks")),
    )
    .await
    .expect("down");

    assert!(rows(&db, CONSTRAINTS).await.is_empty());
    db.execute_unprepared("UPDATE forge_pull_requests SET state = 'draft'")
        .await
        .expect("no constraint after down");
}
