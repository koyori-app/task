//! プロジェクトの公開読み取りと、タスク・コメント単位の表示制限の列を足す。
//! テナントは公開の許可、プロジェクトは公開と添付・レビューの追加公開、タスクとコメントは
//! メンバー限定の印を持つ。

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
                "ALTER TABLE tenants
                     ADD COLUMN allow_public_projects boolean NOT NULL DEFAULT false;
                 ALTER TABLE projects
                     ADD COLUMN is_public boolean NOT NULL DEFAULT false,
                     ADD COLUMN public_attachments boolean NOT NULL DEFAULT false,
                     ADD COLUMN public_reviews boolean NOT NULL DEFAULT false;
                 ALTER TABLE tasks
                     ADD COLUMN members_only boolean NOT NULL DEFAULT false;
                 ALTER TABLE task_comments
                     ADD COLUMN members_only boolean NOT NULL DEFAULT false;",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE task_comments DROP COLUMN members_only;
                 ALTER TABLE tasks DROP COLUMN members_only;
                 ALTER TABLE projects
                     DROP COLUMN public_reviews,
                     DROP COLUMN public_attachments,
                     DROP COLUMN is_public;
                 ALTER TABLE tenants DROP COLUMN allow_public_projects;",
            )
            .await?;
        Ok(())
    }
}
