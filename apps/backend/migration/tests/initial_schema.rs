//! m20261210120000_initial_schema。空の DB に畳んだ後のスキーマを作る。
mod support;

use migration::Migrator;
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::Database;
use support::{rows, scratch_db, scratch_url, steps_down_to, table_count};

#[tokio::test]
async fn up_creates_the_whole_schema_and_is_idempotent() {
    let db = scratch_db("initial_up").await;
    Migrator::up(&db, None).await.expect("up");

    // 業務の表 66（初期スキーマの 62 + forge_repositories + retired_storage_keys + personal_token_projects + drive_file_collab_requests）+ seaql_migrations
    assert_eq!(table_count(&db).await, "67");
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
    assert_eq!(table_count(&db).await, "67");
    assert_eq!(rows(&db, settings).await, ["1"]);
}

#[tokio::test]
async fn up_leaves_audit_logs_append_only_for_app_role() {
    let db = scratch_db("initial_acl").await;
    // 所有者が既定の権限で新しい表を app_role に配る環境（既定の権限は DB ごと、ロールは server ごと）
    db.execute_unprepared(
        "DO $$ BEGIN
             IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'app_role') THEN
                 CREATE ROLE app_role;
             END IF;
         END $$;
         ALTER DEFAULT PRIVILEGES GRANT ALL ON TABLES TO app_role",
    )
    .await
    .expect("provision app_role");

    Migrator::up(&db, None).await.expect("up");

    let granted = rows(
        &db,
        "SELECT string_agg(has_table_privilege('app_role', 'audit_logs', p)::text, ',')
           FROM unnest(ARRAY['SELECT', 'INSERT', 'UPDATE', 'DELETE']) AS p",
    )
    .await;
    assert_eq!(granted, ["true,true,false,false"]);
    // 対照: ほかの表の権限は削らない
    let tasks = "SELECT has_table_privilege('app_role', 'tasks', 'UPDATE')::text";
    assert_eq!(rows(&db, tasks).await, ["true"]);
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

    // 後ろの増分の down は別のトランザクションで確定するので、その索引と forge_repositories だけが消える
    let err = Migrator::down(&db, Some(steps_down_to("m20261210120000_initial_schema")))
        .await
        .expect_err("down");
    assert!(err.to_string().contains("fresh"), "{err}");
    assert_eq!(table_count(&db).await, "63");
}
