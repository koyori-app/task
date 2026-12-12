//! m20261210210000_drive_quota_bytes。ドライブ容量の 2 列を MB から bytes にする。
mod support;

use migration::Migrator;
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, DatabaseConnection};
use support::{position, rows, scratch_db};

const TARGET: &str = "m20261210210000_drive_quota_bytes";
const COLUMNS: &str = "SELECT column_name || '|' || data_type || '|' || is_nullable || '|'
         || coalesce(column_default, '-') || '|' || ordinal_position
     FROM information_schema.columns
     WHERE table_name = 'system_settings' AND column_name LIKE 'drive_%quota%' ORDER BY 1";

async fn values(db: &DatabaseConnection, default_col: &str, max_col: &str) -> Vec<String> {
    rows(
        db,
        &format!("SELECT {default_col}::text || ' ' || {max_col}::text FROM system_settings"),
    )
    .await
}

async fn bytes(db: &DatabaseConnection) -> Vec<String> {
    values(
        db,
        "drive_default_quota_bytes",
        "drive_system_max_quota_bytes",
    )
    .await
}

/// 対象の手前まで流した DB に、MB の値（既定・上限）を置く
async fn existing_db(label: &str, default_mb: i64, max_mb: i64) -> DatabaseConnection {
    let db = scratch_db(label).await;
    Migrator::up(&db, Some(position(TARGET)))
        .await
        .expect("up to before");
    db.execute_unprepared(&format!(
        "INSERT INTO system_settings (singleton) VALUES (true) ON CONFLICT DO NOTHING;
         UPDATE system_settings SET drive_default_quota_mb = {default_mb},
                                    drive_system_max_quota_mb = {max_mb}"
    ))
    .await
    .expect("seed");
    db
}

async fn migrated(label: &str, default_mb: i64, max_mb: i64) -> Vec<String> {
    let db = existing_db(label, default_mb, max_mb).await;
    Migrator::up(&db, None).await.expect("up");
    bytes(&db).await
}

#[tokio::test]
async fn existing_values_become_bytes() {
    assert_eq!(
        migrated("quota_default", 10240, 102400).await,
        ["10737418240 107374182400"]
    );
    assert_eq!(migrated("quota_small", 1, 0).await, ["1048576 0"]);
}

#[tokio::test]
async fn values_beyond_bigint_saturate() {
    assert_eq!(
        migrated("quota_edge", 8796093022207, 8796093022208).await,
        ["9223372036853727232 9223372036854775807"]
    );
}

#[tokio::test]
async fn fresh_and_existing_databases_reach_the_same_schema() {
    let fresh = scratch_db("quota_fresh").await;
    Migrator::up(&fresh, None).await.expect("up fresh");
    let existing = existing_db("quota_existing", 10240, 102400).await;
    Migrator::up(&existing, None).await.expect("up existing");

    let columns = rows(&fresh, COLUMNS).await;
    let names: Vec<_> = columns
        .iter()
        .map(|c| c.split('|').take(4).collect::<Vec<_>>().join("|"))
        .collect();
    assert_eq!(
        names,
        [
            "drive_default_quota_bytes|bigint|NO|'10737418240'::bigint",
            "drive_system_max_quota_bytes|bigint|NO|'107374182400'::bigint",
        ]
    );
    assert_eq!(rows(&existing, COLUMNS).await, columns);

    fresh
        .execute_unprepared(
            "INSERT INTO system_settings (singleton) VALUES (true) ON CONFLICT DO NOTHING",
        )
        .await
        .expect("insert");
    assert_eq!(bytes(&fresh).await, ["10737418240 107374182400"]);
}

#[tokio::test]
async fn down_rounds_up_to_mb_and_up_runs_again() {
    let after = Migrator::migrations().len() as u32 - position(TARGET);
    for (label, default_bytes, max_bytes, expected) in [
        ("quota_down_a", 1048576_i64, 1048577_i64, "1 2"),
        ("quota_down_b", 1, 0, "1 0"),
        ("quota_down_c", -1, -1048577, "-1 -2"),
    ] {
        let db = existing_db(label, 0, 0).await;
        Migrator::up(&db, None).await.expect("up");
        db.execute_unprepared(&format!(
            "UPDATE system_settings SET drive_default_quota_bytes = {default_bytes},
                                        drive_system_max_quota_bytes = {max_bytes}"
        ))
        .await
        .expect("set bytes");

        Migrator::down(&db, Some(after)).await.expect("down");
        assert_eq!(
            values(&db, "drive_default_quota_mb", "drive_system_max_quota_mb").await,
            [expected]
        );
        let names: Vec<_> = rows(&db, COLUMNS)
            .await
            .iter()
            .map(|c| c.split('|').take(4).collect::<Vec<_>>().join("|"))
            .collect();
        assert_eq!(
            names,
            [
                "drive_default_quota_mb|bigint|NO|10240",
                "drive_system_max_quota_mb|bigint|NO|102400",
            ]
        );

        Migrator::up(&db, None).await.expect("up again");
    }
}
