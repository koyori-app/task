//! `system_settings` のドライブ容量の 2 列を MB から bytes にする。
//!
//! 列を `_bytes` に改名し、値を 1048576 倍する。`bigint` に収まらない値は `i64::MAX` に飽和させる。
//! 列の既定も bytes（10240 MB・102400 MB と同じ容量）にする。

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE system_settings
                     RENAME COLUMN drive_default_quota_mb TO drive_default_quota_bytes;
                 ALTER TABLE system_settings
                     RENAME COLUMN drive_system_max_quota_mb TO drive_system_max_quota_bytes;
                 ALTER TABLE system_settings
                     ALTER COLUMN drive_default_quota_bytes SET DEFAULT 10737418240,
                     ALTER COLUMN drive_system_max_quota_bytes SET DEFAULT 107374182400;
                 -- 8796093022207 = i64::MAX / 1048576。超える値は飽和させる
                 UPDATE system_settings SET
                     drive_default_quota_bytes = CASE WHEN drive_default_quota_bytes > 8796093022207
                         THEN 9223372036854775807 ELSE drive_default_quota_bytes * 1048576 END,
                     drive_system_max_quota_bytes = CASE WHEN drive_system_max_quota_bytes > 8796093022207
                         THEN 9223372036854775807 ELSE drive_system_max_quota_bytes * 1048576 END;",
            )
            .await?;
        Ok(())
    }

    /// 1 MiB の倍数でない値は 0 から遠い側へ丸める（負の値も含め、`0` でない値が `0` = 無制限に化けない）。
    /// 飽和した値は元に戻らない
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE system_settings
                     RENAME COLUMN drive_default_quota_bytes TO drive_default_quota_mb;
                 ALTER TABLE system_settings
                     RENAME COLUMN drive_system_max_quota_bytes TO drive_system_max_quota_mb;
                 ALTER TABLE system_settings
                     ALTER COLUMN drive_default_quota_mb SET DEFAULT 10240,
                     ALTER COLUMN drive_system_max_quota_mb SET DEFAULT 102400;
                 UPDATE system_settings SET
                     drive_default_quota_mb = drive_default_quota_mb / 1048576
                         + sign(drive_default_quota_mb % 1048576)::int,
                     drive_system_max_quota_mb = drive_system_max_quota_mb / 1048576
                         + sign(drive_system_max_quota_mb % 1048576)::int;",
            )
            .await?;
        Ok(())
    }
}
