//! `github_integrations` を `forge_integrations` に改名し、Forgejo の連携行も持てる形にする（TASK-667）。
//!
//! 表は作り直さず改名するので、既存の行の `id` は変わらない。`github_issue_links` と
//! `reviews` の FK、積まれたジョブの `integration_id`、Redis の鍵はそのまま有効である。
//! 既存の行は `host = 'github'` / `host_url = 'https://github.com'` で埋め、埋めた後は
//! DEFAULT を外す（ホストを書き忘れた INSERT を GitHub の行にしない）。ホストごとの列の
//! 組は CHECK で縛る。UNIQUE は `project_id` の 1 列だけ（entity の `#[sea_orm(unique)]`
//! と一致させる。部分 UNIQUE インデックスは起動時の `sync()` が消そうとして落ちる）。
//!
//! sea-orm-migration は Postgres で migration ごとにトランザクションを張るので、途中で
//! 失敗すれば何も変わらない（`migration/tests/forge_integrations.rs` が確かめる）。

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, Statement};

#[derive(DeriveMigrationName)]
pub struct Migration;

/// (旧, 新) の制約の名前。Postgres の既定の名前
const CONSTRAINTS: [(&str, &str); 4] = [
    ("github_integrations_pkey", "forge_integrations_pkey"),
    (
        "github_integrations_project_id_key",
        "forge_integrations_project_id_key",
    ),
    (
        "github_integrations_project_id_fkey",
        "forge_integrations_project_id_fkey",
    ),
    (
        "github_integrations_created_by_fkey",
        "forge_integrations_created_by_fkey",
    ),
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        conn.execute_unprepared("ALTER TABLE github_integrations RENAME TO forge_integrations")
            .await?;
        for (old, new) in CONSTRAINTS {
            conn.execute_unprepared(&format!(
                "ALTER TABLE forge_integrations RENAME CONSTRAINT {old} TO {new}"
            ))
            .await?;
        }
        conn.execute_unprepared(
            "ALTER TABLE forge_integrations
                 ADD COLUMN host VARCHAR NOT NULL DEFAULT 'github',
                 ADD COLUMN host_url VARCHAR NOT NULL DEFAULT 'https://github.com',
                 ADD COLUMN repo_id BIGINT,
                 ADD COLUMN webhook_id BIGINT,
                 ADD COLUMN webhook_secret_enc TEXT;
             ALTER TABLE forge_integrations
                 ALTER COLUMN host DROP DEFAULT,
                 ALTER COLUMN host_url DROP DEFAULT,
                 ALTER COLUMN installation_id DROP NOT NULL,
                 ALTER COLUMN access_token_enc DROP NOT NULL,
                 ALTER COLUMN token_expires_at DROP NOT NULL",
        )
        .await?;
        conn.execute_unprepared(
            "ALTER TABLE forge_integrations ADD CONSTRAINT forge_integrations_host_shape_check CHECK (
                 (host = 'github' AND host_url = 'https://github.com'
                  AND installation_id IS NOT NULL AND access_token_enc IS NOT NULL
                  AND token_expires_at IS NOT NULL
                  AND webhook_id IS NULL AND webhook_secret_enc IS NULL)
              OR (host = 'forgejo'
                  AND installation_id IS NULL AND access_token_enc IS NULL
                  AND token_expires_at IS NULL
                  AND repo_id IS NOT NULL AND webhook_id IS NOT NULL
                  AND webhook_secret_enc IS NOT NULL))",
        )
        .await?;
        // 同じリポジトリを複数のプロジェクトが連携できるので、どちらも一意にはしない
        conn.execute_unprepared(
            "CREATE INDEX idx_forge_integrations_repo_id ON forge_integrations (host_url, repo_id)",
        )
        .await?;
        conn.execute_unprepared(
            "CREATE INDEX idx_forge_integrations_repo
                 ON forge_integrations (host, host_url, repo_owner, repo_name)",
        )
        .await?;
        Ok(())
    }

    /// GitHub 以外の行があれば戻さずに断る。旧い表は GitHub の 3 列が NOT NULL で、
    /// その行を持てない
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        let others: i64 = conn
            .query_one_raw(Statement::from_string(
                manager.get_database_backend(),
                "SELECT count(*) AS n FROM forge_integrations WHERE host <> 'github'",
            ))
            .await?
            .ok_or_else(|| DbErr::Custom("forge_integrations の行数が返らない".into()))?
            .try_get("", "n")?;
        if others > 0 {
            return Err(DbErr::Custom(format!(
                "forge_integrations に GitHub 以外の連携が {others} 行あるので github_integrations に戻せない。\
                 Forgejo の連携をすべて解除し、reviews の Forgejo のラウンドを消してから down する"
            )));
        }
        conn.execute_unprepared(
            "DROP INDEX idx_forge_integrations_repo;
             DROP INDEX idx_forge_integrations_repo_id;
             ALTER TABLE forge_integrations
                 DROP CONSTRAINT forge_integrations_host_shape_check,
                 DROP COLUMN host,
                 DROP COLUMN host_url,
                 DROP COLUMN repo_id,
                 DROP COLUMN webhook_id,
                 DROP COLUMN webhook_secret_enc,
                 ALTER COLUMN installation_id SET NOT NULL,
                 ALTER COLUMN access_token_enc SET NOT NULL,
                 ALTER COLUMN token_expires_at SET NOT NULL",
        )
        .await?;
        for (old, new) in CONSTRAINTS {
            conn.execute_unprepared(&format!(
                "ALTER TABLE forge_integrations RENAME CONSTRAINT {new} TO {old}"
            ))
            .await?;
        }
        conn.execute_unprepared("ALTER TABLE forge_integrations RENAME TO github_integrations")
            .await?;
        Ok(())
    }
}
