//! m20261225050000_auto_progress_on_done。設定と進捗の退避先を足し、今ある行は変えない。
mod support;

use migration::Migrator;
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, DatabaseConnection};
use support::{position, rows, scratch_db, steps_down_to};

const TARGET: &str = "m20261225050000_auto_progress_on_done";
const COLUMNS: &str = "SELECT table_name || '.' || column_name || ' ' || data_type || ' '
         || is_nullable || ' ' || coalesce(column_default, '-')
     FROM information_schema.columns
     WHERE column_name IN ('auto_progress_on_done', 'progress_before_done') ORDER BY 1";
const TASKS: &str = "SELECT progress_pct || ' ' || coalesce(progress_before_done::text, '-')
     FROM tasks ORDER BY seq_id";

/// 対象の手前まで流した DB に、完了・未完了のタスクを 1 件ずつ置く
async fn existing_db(label: &str) -> DatabaseConnection {
    let db = scratch_db(label).await;
    Migrator::up(&db, Some(position(TARGET)))
        .await
        .expect("up to before");
    db.execute_unprepared(
        "INSERT INTO users (id, username, email)
             VALUES ('00000000-0000-0000-0000-000000000001', 'u1', 'u1@example.com');
         INSERT INTO tenants (id, display_id, name)
             VALUES ('00000000-0000-0000-0000-000000000002', 't1', 't1');
         INSERT INTO projects (id, name, description, tenant_id, key)
             VALUES ('00000000-0000-0000-0000-000000000003', 'p', '',
                     '00000000-0000-0000-0000-000000000002', 'P1');
         INSERT INTO project_statuses (id, project_id, name, color, position, category)
             VALUES ('00000000-0000-0000-0000-000000000004',
                     '00000000-0000-0000-0000-000000000003', 'Todo', '#000000', 0, 'todo'),
                    ('00000000-0000-0000-0000-000000000005',
                     '00000000-0000-0000-0000-000000000003', 'Done', '#000000', 1, 'done');
         INSERT INTO tasks (id, project_id, seq_id, title, status_id, priority, progress_pct,
                            created_by, completed_at)
             VALUES ('00000000-0000-0000-0000-000000000006',
                     '00000000-0000-0000-0000-000000000003', 1, 'open',
                     '00000000-0000-0000-0000-000000000004', 'medium', 37,
                     '00000000-0000-0000-0000-000000000001', NULL),
                    ('00000000-0000-0000-0000-000000000007',
                     '00000000-0000-0000-0000-000000000003', 2, 'done',
                     '00000000-0000-0000-0000-000000000005', 'medium', 60,
                     '00000000-0000-0000-0000-000000000001', now());",
    )
    .await
    .expect("seed");
    db
}

#[tokio::test]
async fn existing_rows_keep_their_progress_and_the_setting_starts_off() {
    let db = existing_db("auto_progress_existing").await;
    Migrator::up(&db, None).await.expect("up");
    assert_eq!(
        rows(&db, COLUMNS).await,
        [
            "projects.auto_progress_on_done boolean NO false",
            "tasks.progress_before_done smallint YES -",
        ]
    );
    assert_eq!(rows(&db, TASKS).await, ["37 -", "60 -"]);
    assert_eq!(
        rows(&db, "SELECT auto_progress_on_done::text FROM projects").await,
        ["false"]
    );
}

#[tokio::test]
async fn saved_progress_is_limited_to_0_through_100() {
    let db = existing_db("auto_progress_check").await;
    Migrator::up(&db, None).await.expect("up");
    for (value, ok) in [(-1, false), (0, true), (100, true), (101, false)] {
        let result = db
            .execute_unprepared(&format!("UPDATE tasks SET progress_before_done = {value}"))
            .await;
        assert_eq!(result.is_ok(), ok, "{value}");
    }
}

#[tokio::test]
async fn down_drops_the_columns_and_up_runs_again() {
    let db = existing_db("auto_progress_down").await;
    Migrator::up(&db, None).await.expect("up");
    db.execute_unprepared("UPDATE tasks SET progress_before_done = progress_pct")
        .await
        .expect("save");
    Migrator::down(&db, Some(steps_down_to(TARGET)))
        .await
        .expect("down");
    assert!(rows(&db, COLUMNS).await.is_empty());
    Migrator::up(&db, None).await.expect("up again");
    assert_eq!(rows(&db, TASKS).await, ["37 -", "60 -"]);
}
