//! Webhook ごとの送信権（リース）の列を足す。同じ Webhook の配信を 1 件ずつ送るために使う。

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::ConnectionTrait;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 既存の行は NULL（送信中の配信は無い）
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE webhooks
                     ADD COLUMN sending_until timestamptz;",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE webhooks
                     DROP COLUMN sending_until;",
            )
            .await?;
        Ok(())
    }
}
