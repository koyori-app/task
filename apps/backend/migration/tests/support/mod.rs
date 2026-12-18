//! `TEST_DATABASE_URL` の server に使い捨ての DB を作る
#![allow(dead_code)]
use sea_orm_migration::sea_orm::{
    ConnectionTrait, Database, DatabaseConnection, DbBackend, Statement,
};

/// `options` は `CREATE DATABASE` の後ろに付ける。作った DB の URL を返す
pub async fn scratch_url(label: &str, options: &str) -> String {
    let base = std::env::var("TEST_DATABASE_URL")
        .expect("TEST_DATABASE_URL を置いて撃つ（使い捨ての DB をその server に作る）");
    let admin = Database::connect(&base).await.expect("connect admin");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!("mig_{label}_{nanos}");
    admin
        .execute_unprepared(&format!("CREATE DATABASE {name} {options}"))
        .await
        .expect("create db");
    let server = base.split('?').next().unwrap();
    format!("{}/{name}", server.rsplit_once('/').unwrap().0)
}

pub async fn scratch_db(label: &str) -> DatabaseConnection {
    Database::connect(scratch_url(label, "").await)
        .await
        .expect("connect")
}

/// 1 列目を文字列で読んだ行の並び
pub async fn rows(db: &DatabaseConnection, sql: &str) -> Vec<String> {
    db.query_all_raw(Statement::from_string(DbBackend::Postgres, sql))
        .await
        .expect("query")
        .into_iter()
        .map(|row| row.try_get_by_index::<String>(0).expect("text column"))
        .collect()
}

pub async fn table_count(db: &DatabaseConnection) -> String {
    rows(
        db,
        "SELECT count(*)::text FROM pg_tables WHERE schemaname = 'public'",
    )
    .await
    .remove(0)
}

pub async fn versions(db: &DatabaseConnection) -> Vec<String> {
    rows(db, "SELECT version FROM seaql_migrations ORDER BY 1").await
}

/// `name` の手前までの本数（`Migrator::up(db, Some(n))` で `name` の直前まで流せる）
pub fn position(name: &str) -> u32 {
    use migration::{Migrator, MigratorTrait};
    Migrator::migrations()
        .iter()
        .position(|m| m.name() == name)
        .expect("migration") as u32
}

/// `name` の migration まで（それ自身を含めて）戻す `Migrator::down` の段数。
/// 後ろに migration を足しても、試験の段数を直さずに済むよう位置から求める
pub fn steps_down_to(name: &str) -> u32 {
    use migration::Migrator;
    use sea_orm_migration::{MigrationName, MigratorTrait};
    let migrations = Migrator::migrations();
    let pos = migrations
        .iter()
        .position(|m| m.name() == name)
        .unwrap_or_else(|| panic!("migration {name} not found"));
    u32::try_from(migrations.len() - pos).expect("steps")
}
