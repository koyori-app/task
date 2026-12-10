//! commit SHA の列を 64 桁（SHA-256 の repo）まで広げる（TASK-129）。
//!
//! `forge_commits.sha` と `forge_pull_requests.head_sha` は `VARCHAR(40)` で、64 桁の
//! SHA を書くと長さの違反で断られる。Forgejo・GitLab（と、preview の GitHub）の repo は SHA-256 を持ちうるので
//! 64 に広げる。広げるだけなので既存の行は変わらない（`reviews.head_sha`・
//! `reviews.pr_head_sha` は長さの縛りの無い `VARCHAR` で、手を入れない）。

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, Statement};

#[derive(DeriveMigrationName)]
pub struct Migration;

/// (表, 列)。up は 64 に広げ、down は 40 に戻す
const COLUMNS: [(&str, &str); 2] = [
    ("forge_commits", "sha"),
    ("forge_pull_requests", "head_sha"),
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        for (table, column) in COLUMNS {
            conn.execute_unprepared(&format!(
                "ALTER TABLE {table} ALTER COLUMN {column} TYPE VARCHAR(64)"
            ))
            .await?;
        }
        Ok(())
    }

    /// 40 桁を超える SHA が残っていれば、戻さずに断る。切り詰めると別の commit を指す
    /// 値になり、同じ commit の行が重複したり一致を取り違えたりする
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        for (table, column) in COLUMNS {
            let long: i64 = conn
                .query_one_raw(Statement::from_string(
                    manager.get_database_backend(),
                    format!("SELECT count(*) AS n FROM {table} WHERE char_length({column}) > 40"),
                ))
                .await?
                .ok_or_else(|| DbErr::Custom(format!("{table} の行数が返らない")))?
                .try_get("", "n")?;
            if long > 0 {
                return Err(DbErr::Custom(format!(
                    "{table}.{column} に 40 桁を超える SHA が {long} 行あるので VARCHAR(40) に戻せない"
                )));
            }
        }
        for (table, column) in COLUMNS {
            conn.execute_unprepared(&format!(
                "ALTER TABLE {table} ALTER COLUMN {column} TYPE VARCHAR(40)"
            ))
            .await?;
        }
        Ok(())
    }
}
