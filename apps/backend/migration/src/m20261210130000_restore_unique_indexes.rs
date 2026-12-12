//! アプリ側だけで守っていた一意性を、部分 UNIQUE インデックスで DB に置く。
//!
//! - 個人プロジェクトは、テナントごとに持ち主 1 人につき 1 つ
//! - 接続に控えるログイン名は、同じプロバイダー・インスタンスで 1 件
//!
//! 個人プロジェクトの重複は自動で選べないので、何も書かずに止まる。重複したログイン名は
//! `updated_at` の最も新しい 1 行に寄せる（外した行は次のログインか連携一覧の補完が埋め直す）。

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, Statement};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();

        // 検査が先。止まるときに何も書いていない状態にする
        let duplicated: Vec<String> = db
            .query_all_raw(Statement::from_string(
                manager.get_database_backend(),
                "SELECT tenant_id::text || '/' || personal_owner_id::text AS pair
                   FROM projects
                  WHERE is_personal = true AND personal_owner_id IS NOT NULL
                  GROUP BY tenant_id, personal_owner_id
                 HAVING count(*) > 1
                  ORDER BY 1
                  LIMIT 20",
            ))
            .await?
            .into_iter()
            .map(|row| row.try_get("", "pair"))
            .collect::<Result<_, _>>()?;
        if !duplicated.is_empty() {
            return Err(DbErr::Custom(format!(
                "個人プロジェクトを 2 つ以上持つ利用者がいる（tenant_id / personal_owner_id: {}）。\
                 1 つを残して削除してから、up を流し直す",
                duplicated.join(", ")
            )));
        }

        db.execute_unprepared(
            "UPDATE oauth_connections SET provider_login = NULL WHERE id IN (
                 SELECT id FROM (
                     SELECT id, row_number() OVER (
                         PARTITION BY provider, instance_url, provider_login
                         ORDER BY updated_at DESC, id DESC) AS n
                       FROM oauth_connections WHERE provider_login IS NOT NULL) ranked
                  WHERE n > 1);
             CREATE UNIQUE INDEX idx_projects_personal_owner
                 ON projects (tenant_id, personal_owner_id) WHERE is_personal = true;
             CREATE UNIQUE INDEX idx_oauth_connections_provider_login
                 ON oauth_connections (provider, instance_url, provider_login)
                 NULLS NOT DISTINCT WHERE provider_login IS NOT NULL;",
        )
        .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // up が外したログイン名は戻さない
        manager
            .get_connection()
            .execute_unprepared(
                "DROP INDEX IF EXISTS idx_oauth_connections_provider_login;
                 DROP INDEX IF EXISTS idx_projects_personal_owner;",
            )
            .await?;
        Ok(())
    }
}
