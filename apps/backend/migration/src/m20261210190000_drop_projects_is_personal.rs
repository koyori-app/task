//! `projects.is_personal` を消し、個人プロジェクトの印を `personal_owner_id` の有無だけにする。
//!
//! 2 列が食い違う行は自動で寄せられない（持ち主の無い個人プロジェクトを共有にすると、
//! 継承でテナントの全員に開く）ので、何も書かずに止まる。

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, Statement};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();

        // 検査が先。止まるときに何も書いていない状態にする
        let mismatched: Vec<String> = db
            .query_all_raw(Statement::from_string(
                manager.get_database_backend(),
                "SELECT id::text AS id
                   FROM projects
                  WHERE is_personal <> (personal_owner_id IS NOT NULL)
                  ORDER BY 1
                  LIMIT 20",
            ))
            .await?
            .into_iter()
            .map(|row| row.try_get("", "id"))
            .collect::<Result<_, _>>()?;
        if !mismatched.is_empty() {
            return Err(DbErr::Custom(format!(
                "is_personal と personal_owner_id が食い違うプロジェクトがある（id: {}）。\
                 個人プロジェクトなら is_personal を真にして持ち主を入れ、\
                 共有プロジェクトなら is_personal を偽にして personal_owner_id を NULL にしてから、\
                 up を流し直す",
                mismatched.join(", ")
            )));
        }

        // 一意の索引が無い瞬間を作らないよう、1 回の実行（1 トランザクション）で作り直す
        db.execute_unprepared(
            "DROP INDEX idx_projects_personal_owner;
             ALTER TABLE projects DROP COLUMN is_personal;
             CREATE UNIQUE INDEX idx_projects_personal_owner
                 ON projects (tenant_id, personal_owner_id) WHERE personal_owner_id IS NOT NULL;",
        )
        .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "DROP INDEX IF EXISTS idx_projects_personal_owner;
                 ALTER TABLE projects ADD COLUMN is_personal boolean DEFAULT false NOT NULL;
                 UPDATE projects SET is_personal = true WHERE personal_owner_id IS NOT NULL;
                 CREATE UNIQUE INDEX idx_projects_personal_owner
                     ON projects (tenant_id, personal_owner_id) WHERE is_personal = true;",
            )
            .await?;
        Ok(())
    }
}
