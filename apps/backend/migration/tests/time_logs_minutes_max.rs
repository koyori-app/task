//! m20261225020000_time_logs_minutes_max。`time_logs.logged_minutes` の CHECK に 1440 分の上限を足す。
mod support;

use migration::Migrator;
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, DatabaseConnection};
use support::{position, rows, scratch_db, steps_down_to};

const TARGET: &str = "m20261225020000_time_logs_minutes_max";

fn id(n: u32) -> String {
    format!("00000000-0000-0000-0000-{n:012}")
}

/// `time_logs_logged_minutes_check` の定義
async fn check_def(db: &DatabaseConnection) -> String {
    rows(
        db,
        "SELECT pg_get_constraintdef(oid) FROM pg_constraint
          WHERE conname = 'time_logs_logged_minutes_check'",
    )
    .await
    .remove(0)
}

async fn minutes(db: &DatabaseConnection) -> Vec<String> {
    rows(db, "SELECT logged_minutes::text FROM time_logs ORDER BY id").await
}

async fn insert_log(db: &DatabaseConnection, n: u32, minutes: i32) -> Result<(), DbErr> {
    db.execute_unprepared(&format!(
        "INSERT INTO time_logs (id, task_id, user_id, logged_minutes, logged_at)
           VALUES ('{l}', '{k}', '{u}', {minutes}, '2026-12-25')",
        l = id(1000 + n),
        k = id(401),
        u = id(1),
    ))
    .await
    .map(|_| ())
}

/// 対象の手前まで流した DB に、1440 分ちょうどの行を入れる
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
           VALUES ('{k}', '{p}', 1, 'a', '{s}', '{u}')",
        u = id(1),
        t = id(101),
        p = id(201),
        s = id(301),
        k = id(401),
    ))
    .await
    .expect("seed");
    insert_log(&db, 1, 1440).await.expect("1440 minutes");
    db
}

#[tokio::test]
async fn keeps_rows_at_the_limit() {
    let db = existing_db("time_logs_max_up").await;
    Migrator::up(&db, None).await.expect("up");
    assert!(check_def(&db).await.contains("<= 1440"));
    assert_eq!(minutes(&db).await, ["1440"]);
}

#[tokio::test]
async fn stops_on_rows_over_the_limit_without_changing_anything() {
    let db = existing_db("time_logs_max_stop").await;
    insert_log(&db, 2, 1441)
        .await
        .expect("1441 before the check");
    let before = check_def(&db).await;

    let err = Migrator::up(&db, None).await.expect_err("over the limit");
    let msg = err.to_string();
    assert!(msg.contains("1 件、最大 1441 分"), "{msg}");
    assert!(msg.contains(&id(1002)), "{msg}");
    assert_eq!(check_def(&db).await, before, "止まるときは何も書かない");
    assert_eq!(minutes(&db).await, ["1440", "1441"]);

    db.execute_unprepared("UPDATE time_logs SET logged_minutes = 1440 WHERE logged_minutes > 1440")
        .await
        .expect("fix row");
    Migrator::up(&db, None).await.expect("up after fix");
    assert!(check_def(&db).await.contains("<= 1440"));
}

#[tokio::test]
async fn check_rejects_over_the_limit_and_down_drops_the_limit() {
    let db = existing_db("time_logs_max_check").await;
    Migrator::up(&db, None).await.expect("up");

    let err = insert_log(&db, 2, 1441).await.expect_err("1441 after up");
    assert!(
        err.to_string().contains("time_logs_logged_minutes_check"),
        "{err}"
    );
    insert_log(&db, 3, 0).await.expect_err("0 stays rejected");

    Migrator::down(&db, Some(steps_down_to(TARGET)))
        .await
        .expect("down");
    insert_log(&db, 2, 1441).await.expect("1441 after down");
    insert_log(&db, 3, 0)
        .await
        .expect_err("0 stays rejected after down");
}
