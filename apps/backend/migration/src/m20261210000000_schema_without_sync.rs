//! 既存の DB を、まっさらな DB と同じスキーマへ揃える（TASK-697）。
//!
//! 697 より前の版は、`up` の後に `run-migration.sh` が UNIQUE 索引 2 件を落とし、backend の
//! 起動時の `sync()` が `labels` の一意を別名で作り直していた。そのため既存の DB は、まっさらな
//! DB と次の索引 3 件だけが違う。
//!
//! - `labels_project_name_unique`（`(project_id, name)`）が無く、`"idx-labels-labels_project_name_unique"`
//!   （`(name, project_id)`）が在る
//! - `idx_sprints_active_per_project`（有効なスプリントは 1 プロジェクトに 1 つ）が無い
//!
//! まっさらな DB では何もしない。データは直さない。有効なスプリントが 2 つ以上のプロジェクトが
//! あれば、どれを残すかは決められないので止まる。

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, Statement};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        let projects: Vec<String> = conn
            .query_all_raw(Statement::from_string(
                manager.get_database_backend(),
                "SELECT project_id::text AS id FROM sprints WHERE status = 'active'
                  GROUP BY project_id HAVING count(*) > 1 ORDER BY 1",
            ))
            .await?
            .into_iter()
            .map(|row| row.try_get("", "id"))
            .collect::<Result<_, _>>()?;
        if !projects.is_empty() {
            return Err(DbErr::Custom(format!(
                "有効なスプリントが 2 つ以上あるプロジェクトがある（project_id: {}）。\
                 1 つを残して完了か計画中に戻してから、up を流し直す",
                projects.join(", ")
            )));
        }
        // 一意が途切れないよう、新しい索引を作ってから古い索引を落とす
        conn.execute_unprepared(
            r#"CREATE UNIQUE INDEX IF NOT EXISTS labels_project_name_unique ON labels(project_id, name);
               DROP INDEX IF EXISTS "idx-labels-labels_project_name_unique";
               CREATE UNIQUE INDEX IF NOT EXISTS idx_sprints_active_per_project
                   ON sprints(project_id) WHERE status = 'active';"#,
        )
        .await?;
        Ok(())
    }

    /// 697 より前の版の形へ戻す。旧い backend の `sync()` は `idx_sprints_active_per_project` があると起動しない
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                r#"CREATE UNIQUE INDEX IF NOT EXISTS "idx-labels-labels_project_name_unique" ON labels(name, project_id);
                   DROP INDEX IF EXISTS labels_project_name_unique;
                   DROP INDEX IF EXISTS idx_sprints_active_per_project;"#,
            )
            .await?;
        Ok(())
    }
}
