//! ステータスの bool 5 列を、区分 `category` と、プロジェクトが持つ既定の参照に置き換える。
//!
//! - `project_statuses.category` は `todo`・`in_progress`・`review`・`done` のどれか
//! - `projects.default_status_id`・`default_done_status_id` は、同じプロジェクトのステータスを指す
//!
//! 旗が矛盾した行は `done` > `review` > `in_progress` の順で 1 つに寄せる（完了かどうかを変えない）。
//! 既定が 2 行以上あるプロジェクトは並び順が先の行を、既定の完了は旧い読み手と同じ
//! （`is_default_done` の完了、無ければ並び順が先の完了）行を指す。無ければ NULL。
//!
//! `down` は、作業中・レビュー待ちの旗を区分ごとに並び順が最初の 1 行にだけ立てる（旧い版は
//! プロジェクト内で 1 つまでを前提にする）。同じ区分の 2 行目以降は旗の無いステータスへ戻る。

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::ConnectionTrait;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                r#"ALTER TABLE project_statuses ADD COLUMN category character varying NOT NULL DEFAULT 'todo'
                     CONSTRAINT project_statuses_category_check
                     CHECK (category IN ('todo', 'in_progress', 'review', 'done'));
                 UPDATE project_statuses SET category = CASE
                     WHEN is_done_state THEN 'done' WHEN is_review_state THEN 'review'
                     WHEN is_in_progress_state THEN 'in_progress' ELSE 'todo' END;
                 ALTER TABLE project_statuses ALTER COLUMN category DROP DEFAULT;
                 ALTER TABLE project_statuses
                     ADD CONSTRAINT project_statuses_project_id_id_key UNIQUE (project_id, id);
                 ALTER TABLE projects
                     ADD COLUMN default_status_id uuid, ADD COLUMN default_done_status_id uuid;
                 UPDATE projects p SET
                     default_status_id = (SELECT s.id FROM project_statuses s
                         WHERE s.project_id = p.id AND s.is_default
                         ORDER BY s."position", s.id LIMIT 1),
                     default_done_status_id = (SELECT s.id FROM project_statuses s
                         WHERE s.project_id = p.id AND s.is_done_state
                         ORDER BY s.is_default_done DESC, s."position", s.id LIMIT 1);
                 ALTER TABLE projects
                     ADD CONSTRAINT projects_default_status_fkey
                         FOREIGN KEY (id, default_status_id)
                         REFERENCES project_statuses (project_id, id),
                     ADD CONSTRAINT projects_default_done_status_fkey
                         FOREIGN KEY (id, default_done_status_id)
                         REFERENCES project_statuses (project_id, id);
                 ALTER TABLE project_statuses
                     DROP COLUMN is_default, DROP COLUMN is_done_state, DROP COLUMN is_default_done,
                     DROP COLUMN is_review_state, DROP COLUMN is_in_progress_state;"#,
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                r#"ALTER TABLE project_statuses
                     ADD COLUMN is_default boolean DEFAULT false NOT NULL,
                     ADD COLUMN is_done_state boolean DEFAULT false NOT NULL,
                     ADD COLUMN is_default_done boolean DEFAULT false NOT NULL,
                     ADD COLUMN is_review_state boolean DEFAULT false NOT NULL,
                     ADD COLUMN is_in_progress_state boolean DEFAULT false NOT NULL;
                 UPDATE project_statuses s SET
                     is_done_state = (s.category = 'done'),
                     is_default = (p.default_status_id IS NOT DISTINCT FROM s.id),
                     is_default_done = (p.default_done_status_id IS NOT DISTINCT FROM s.id)
                   FROM projects p WHERE p.id = s.project_id;
                 UPDATE project_statuses s SET
                     is_review_state = (s.category = 'review'),
                     is_in_progress_state = (s.category = 'in_progress')
                   WHERE s.id IN (SELECT DISTINCT ON (project_id, category) id
                                    FROM project_statuses
                                   WHERE category IN ('review', 'in_progress')
                                   ORDER BY project_id, category, "position", id);
                 ALTER TABLE projects
                     DROP CONSTRAINT projects_default_status_fkey,
                     DROP CONSTRAINT projects_default_done_status_fkey,
                     DROP COLUMN default_status_id,
                     DROP COLUMN default_done_status_id;
                 ALTER TABLE project_statuses
                     DROP CONSTRAINT project_statuses_project_id_id_key,
                     DROP COLUMN category;"#,
            )
            .await?;
        Ok(())
    }
}
