//! タスクに作成の経路（`created_via`）の列を足す（TASK-930）。
//!
//! 既存の行は NULL（経路の記録が無い）のまま書き換えない。NULL は CHECK に当たらない。

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::ConnectionTrait;

use crate::m20261210180000_enum_value_checks::{add_checks, drop_checks};

/// (表, 列, 値)。値は entity の `TaskCreatedVia` の `string_value` と同じ
const CHECKS: [(&str, &str, &[&str]); 1] = [(
    "tasks",
    "created_via",
    &["user", "api", "mcp", "review", "issue_sync"],
)];

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("ALTER TABLE tasks ADD COLUMN created_via varchar(16);")
            .await?;
        add_checks(manager, &CHECKS).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_checks(manager, &CHECKS).await?;
        manager
            .get_connection()
            .execute_unprepared("ALTER TABLE tasks DROP COLUMN created_via;")
            .await?;
        Ok(())
    }
}
