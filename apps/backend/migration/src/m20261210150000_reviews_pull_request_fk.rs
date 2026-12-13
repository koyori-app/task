//! `reviews` を `forge_pull_requests` に FK（`pull_request_id`）でつなぎ、PR を値で指す列と
//! PR 情報の控え（題・作者・head）を消す。
//!
//! 既存のラウンドは消さない。ラウンドの 5 つの値（`project_id` と `host`・`host_url`・`repo_owner`・
//! `repo_name`）からリポジトリの行を、PR 番号を足した 6 つの値から PR 行を足し、各ラウンドをそれへ結ぶ。
//! 連携の無いラウンド（4 列とも空文字）は、空のリポジトリの行に属す PR 行を指す。
//! 題・作者・head の控えは PR 行へ写す。`pr_author` が兼ねていた「作者への通知の判定が済んだ」印は
//! `author_notified_at` に分ける。

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "INSERT INTO forge_repositories (id, project_id, host, host_url, owner, name)
                 SELECT gen_random_uuid(), s.* FROM (
                     SELECT DISTINCT project_id, host, host_url, repo_owner, repo_name FROM reviews) s
                 ON CONFLICT (project_id, host, host_url, owner, name) DO NOTHING;

                 -- 起票で作る PR 行と同じ形（state は unknown、html_url は空）
                 INSERT INTO forge_pull_requests (id, project_id, repository_id, number, title, author_handle,
                                                  state, html_url, commits_complete, created_at, updated_at)
                 SELECT gen_random_uuid(), s.project_id, fr.id, s.pr_number, '', '', 'unknown', '', false,
                        now(), now()
                   FROM (SELECT DISTINCT project_id, host, host_url, repo_owner, repo_name, pr_number
                           FROM reviews) s
                   JOIN forge_repositories fr
                     ON fr.project_id = s.project_id AND fr.host = s.host AND fr.host_url = s.host_url
                    AND fr.owner = s.repo_owner AND fr.name = s.repo_name
                 ON CONFLICT (repository_id, number) DO NOTHING;

                 -- ON DELETE は書かない（NO ACTION）。プロジェクトの削除は reviews と PR 行の両方の
                 -- CASCADE が 1 文で走り、NO ACTION は文の終わりに検査するので順に依らない
                 ALTER TABLE reviews
                     ADD COLUMN pull_request_id UUID REFERENCES forge_pull_requests(id),
                     ADD COLUMN author_notified_at TIMESTAMPTZ;

                 UPDATE reviews r
                    SET pull_request_id = p.id,
                        author_notified_at = CASE WHEN r.pr_author IS NOT NULL THEN now() END
                   FROM forge_pull_requests p
                   JOIN forge_repositories fr ON fr.id = p.repository_id
                  WHERE fr.project_id = r.project_id AND fr.host = r.host AND fr.host_url = r.host_url
                    AND fr.owner = r.repo_owner AND fr.name = r.repo_name AND p.number = r.pr_number;

                 -- 題と作者は PR 行が空のときだけ写す（round が新しい順で最初の非 NULL）。
                 -- head は確認時刻が最も新しい控えを、PR 行に head が無いか、PR 行の updated_at より
                 -- 後に確かめたときだけ写し、updated_at を確認時刻にする
                 UPDATE forge_pull_requests p
                    SET title = CASE WHEN p.title = '' THEN COALESCE(m.title, '') ELSE p.title END,
                        author_handle = CASE WHEN p.author_handle = '' THEN COALESCE(m.author, '')
                                             ELSE p.author_handle END,
                        head_sha = CASE WHEN m.take THEN m.head_sha ELSE p.head_sha END,
                        updated_at = CASE WHEN m.take THEN m.checked_at ELSE p.updated_at END
                   FROM (SELECT a.*, a.head_sha IS NOT NULL AND a.checked_at IS NOT NULL
                                     AND (q.head_sha IS NULL OR a.checked_at > q.updated_at) AS take
                           FROM (SELECT pull_request_id,
                                        (array_agg(pr_title ORDER BY round DESC)
                                             FILTER (WHERE pr_title IS NOT NULL))[1] AS title,
                                        (array_agg(pr_author ORDER BY round DESC)
                                             FILTER (WHERE pr_author IS NOT NULL))[1] AS author,
                                        (array_agg(pr_head_sha ORDER BY pr_head_checked_at DESC)
                                             FILTER (WHERE pr_head_sha IS NOT NULL
                                                       AND pr_head_checked_at IS NOT NULL))[1] AS head_sha,
                                        max(pr_head_checked_at) FILTER (WHERE pr_head_sha IS NOT NULL)
                                            AS checked_at
                                   FROM reviews GROUP BY pull_request_id) a
                           JOIN forge_pull_requests q ON q.id = a.pull_request_id) m
                  WHERE m.pull_request_id = p.id;

                 ALTER TABLE reviews
                     ALTER COLUMN pull_request_id SET NOT NULL,
                     DROP CONSTRAINT reviews_project_repo_pr_round_host_key,
                     DROP COLUMN integration_id, DROP COLUMN repo_owner, DROP COLUMN repo_name,
                     DROP COLUMN pr_number, DROP COLUMN pr_title, DROP COLUMN pr_author,
                     DROP COLUMN pr_head_sha, DROP COLUMN pr_head_checked_at,
                     DROP COLUMN host, DROP COLUMN host_url,
                     ADD CONSTRAINT uq_reviews_round UNIQUE (pull_request_id, round);
                 CREATE INDEX idx_reviews_project ON reviews (project_id);",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 戻さないもの
        // - 列の並び順（戻した列は表の末尾に付く）
        // - ラウンドごとに違っていた題・作者・head（PR 行の今の値で埋める）
        // - up が足した PR 行とリポジトリの行（残す。起票で作った行と同じ形）
        // integration_id は、今の連携行がそのリポジトリを指していれば入れ、無ければ NULL
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE reviews
                     ADD COLUMN integration_id UUID REFERENCES forge_integrations(id) ON DELETE SET NULL,
                     ADD COLUMN repo_owner VARCHAR NOT NULL DEFAULT '',
                     ADD COLUMN repo_name VARCHAR NOT NULL DEFAULT '',
                     ADD COLUMN pr_number INTEGER,
                     ADD COLUMN pr_title VARCHAR, ADD COLUMN pr_author VARCHAR,
                     ADD COLUMN pr_head_sha VARCHAR, ADD COLUMN pr_head_checked_at TIMESTAMPTZ,
                     ADD COLUMN host VARCHAR, ADD COLUMN host_url VARCHAR;
                 UPDATE reviews r
                    SET repo_owner = fr.owner, repo_name = fr.name, host = fr.host, host_url = fr.host_url,
                        pr_number = p.number,
                        pr_title = NULLIF(p.title, ''),
                        pr_author = CASE WHEN r.author_notified_at IS NOT NULL
                                         THEN NULLIF(p.author_handle, '') END,
                        pr_head_sha = p.head_sha,
                        pr_head_checked_at = CASE WHEN p.head_sha IS NOT NULL THEN p.updated_at END,
                        integration_id = (SELECT i.id FROM forge_integrations i
                                           WHERE i.repository_id = p.repository_id)
                   FROM forge_pull_requests p JOIN forge_repositories fr ON fr.id = p.repository_id
                  WHERE p.id = r.pull_request_id;
                 DROP INDEX idx_reviews_project;
                 ALTER TABLE reviews
                     ALTER COLUMN pr_number SET NOT NULL,
                     ALTER COLUMN host SET NOT NULL, ALTER COLUMN host_url SET NOT NULL,
                     DROP CONSTRAINT uq_reviews_round,
                     DROP COLUMN pull_request_id, DROP COLUMN author_notified_at,
                     ADD CONSTRAINT reviews_project_repo_pr_round_host_key
                         UNIQUE (project_id, repo_owner, repo_name, pr_number, round, host, host_url);
                 CREATE INDEX idx_reviews_project_repo_pr
                     ON reviews (project_id, host, host_url, repo_owner, repo_name, pr_number);",
            )
            .await?;
        Ok(())
    }
}
