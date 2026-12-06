use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// タスクの説明文の変更履歴（版）。説明文を書き換えるたびに、書き換え後の全文を 1 行残す。
///
/// 削除は FK の CASCADE に任せる。新しいバックエンドをマイグレーションより先に起動すると
/// SeaORM の `sync()` が表を作るので、`IF NOT EXISTS` で受ける。
#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        conn.execute_unprepared(
            r#"
            CREATE TABLE IF NOT EXISTS task_description_revisions (
                id         UUID PRIMARY KEY,
                task_id    UUID NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
                body       TEXT NOT NULL,
                editor_id  UUID NULL REFERENCES users(id) ON DELETE SET NULL,
                created_at TIMESTAMPTZ NOT NULL
            )
        "#,
        )
        .await?;
        conn.execute_unprepared(
            "CREATE INDEX IF NOT EXISTS idx_task_description_revisions_task_id_created_at
                 ON task_description_revisions (task_id, created_at);",
        )
        .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP TABLE IF EXISTS task_description_revisions;")
            .await?;
        Ok(())
    }
}
