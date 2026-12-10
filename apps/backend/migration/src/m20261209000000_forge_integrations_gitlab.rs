//! `forge_integrations` の CHECK（`forge_integrations_host_shape_check`）に GitLab の形を足す（TASK-211）。
//!
//! GitLab の連携行は Forgejo の行と同じ形を持つ: インストールの 3 列（`installation_id`・
//! `access_token_enc`・`token_expires_at`）は NULL、リポジトリの数値 id（`repo_id`）・Webhook の id
//! （`webhook_id`）・Webhook の秘密（`webhook_secret_enc`）は NOT NULL。Forgejo と違い、
//! `host_url` が空でないことも縛る（GitLab は連携の宛先がインスタンスの URL だけで決まり、
//! 空のままでは API の基が作れない）。
//!
//! 表と列は変えない。制約を作り直すだけなので、既存の行（GitHub・Forgejo）は新しい制約を
//! そのまま満たす。down は GitLab の行があれば戻さずに断る（古い制約は GitLab の行を持てず、
//! そのまま戻すと制約の追加が失敗するので、先に分かりやすく断る）。

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, Statement};

#[derive(DeriveMigrationName)]
pub struct Migration;

const CHECK: &str = "forge_integrations_host_shape_check";

const GITHUB_SHAPE: &str = "(host = 'github' AND host_url = 'https://github.com'
                  AND installation_id IS NOT NULL AND access_token_enc IS NOT NULL
                  AND token_expires_at IS NOT NULL
                  AND webhook_id IS NULL AND webhook_secret_enc IS NULL)";

const FORGEJO_SHAPE: &str = "(host = 'forgejo'
                  AND installation_id IS NULL AND access_token_enc IS NULL
                  AND token_expires_at IS NULL
                  AND repo_id IS NOT NULL AND webhook_id IS NOT NULL
                  AND webhook_secret_enc IS NOT NULL)";

const GITLAB_SHAPE: &str = "(host = 'gitlab' AND host_url <> ''
                  AND installation_id IS NULL AND access_token_enc IS NULL
                  AND token_expires_at IS NULL
                  AND repo_id IS NOT NULL AND webhook_id IS NOT NULL
                  AND webhook_secret_enc IS NOT NULL)";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(&format!(
                "ALTER TABLE forge_integrations DROP CONSTRAINT {CHECK};
                 ALTER TABLE forge_integrations ADD CONSTRAINT {CHECK} CHECK (
                     {GITHUB_SHAPE} OR {FORGEJO_SHAPE} OR {GITLAB_SHAPE})"
            ))
            .await?;
        Ok(())
    }

    /// GitLab の行があれば戻さずに断る。古い制約は GitLab の行を持てない
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        let gitlab: i64 = conn
            .query_one_raw(Statement::from_string(
                manager.get_database_backend(),
                "SELECT count(*) AS n FROM forge_integrations WHERE host = 'gitlab'",
            ))
            .await?
            .ok_or_else(|| DbErr::Custom("forge_integrations の行数が返らない".into()))?
            .try_get("", "n")?;
        if gitlab > 0 {
            return Err(DbErr::Custom(format!(
                "forge_integrations に GitLab の連携が {gitlab} 行あるので戻せない。\
                 GitLab の連携をすべて解除し、reviews の GitLab のラウンドを消してから down する"
            )));
        }
        conn.execute_unprepared(&format!(
            "ALTER TABLE forge_integrations DROP CONSTRAINT {CHECK};
             ALTER TABLE forge_integrations ADD CONSTRAINT {CHECK} CHECK (
                 {GITHUB_SHAPE} OR {FORGEJO_SHAPE})"
        ))
        .await?;
        Ok(())
    }
}
