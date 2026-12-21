//! TOTP の検証で使った時間ステップを記録する列を足す（同じコードの再利用を防ぐ）。

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::ConnectionTrait;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE totp_credentials
                     ADD COLUMN last_used_step bigint;",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE totp_credentials
                     DROP COLUMN last_used_step;",
            )
            .await?;
        Ok(())
    }
}
