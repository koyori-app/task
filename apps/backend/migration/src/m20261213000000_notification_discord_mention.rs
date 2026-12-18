//! プロジェクトごとの通知設定に、Discord のレビュー Webhook でメンションを受けるかの列を足す。
//! あわせて Webhook の配信に操作者の利用者 ID を持たせ、メンションから操作者本人を除く。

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
                     ADD COLUMN discord_mention boolean NOT NULL DEFAULT true;
                 ALTER TABLE webhook_deliveries
                     ADD COLUMN actor_id uuid;",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE notification_settings
                     DROP COLUMN discord_mention;
                 ALTER TABLE webhook_deliveries DROP COLUMN actor_id;",
            )
            .await?;
        Ok(())
    }
}
