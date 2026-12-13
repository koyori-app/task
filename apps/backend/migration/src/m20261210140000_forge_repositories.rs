//! リポジトリを指す 4 列（`host`・`host_url`・`repo_owner`・`repo_name`）を `forge_repositories` に寄せ、
//! `forge_pull_requests`・`forge_commits`・`forge_branch_links`・`forge_integrations` は `repository_id` で指す。
//!
//! 既存の行は消さない。4 表の 5 つの値（`project_id` と 4 列）の和集合からリポジトリの行を作り、
//! 各行をそれへ結ぶ。`forge_integrations` は `host`・`host_url` を残す（CHECK と webhook の索引が使う）。

use sea_orm_migration::prelude::*;

const CHILDREN: [&str; 4] = [
    "forge_pull_requests",
    "forge_commits",
    "forge_branch_links",
    "forge_integrations",
];

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        db.execute_unprepared(
            "CREATE TABLE forge_repositories (
                 id         UUID PRIMARY KEY,
                 project_id UUID NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                 host       VARCHAR NOT NULL,
                 host_url   VARCHAR NOT NULL,
                 owner      VARCHAR NOT NULL,
                 name       VARCHAR NOT NULL,
                 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
                 CONSTRAINT uq_forge_repositories_project_repo
                     UNIQUE (project_id, host, host_url, owner, name)
             );
             CREATE INDEX idx_forge_repositories_repo
                 ON forge_repositories (host, host_url, owner, name);

             INSERT INTO forge_repositories (id, project_id, host, host_url, owner, name)
             SELECT gen_random_uuid(), s.* FROM (
                 SELECT project_id, host, host_url, repo_owner, repo_name FROM forge_integrations
                 UNION SELECT project_id, host, host_url, repo_owner, repo_name FROM forge_pull_requests
                 UNION SELECT project_id, host, host_url, repo_owner, repo_name FROM forge_commits
                 UNION SELECT project_id, host, host_url, repo_owner, repo_name FROM forge_branch_links) s;",
        )
        .await?;

        for table in CHILDREN {
            db.execute_unprepared(&format!(
                "ALTER TABLE {table} ADD COLUMN repository_id UUID
                     REFERENCES forge_repositories(id) ON DELETE CASCADE;
                 UPDATE {table} t SET repository_id = r.id FROM forge_repositories r
                  WHERE r.project_id = t.project_id AND r.host = t.host AND r.host_url = t.host_url
                    AND r.owner = t.repo_owner AND r.name = t.repo_name;"
            ))
            .await?;
        }

        db.execute_unprepared(
            "ALTER TABLE forge_pull_requests ALTER COLUMN repository_id SET NOT NULL,
                 DROP CONSTRAINT uq_forge_pull_requests_repo_number,
                 DROP COLUMN host, DROP COLUMN host_url, DROP COLUMN repo_owner, DROP COLUMN repo_name,
                 ADD CONSTRAINT uq_forge_pull_requests_repo_number UNIQUE (repository_id, number);
             ALTER TABLE forge_commits ALTER COLUMN repository_id SET NOT NULL,
                 DROP CONSTRAINT uq_forge_commits_repo_sha,
                 DROP COLUMN host, DROP COLUMN host_url, DROP COLUMN repo_owner, DROP COLUMN repo_name,
                 ADD CONSTRAINT uq_forge_commits_repo_sha UNIQUE (repository_id, sha);
             ALTER TABLE forge_branch_links ALTER COLUMN repository_id SET NOT NULL,
                 DROP CONSTRAINT uq_forge_branch_links_task_branch,
                 DROP COLUMN host, DROP COLUMN host_url, DROP COLUMN repo_owner, DROP COLUMN repo_name,
                 ADD CONSTRAINT uq_forge_branch_links_task_branch UNIQUE (task_id, repository_id, branch);
             DROP INDEX idx_forge_integrations_repo;
             ALTER TABLE forge_integrations ALTER COLUMN repository_id SET NOT NULL,
                 DROP COLUMN repo_owner, DROP COLUMN repo_name;
             CREATE INDEX idx_forge_integrations_repository ON forge_integrations (repository_id);",
        )
        .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        // 戻した列は表の末尾に付く（列の並び順は up の前に戻らない）
        for table in CHILDREN {
            let (add_host, set_host, host_not_null) = if table == "forge_integrations" {
                ("", "", "")
            } else {
                (
                    "ADD COLUMN host VARCHAR, ADD COLUMN host_url VARCHAR,",
                    "host = r.host, host_url = r.host_url,",
                    "ALTER COLUMN host SET NOT NULL, ALTER COLUMN host_url SET NOT NULL,",
                )
            };
            db.execute_unprepared(&format!(
                "ALTER TABLE {table} {add_host}
                     ADD COLUMN repo_owner VARCHAR, ADD COLUMN repo_name VARCHAR;
                 UPDATE {table} t SET {set_host} repo_owner = r.owner, repo_name = r.name
                   FROM forge_repositories r WHERE r.id = t.repository_id;
                 ALTER TABLE {table} {host_not_null}
                     ALTER COLUMN repo_owner SET NOT NULL, ALTER COLUMN repo_name SET NOT NULL;"
            ))
            .await?;
        }
        db.execute_unprepared(
            "ALTER TABLE forge_pull_requests DROP CONSTRAINT uq_forge_pull_requests_repo_number,
                 DROP COLUMN repository_id,
                 ADD CONSTRAINT uq_forge_pull_requests_repo_number
                     UNIQUE (project_id, host, host_url, repo_owner, repo_name, number);
             ALTER TABLE forge_commits DROP CONSTRAINT uq_forge_commits_repo_sha,
                 DROP COLUMN repository_id,
                 ADD CONSTRAINT uq_forge_commits_repo_sha
                     UNIQUE (project_id, host, host_url, repo_owner, repo_name, sha);
             ALTER TABLE forge_branch_links DROP CONSTRAINT uq_forge_branch_links_task_branch,
                 DROP COLUMN repository_id,
                 ADD CONSTRAINT uq_forge_branch_links_task_branch
                     UNIQUE (task_id, host, host_url, repo_owner, repo_name, branch);
             ALTER TABLE forge_integrations DROP COLUMN repository_id;
             CREATE INDEX idx_forge_integrations_repo
                 ON forge_integrations (host, host_url, repo_owner, repo_name);
             DROP TABLE forge_repositories;",
        )
        .await?;
        Ok(())
    }
}
