use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            "ALTER TABLE project_statuses ADD COLUMN IF NOT EXISTS is_review_state BOOLEAN NOT NULL DEFAULT false"
        ).await?;
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE forge_pull_requests ADD COLUMN IF NOT EXISTS draft BOOLEAN NULL",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("ALTER TABLE forge_pull_requests DROP COLUMN IF EXISTS draft")
            .await?;
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE project_statuses DROP COLUMN IF EXISTS is_review_state",
            )
            .await?;
        Ok(())
    }
}
