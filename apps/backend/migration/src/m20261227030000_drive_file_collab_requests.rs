//! 共同編集の更新の要求 ID と、受理時に振った seq の記録（同じ要求の再送を 1 回だけ預かる）。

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
                "CREATE TABLE drive_file_collab_requests (
                     file_id    uuid NOT NULL REFERENCES drive_file_collab(file_id) ON DELETE CASCADE,
                     request_id uuid NOT NULL,
                     client_id  uuid NOT NULL,
                     seq        bigint NOT NULL,
                     created_at timestamptz NOT NULL,
                     PRIMARY KEY (file_id, request_id)
                 );",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP TABLE drive_file_collab_requests;")
            .await?;
        Ok(())
    }
}
