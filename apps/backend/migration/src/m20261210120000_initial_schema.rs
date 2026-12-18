//! 初期スキーマ。畳む前のマイグレーション 54 本を空の DB に流した結果を、`pg_dump` から起こした SQL で作る。
//!
//! 既存の DB は `adopt_squashed_history` が適用済みと記録するので、ここは空の DB でだけ走る。
//! スキーマの変更は、この SQL を書き換えずに増分マイグレーションで行う。

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, Statement};

const SCHEMA: &str = include_str!("m20261210120000_initial_schema.sql");

#[derive(DeriveMigrationName)]
pub struct Migration;

fn use_pg_bigm() -> bool {
    matches!(
        std::env::var("USE_PG_BIGM").as_deref(),
        Ok("1") | Ok("true") | Ok("True") | Ok("TRUE")
    )
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        db.execute_unprepared("CREATE EXTENSION IF NOT EXISTS pg_trgm")
            .await?;

        // lc_ctype が C だと CJK の trigram が作られず、日本語の検索が黙って効かなくなる
        let trigrams: Option<i32> = db
            .query_one_raw(Statement::from_string(
                manager.get_database_backend(),
                "SELECT array_length(show_trgm('日本語テスト'), 1) AS n",
            ))
            .await?
            .ok_or_else(|| DbErr::Custom("show_trgm の結果が返らない".into()))?
            .try_get("", "n")?;
        if trigrams.unwrap_or(0) == 0 {
            return Err(DbErr::Custom(
                "pg_trgm が日本語の trigram を作らない（DB の lc_ctype が C の可能性）。\
                 UTF-8 のロケール（例 en_US.utf8）で作った DB を使う"
                    .into(),
            ));
        }

        db.execute_unprepared(SCHEMA).await?;

        // 監査ログはアプリのロールには追記専用。app_role は外で用意するので、無い環境では何もしない
        db.execute_unprepared(
            "DO $$ BEGIN
                 IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'app_role') THEN
                     REVOKE UPDATE, DELETE ON audit_logs FROM app_role;
                 END IF;
             END $$",
        )
        .await?;

        if use_pg_bigm() {
            // 列を落とすと idx_tasks_search_vector も消える
            db.execute_unprepared(
                "ALTER TABLE tasks DROP COLUMN search_vector;
                 CREATE INDEX idx_tasks_title_bigm ON tasks USING GIN(title gin_bigm_ops);
                 CREATE INDEX idx_tasks_description_bigm ON tasks USING GIN(description gin_bigm_ops);",
            )
            .await?;
        }
        Ok(())
    }

    /// 1 段戻すと全部の表を落とす操作になるので、落とす実装を持たない
    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Custom(
            "初期スキーマは down で戻さない。作り直すなら fresh を使う".into(),
        ))
    }
}
