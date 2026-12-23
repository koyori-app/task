//! 完了時に進捗を 100% にするプロジェクトの設定（既定は無効）と、完了する前の進捗の退避先を足す。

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
                "ALTER TABLE projects
                     ADD COLUMN auto_progress_on_done boolean NOT NULL DEFAULT false;
                 ALTER TABLE tasks
                     ADD COLUMN progress_before_done smallint
                         CHECK (progress_before_done BETWEEN 0 AND 100);",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE tasks DROP COLUMN progress_before_done;
                 ALTER TABLE projects DROP COLUMN auto_progress_on_done;",
            )
            .await?;
        Ok(())
    }
}
