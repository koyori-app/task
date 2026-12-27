//! 本人名義の自動の承認・変更要求を切り替える列を足す（既定はどちらも有効）。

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
                "ALTER TABLE users
                     ADD COLUMN review_auto_approve boolean NOT NULL DEFAULT true,
                     ADD COLUMN review_auto_request_changes boolean NOT NULL DEFAULT true;",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE users
                     DROP COLUMN review_auto_approve,
                     DROP COLUMN review_auto_request_changes;",
            )
            .await?;
        Ok(())
    }
}
