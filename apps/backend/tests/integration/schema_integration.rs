//! 統合テストの DB はマイグレーションだけで作る（TASK-697）。
use crate::common::TestApp;
use migration::MigratorTrait;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};

#[tokio::test]
async fn the_test_database_is_built_by_migrations() {
    let app = TestApp::new().await;
    let row = app
        .state
        .db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT
                (SELECT count(*) FROM seaql_migrations) AS applied,
                EXISTS (
                    SELECT 1 FROM pg_indexes WHERE indexname = 'idx_sprints_active_per_project'
                ) AS active_sprint_index",
        ))
        .await
        .expect("query schema")
        .expect("schema row");
    let applied: i64 = row.try_get("", "applied").expect("applied");
    assert_eq!(applied as usize, migration::Migrator::migrations().len());
    // sync() が落としていた部分 UNIQUE も残る
    let index: bool = row
        .try_get("", "active_sprint_index")
        .expect("active_sprint_index");
    assert!(index);
}
