//! `reviews` にホスト（`host` / `host_url`）を足し、ラウンドの一意制約に含める（TASK-667）。
//!
//! GitHub と Forgejo で同じ `owner/name` を持てるので、ホストを移した後に同番 PR の
//! ラウンド・未解決件数・`summary_comment_id` が混ざらないようにする。未連携のラウンドは
//! `''`、既存の連携済みのラウンドは GitHub（`'github'` / `'https://github.com'`）で埋める。
//!
//! 一意制約は `CREATE UNIQUE INDEX` ではなく制約で張る。起動時の `sync()` は entity と
//! 合わない UNIQUE を `DROP CONSTRAINT` で消そうとするので、インデックスだと起動が落ちる。
//! 列の並びは entity のフィールド順（`ADD COLUMN` した 2 列は末尾）に合わせる。

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, Statement};

#[derive(DeriveMigrationName)]
pub struct Migration;

const OLD_UNIQUE: &str = "reviews_project_id_repo_owner_repo_name_pr_number_round_key";
const NEW_UNIQUE: &str = "reviews_project_repo_pr_round_host_key";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(&format!(
                "ALTER TABLE reviews
                     ADD COLUMN host VARCHAR NOT NULL DEFAULT '',
                     ADD COLUMN host_url VARCHAR NOT NULL DEFAULT '';
                 UPDATE reviews SET host = 'github', host_url = 'https://github.com'
                  WHERE repo_owner <> '';
                 ALTER TABLE reviews ALTER COLUMN host DROP DEFAULT,
                                     ALTER COLUMN host_url DROP DEFAULT;
                 ALTER TABLE reviews DROP CONSTRAINT {OLD_UNIQUE};
                 ALTER TABLE reviews ADD CONSTRAINT {NEW_UNIQUE}
                     UNIQUE (project_id, repo_owner, repo_name, pr_number, round, host, host_url);
                 DROP INDEX idx_reviews_project_repo_pr;
                 CREATE INDEX idx_reviews_project_repo_pr
                     ON reviews (project_id, host, host_url, repo_owner, repo_name, pr_number)"
            ))
            .await?;
        Ok(())
    }

    /// GitHub 以外のラウンドが残っていれば戻さない。列を落とすと GitHub のラウンドとして
    /// 読まれ、再度の up でも GitHub で埋まって元のホストが分からなくなる（重複も防げる）
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        let others: i64 = conn
            .query_one_raw(Statement::from_string(
                manager.get_database_backend(),
                "SELECT count(*) AS n FROM reviews WHERE host NOT IN ('github', '')",
            ))
            .await?
            .ok_or_else(|| DbErr::Custom("reviews の件数が返らない".into()))?
            .try_get("", "n")?;
        if others > 0 {
            return Err(DbErr::Custom(format!(
                "reviews に GitHub 以外のラウンドが {others} 件あるので戻せない。\
                 Forgejo のラウンド（host <> 'github' かつ host <> ''）を消してから down する"
            )));
        }
        conn.execute_unprepared(&format!(
            "DROP INDEX idx_reviews_project_repo_pr;
             ALTER TABLE reviews DROP CONSTRAINT {NEW_UNIQUE};
             ALTER TABLE reviews DROP COLUMN host, DROP COLUMN host_url;
             ALTER TABLE reviews ADD CONSTRAINT {OLD_UNIQUE}
                 UNIQUE (project_id, repo_owner, repo_name, pr_number, round);
             CREATE INDEX idx_reviews_project_repo_pr
                 ON reviews (project_id, repo_owner, repo_name, pr_number)"
        ))
        .await?;
        Ok(())
    }
}
