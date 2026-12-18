//! PAT のプロジェクトの制限を、`personal_tokens.allowed_project_ids`（`jsonb`）から
//! `personal_tokens.project_restricted` と結合表 `personal_token_projects` へ移す。
//!
//! - 配列だった列は `project_restricted = true` になり、今あるプロジェクトだけが行になる（重複は落ちる）。
//!   消えたプロジェクトの id は行にならないが、制限は残るので届く範囲は広がらない
//! - NULL と JSON の `null` は今と同じく制限なし
//! - 配列でも NULL でもない値や、UUID でない要素があれば、何も書かずに止まる
//!
//! `down` は、消えたプロジェクトの id と要素の順を戻さない（`project_id` の昇順の配列になる）。

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, Statement};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();

        // 検査が先。配列でない値に jsonb_array_elements を当てるとエラーになるので CASE で分ける
        let broken: Vec<String> = db
            .query_all_raw(Statement::from_string(
                manager.get_database_backend(),
                "SELECT id::text AS id FROM personal_tokens
                  WHERE CASE jsonb_typeof(allowed_project_ids)
                          WHEN 'array' THEN EXISTS (
                            SELECT 1 FROM jsonb_array_elements(allowed_project_ids) e
                             WHERE jsonb_typeof(e) <> 'string'
                                OR (e #>> '{}') !~ '^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$')
                          WHEN 'null' THEN false
                          ELSE allowed_project_ids IS NOT NULL END
                  ORDER BY 1 LIMIT 20",
            ))
            .await?
            .into_iter()
            .map(|row| row.try_get("", "id"))
            .collect::<Result<_, _>>()?;
        if !broken.is_empty() {
            return Err(DbErr::Custom(format!(
                "allowed_project_ids が UUID の配列でない PAT がある（token_id: {}）。\
                 値を直すかトークンを消してから、up を流し直す",
                broken.join(", ")
            )));
        }

        db.execute_unprepared(
            "ALTER TABLE personal_tokens ADD COLUMN project_restricted boolean DEFAULT false NOT NULL;
             CREATE TABLE personal_token_projects (
                 token_id uuid NOT NULL,
                 project_id uuid NOT NULL,
                 CONSTRAINT personal_token_projects_pkey PRIMARY KEY (token_id, project_id),
                 CONSTRAINT personal_token_projects_token_id_fkey
                     FOREIGN KEY (token_id) REFERENCES personal_tokens(id) ON DELETE CASCADE,
                 CONSTRAINT personal_token_projects_project_id_fkey
                     FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE
             );
             CREATE INDEX idx_personal_token_projects_project
                 ON personal_token_projects USING btree (project_id);
             UPDATE personal_tokens SET project_restricted = true
              WHERE jsonb_typeof(allowed_project_ids) = 'array';
             INSERT INTO personal_token_projects (token_id, project_id)
               SELECT DISTINCT t.id, p.id
                 FROM personal_tokens t
                CROSS JOIN LATERAL jsonb_array_elements_text(t.allowed_project_ids) e
                 JOIN projects p ON p.id = e::uuid
                WHERE t.project_restricted;
             ALTER TABLE personal_tokens DROP COLUMN allowed_project_ids;",
        )
        .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE personal_tokens ADD COLUMN allowed_project_ids jsonb;
                 UPDATE personal_tokens t SET allowed_project_ids = COALESCE(
                     (SELECT jsonb_agg(b.project_id ORDER BY b.project_id)
                        FROM personal_token_projects b WHERE b.token_id = t.id), '[]'::jsonb)
                  WHERE t.project_restricted;
                 DROP TABLE personal_token_projects;
                 ALTER TABLE personal_tokens DROP COLUMN project_restricted;",
            )
            .await?;
        Ok(())
    }
}
