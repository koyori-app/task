//! m20261210120000_initial_schema。空の DB に畳んだ後のスキーマを作る。
mod support;

use migration::Migrator;
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::Database;
use support::{rows, scratch_db, scratch_url, table_count};

#[tokio::test]
async fn up_creates_the_whole_schema_and_is_idempotent() {
    let db = scratch_db("initial_up").await;
    Migrator::up(&db, None).await.expect("up");

    // 業務の表 62 + seaql_migrations
    assert_eq!(table_count(&db).await, "63");
    let indexes = rows(
        &db,
        "SELECT indexname::text FROM pg_indexes WHERE schemaname = 'public'
          AND indexname IN ('idx_tasks_search_vector', 'idx_tasks_title_trgm') ORDER BY 1",
    )
    .await;
    assert_eq!(indexes, ["idx_tasks_search_vector", "idx_tasks_title_trgm"]);
    let settings = "SELECT count(*)::text FROM system_settings";
    assert_eq!(rows(&db, settings).await, ["1"]);

    Migrator::up(&db, None).await.expect("second up");
    assert_eq!(table_count(&db).await, "63");
    assert_eq!(rows(&db, settings).await, ["1"]);
}

#[tokio::test]
async fn up_refuses_a_database_whose_lc_ctype_is_c() {
    let url = scratch_url("initial_c", "TEMPLATE template0 LOCALE 'C'").await;
    let db = Database::connect(url).await.expect("connect");

    let err = Migrator::up(&db, None).await.expect_err("lc_ctype C");
    assert!(err.to_string().contains("lc_ctype"), "{err}");
}

#[tokio::test]
async fn down_refuses_to_drop_the_schema() {
    let db = scratch_db("initial_down").await;
    Migrator::up(&db, None).await.expect("up");

    let err = Migrator::down(&db, Some(1)).await.expect_err("down");
    assert!(err.to_string().contains("fresh"), "{err}");
    assert_eq!(table_count(&db).await, "63");
}
