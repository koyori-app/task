//! `time_logs.logged_minutes` の CHECK に上限（1 日ぶんの 1440 分）を足す。
//!
//! 既存の行は書き換えない。上限を超える行が在れば、何も書かずに件数・最大値・id を出して止まる。
//! 1440 は `payload::time_tracking::MAX_LOGGED_MINUTES` と同じ値。

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, Statement};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();

        // 検査が先。止まるときに何も書いていない状態にする
        let rows = db
            .query_all_raw(Statement::from_string(
                manager.get_database_backend(),
                "SELECT id::text AS id, count(*) OVER () AS n, max(logged_minutes) OVER () AS max
                   FROM time_logs WHERE logged_minutes > 1440
                  ORDER BY logged_minutes DESC, id LIMIT 20",
            ))
            .await?;
        if let Some(first) = rows.first() {
            let n: i64 = first.try_get("", "n")?;
            let max: i32 = first.try_get("", "max")?;
            let ids = rows
                .iter()
                .map(|row| row.try_get::<String>("", "id"))
                .collect::<Result<Vec<_>, _>>()?;
            return Err(DbErr::Custom(format!(
                "time_logs.logged_minutes に上限の 1440 分を超える行がある（{n} 件、最大 {max} 分。\
                 id（20 件まで）: {}）。行を直してから up を流し直す",
                ids.join(", ")
            )));
        }

        db.execute_unprepared(
            "ALTER TABLE time_logs
                DROP CONSTRAINT time_logs_logged_minutes_check,
                ADD CONSTRAINT time_logs_logged_minutes_check
                    CHECK (logged_minutes > 0 AND logged_minutes <= 1440);",
        )
        .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE time_logs
                    DROP CONSTRAINT time_logs_logged_minutes_check,
                    ADD CONSTRAINT time_logs_logged_minutes_check CHECK (logged_minutes > 0);",
            )
            .await?;
        Ok(())
    }
}
