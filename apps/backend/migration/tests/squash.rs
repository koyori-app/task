//! 畳む前の DB の適用記録の引き継ぎ（`adopt_squashed_history`）。
mod support;

use migration::squash::{APALIS, INITIAL, PRE_SQUASH_VERSIONS, adopt_squashed_history_for};
use migration::{Migrator, adopt_squashed_history};
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, Database, DatabaseConnection};
use support::{rows, scratch_db, scratch_url, table_count, versions};

/// 畳む前の版で `up` を済ませた DB: スキーマは同じで、記録だけが `recorded` になっている
async fn record(db: &DatabaseConnection, recorded: &[&str]) {
    // 畳む前の DB には、畳んだ後の増分はまだ当たっていない
    Migrator::up(db, Some(2)).await.expect("up");
    let values: Vec<String> = recorded.iter().map(|v| format!("('{v}', 0)")).collect();
    db.execute_unprepared(&format!(
        "DELETE FROM seaql_migrations;
         INSERT INTO seaql_migrations (version, applied_at) VALUES {}",
        values.join(", ")
    ))
    .await
    .expect("seed history");
}

/// 今の `Migrator` に並ぶ版（`versions` と同じ並び）
fn current() -> Vec<String> {
    let mut names: Vec<String> = Migrator::migrations()
        .iter()
        .map(|m| m.name().to_string())
        .collect();
    names.sort();
    names
}

async fn assert_refused(label: &str, recorded: &[&str]) {
    let db = scratch_db(label).await;
    record(&db, recorded).await;
    let before = versions(&db).await;

    let err = adopt_squashed_history(&db).await.expect_err(label);
    assert!(err.to_string().contains("畳む直前の版"), "{err}");
    assert_eq!(versions(&db).await, before);
}

#[tokio::test]
async fn full_pre_squash_history_is_replaced_without_touching_the_schema() {
    let db = scratch_db("squash_full").await;
    record(&db, PRE_SQUASH_VERSIONS).await;
    let tables = table_count(&db).await;

    assert!(adopt_squashed_history(&db).await.expect("adopt"));

    assert_eq!(versions(&db).await, [APALIS, INITIAL]);
    assert_eq!(table_count(&db).await, tables);
    assert_eq!(
        rows(&db, "SELECT count(*)::text FROM system_settings").await,
        ["1"]
    );
    // 引き継いだ後に残るのは、畳んだ後に足した増分だけ
    let pending = Migrator::get_pending_migrations(&db)
        .await
        .expect("pending");
    assert_eq!(pending.len(), Migrator::migrations().len() - 2);
    Migrator::up(&db, None).await.expect("up after adopt");
    assert_eq!(versions(&db).await, current());
    // 置き換え済みなら何もしない
    assert!(!adopt_squashed_history(&db).await.expect("second adopt"));
}

#[tokio::test]
async fn partial_pre_squash_history_is_refused_unchanged() {
    let last = PRE_SQUASH_VERSIONS.len() - 1;
    assert_refused("squash_no_last", &PRE_SQUASH_VERSIONS[..last]).await;
    assert_refused("squash_only_first", &PRE_SQUASH_VERSIONS[..1]).await;
}

#[tokio::test]
async fn unknown_version_is_refused_unchanged() {
    let mut recorded = PRE_SQUASH_VERSIONS.to_vec();
    recorded.push("m20991231000000_unknown");
    assert_refused("squash_unknown", &recorded).await;
    // 置き換え済みの記録に知らない版が混じった DB も引き継がない
    assert_refused(
        "squash_unknown_new",
        &[APALIS, INITIAL, "m20991231000000_unknown"],
    )
    .await;
}

