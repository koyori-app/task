//! m20261210000000_schema_without_sync（TASK-697）。697 より前の版の既存の DB（`up` の後に
//! `run-migration.sh` が索引を落とし、`sync()` が `labels` の一意を別名で作り直したもの）に `up` を
//! 流すと、まっさらな DB と同じスキーマになる。
use migration::Migrator;
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, Database, DatabaseConnection, Statement};

const TARGET: &str = "m20261210000000_schema_without_sync";

const USER: &str = "00000000-0000-0000-0000-0000000000e1";
const CROWDED: &str = "00000000-0000-0000-0000-0000000000a1";
const SINGLE: &str = "00000000-0000-0000-0000-0000000000a2";

/// `sync()` と `run-migration.sh` が既存の DB に残した形
const LEGACY: &str = r#"DROP INDEX labels_project_name_unique;
DROP INDEX idx_sprints_active_per_project;
CREATE UNIQUE INDEX "idx-labels-labels_project_name_unique" ON labels(name, project_id);"#;

fn before_target() -> u32 {
    Migrator::migrations()
        .iter()
        .position(|migration| migration.name() == TARGET)
        .expect("schema_without_sync の migration が Migrator に載っている") as u32
}

async fn fresh_db(prefix: &str) -> (DatabaseConnection, DatabaseConnection, String) {
    let base = std::env::var("TEST_DATABASE_URL")
        .expect("TEST_DATABASE_URL を置いて撃つ（使い捨ての DB をその server に作る）");
    let admin = Database::connect(&base).await.expect("connect admin");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!("{prefix}_{nanos}");
    admin
        .execute_unprepared(&format!("CREATE DATABASE {name}"))
        .await
        .expect("create db");
    let server = base.split('?').next().unwrap();
    let url = format!("{}/{name}", server.rsplit_once('/').unwrap().0);
    let db = Database::connect(&url).await.expect("connect");
    (admin, db, name)
}

async fn drop_db(admin: DatabaseConnection, db: DatabaseConnection, name: String) {
    db.close().await.expect("close");
    admin
        .execute_unprepared(&format!("DROP DATABASE {name}"))
        .await
        .expect("drop db");
}

async fn rows(db: &DatabaseConnection, sql: &str) -> Vec<String> {
    db.query_all_raw(Statement::from_string(db.get_database_backend(), sql))
        .await
        .expect("query")
        .into_iter()
        .map(|row| row.try_get::<String>("", "r").unwrap())
        .collect()
}

/// `public` の列・制約・索引（並びは名前順。列の並び順は比べない）
async fn schema(db: &DatabaseConnection) -> Vec<String> {
    let mut out = rows(
        db,
        "SELECT concat_ws('|', table_name, column_name, udt_name, character_maximum_length,
                is_nullable, column_default, generation_expression) AS r
           FROM information_schema.columns WHERE table_schema = 'public' ORDER BY 1",
    )
    .await;
    out.extend(
        rows(
            db,
            "SELECT concat_ws('|', conrelid::regclass::text, conname, pg_get_constraintdef(oid)) AS r
               FROM pg_constraint WHERE connamespace = 'public'::regnamespace ORDER BY 1",
        )
        .await,
    );
    out.extend(
        rows(
            db,
            "SELECT concat_ws('|', tablename, indexname, indexdef) AS r
               FROM pg_indexes WHERE schemaname = 'public' ORDER BY 1",
        )
        .await,
    );
    out
}

async fn index_names(db: &DatabaseConnection) -> Vec<String> {
    rows(
        db,
        "SELECT indexname AS r FROM pg_indexes
          WHERE indexname IN ('labels_project_name_unique', 'idx-labels-labels_project_name_unique',
                              'idx_sprints_active_per_project') ORDER BY 1",
    )
    .await
}

/// まっさらな DB に全部を流したスキーマ
async fn baseline() -> Vec<String> {
    let (admin, db, name) = fresh_db("mig_sws_base").await;
    Migrator::up(&db, None).await.expect("up");
    let got = schema(&db).await;
    drop_db(admin, db, name).await;
    got
}

/// 対象の手前まで流し、既存の形にした DB
async fn legacy_db(prefix: &str) -> (DatabaseConnection, DatabaseConnection, String) {
    let (admin, db, name) = fresh_db(prefix).await;
    Migrator::up(&db, Some(before_target()))
        .await
        .expect("up to previous");
    db.execute_unprepared(LEGACY).await.expect("legacy shape");
    (admin, db, name)
}

#[tokio::test]
async fn legacy_database_reaches_the_fresh_schema() {
    let expected = baseline().await;
    let (admin, db, name) = legacy_db("mig_sws_legacy").await;
    assert_ne!(schema(&db).await, expected, "前提: 既存の形は違う");
    Migrator::up(&db, None).await.expect("up");
    assert_eq!(schema(&db).await, expected);
    drop_db(admin, db, name).await;
}

#[tokio::test]
async fn down_restores_legacy_shape_and_up_is_repeatable() {
    let expected = baseline().await;
    let (admin, db, name) = fresh_db("mig_sws_down").await;
    Migrator::up(&db, None).await.expect("up");
    Migrator::down(&db, Some(1)).await.expect("down");
    assert_eq!(
        index_names(&db).await,
        vec!["idx-labels-labels_project_name_unique".to_string()]
    );
    Migrator::up(&db, None).await.expect("up again");
    assert_eq!(schema(&db).await, expected);
    drop_db(admin, db, name).await;
}

#[tokio::test]
async fn refuses_two_active_sprints_without_changing_anything() {
    let expected = baseline().await;
    let (admin, db, name) = legacy_db("mig_sws_refuse").await;
    // 親の行を作らずに済むよう、この接続だけ FK を止める。SINGLE は有効が 1 つだけ（対照）
    db.execute_unprepared(&format!(
        "SET session_replication_role = replica;
         INSERT INTO sprints (id, project_id, name, start_date, end_date, status, created_by) VALUES
           ('00000000-0000-0000-0000-0000000000b1', '{CROWDED}', 'a', '2026-01-01', '2026-01-02', 'active', '{USER}'),
           ('00000000-0000-0000-0000-0000000000b2', '{CROWDED}', 'b', '2026-01-01', '2026-01-02', 'active', '{USER}'),
           ('00000000-0000-0000-0000-0000000000b3', '{SINGLE}', 'c', '2026-01-01', '2026-01-02', 'active', '{USER}'),
           ('00000000-0000-0000-0000-0000000000b4', '{SINGLE}', 'd', '2026-01-01', '2026-01-02', 'planning', '{USER}');
         SET session_replication_role = origin;"
    ))
    .await
    .expect("seed sprints");
    let legacy = index_names(&db).await;

    let err = Migrator::up(&db, None).await.expect_err("refuse");
    let message = err.to_string();
    assert!(message.contains(CROWDED), "{message}");
    assert!(!message.contains(SINGLE), "{message}");
    assert_eq!(index_names(&db).await, legacy, "索引は既存の形のまま");
    assert!(
        rows(
            &db,
            &format!("SELECT version AS r FROM seaql_migrations WHERE version = '{TARGET}'")
        )
        .await
        .is_empty(),
        "適用記録も残らない"
    );

    db.execute_unprepared(
        "UPDATE sprints SET status = 'completed' WHERE id = '00000000-0000-0000-0000-0000000000b2'",
    )
    .await
    .expect("complete one");
    Migrator::up(&db, None).await.expect("up after fix");
    assert_eq!(schema(&db).await, expected);
    drop_db(admin, db, name).await;
}
