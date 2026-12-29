//! Issue のリンク行に、書き戻しをやめた失敗の控えと、直前に同期した本文だけのハッシュを足す。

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
                "ALTER TABLE github_issue_links
                     ADD COLUMN IF NOT EXISTS push_failed_at timestamptz,
                     ADD COLUMN IF NOT EXISTS push_failure_status integer,
                     ADD COLUMN IF NOT EXISTS synced_body_hash character varying;",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE github_issue_links
                     DROP COLUMN IF EXISTS push_failed_at,
                     DROP COLUMN IF EXISTS push_failure_status,
                     DROP COLUMN IF EXISTS synced_body_hash;",
            )
            .await?;
        Ok(())
    }
}