#[tokio::test]
async fn empty_and_squashed_databases_are_left_alone() {
    let db = scratch_db("squash_empty").await;
    assert!(!adopt_squashed_history(&db).await.expect("empty"));
    assert_eq!(table_count(&db).await, "0");

    // 1 本だけ適用した DB
    Migrator::up(&db, Some(1)).await.expect("up 1");
    assert_eq!(versions(&db).await, [APALIS]);
    assert!(!adopt_squashed_history(&db).await.expect("one applied"));
    assert_eq!(versions(&db).await, [APALIS]);

    Migrator::up(&db, None).await.expect("up");
    assert!(!adopt_squashed_history(&db).await.expect("squashed"));
    assert_eq!(versions(&db).await, current());
}

/// 畳んだ後に足す増分マイグレーションの代わり
struct Increment;

impl MigrationName for Increment {
    fn name(&self) -> &str {
        "m20991231000000_increment"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Increment {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("CREATE TABLE increment_marker (id int)")
            .await
            .map(|_| ())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP TABLE increment_marker")
            .await
            .map(|_| ())
    }
}

struct WithIncrement;

#[async_trait::async_trait]
impl MigratorTrait for WithIncrement {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        let mut migrations = Migrator::migrations();
        migrations.push(Box::new(Increment));
        migrations
    }
}

#[tokio::test]
async fn applied_increment_is_left_alone_and_can_be_rolled_back() {
    let mut with_increment = current();
    with_increment.push("m20991231000000_increment".into());
    let db = scratch_db("squash_increment").await;
    WithIncrement::up(&db, None).await.expect("up");
    assert_eq!(versions(&db).await, with_increment);

    // 増分を適用した後の 2 回目以降の up・down も、引き継ぎで止まらない
    assert!(
        !adopt_squashed_history_for::<WithIncrement>(&db)
            .await
            .expect("increment applied")
    );
    assert_eq!(versions(&db).await, with_increment);
    WithIncrement::up(&db, None).await.expect("second up");
    WithIncrement::down(&db, Some(1)).await.expect("down 1");
    assert_eq!(versions(&db).await, current());

    // 畳む前の全件を引き継いだ DB にも増分が当たる
    let old = scratch_db("squash_then_increment").await;
    record(&old, PRE_SQUASH_VERSIONS).await;
    assert!(
        adopt_squashed_history_for::<WithIncrement>(&old)
            .await
            .expect("adopt")
    );
    WithIncrement::up(&old, None).await.expect("up after adopt");
    assert_eq!(versions(&old).await, with_increment);

    // 畳む前の記録に増分が混じった DB は引き継がない
    let mut mixed = PRE_SQUASH_VERSIONS.to_vec();
    mixed.push("m20991231000000_increment");
    let db = scratch_db("squash_mixed").await;
    record(&db, &mixed).await;
    adopt_squashed_history_for::<WithIncrement>(&db)
        .await
        .expect_err("mixed");
    assert_eq!(versions(&db).await.len(), mixed.len());
}

#[tokio::test]
async fn migrator_stops_on_pre_squash_history_until_it_is_adopted() {
    let db = scratch_db("squash_direct").await;
    record(&db, PRE_SQUASH_VERSIONS).await;

    let err = Migrator::up(&db, None).await.expect_err("missing files");
    assert!(err.to_string().contains("is missing"), "{err}");
    assert_eq!(versions(&db).await.len(), PRE_SQUASH_VERSIONS.len());

    assert!(adopt_squashed_history(&db).await.expect("adopt"));
    Migrator::up(&db, None).await.expect("up after adopt");
}

#[tokio::test]
async fn concurrent_adoptions_replace_the_history_once() {
    let url = scratch_url("squash_race", "").await;
    let first = Database::connect(&url).await.expect("connect");
    let second = Database::connect(&url).await.expect("connect");
    record(&first, PRE_SQUASH_VERSIONS).await;

    let (a, b) = tokio::join!(
        adopt_squashed_history(&first),
        adopt_squashed_history(&second)
    );

    assert!(a.expect("first") ^ b.expect("second"));
    assert_eq!(versions(&first).await, [APALIS, INITIAL]);
}
