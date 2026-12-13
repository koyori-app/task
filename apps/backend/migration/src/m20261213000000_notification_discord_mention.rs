//! プロジェクトごとの通知設定に、Discord のレビュー Webhook でメンションを受けるかの列を足す。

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
                "ALTER TABLE notification_settings
                     ADD COLUMN discord_mention boolean NOT NULL DEFAULT true;",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE notification_settings
                     DROP COLUMN discord_mention;",
            )
            .await?;
        Ok(())
    }
}
