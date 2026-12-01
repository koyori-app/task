use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            "ALTER TABLE project_statuses ADD COLUMN IF NOT EXISTS is_in_progress_state BOOLEAN NOT NULL DEFAULT false"
        ).await?;
        Ok(())
    }
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE project_statuses DROP COLUMN IF EXISTS is_in_progress_state",
            )
            .await?;
        Ok(())
    }
}
