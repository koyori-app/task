use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// ドキュメントの共同編集の状態と変更履歴（docs/dev/design/document-collab.md）。
///
/// - `drive_file_revisions`: 本文の版。ファイルへ書くたびに残す
/// - `drive_file_collab`: 共同編集中の Yjs の状態（1 ファイル 1 行）
/// - `drive_file_collab_updates`: まだ状態へ畳んでいない Yjs の更新
///
/// 削除は FK の CASCADE に任せる。新しいバックエンドをマイグレーションより先に起動すると
/// SeaORM の `sync()` が表を作るので、`IF NOT EXISTS` で受ける。
#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        conn.execute_unprepared(
            r#"
            CREATE TABLE IF NOT EXISTS drive_file_revisions (
                id         UUID PRIMARY KEY,
                file_id    UUID NOT NULL REFERENCES drive_files(id) ON DELETE CASCADE,
                body       TEXT NOT NULL,
                editor_ids JSONB NOT NULL,
                created_at TIMESTAMPTZ NOT NULL,
                updated_at TIMESTAMPTZ NOT NULL
            )
        "#,
        )
        .await?;
        conn.execute_unprepared(
            "CREATE INDEX IF NOT EXISTS idx_drive_file_revisions_file_id_created_at
                 ON drive_file_revisions (file_id, created_at);",
        )
        .await?;
        conn.execute_unprepared(
            r#"
            CREATE TABLE IF NOT EXISTS drive_file_collab (
                file_id       UUID PRIMARY KEY REFERENCES drive_files(id) ON DELETE CASCADE,
                epoch         UUID NOT NULL,
                schema        INTEGER NOT NULL,
                state         BYTEA NOT NULL,
                seq           BIGINT NOT NULL DEFAULT 0,
                flushed_seq   BIGINT NOT NULL DEFAULT 0,
                pending_bytes BIGINT NOT NULL DEFAULT 0,
                editor_ids    JSONB NOT NULL DEFAULT '[]',
                revision_id   UUID NULL REFERENCES drive_file_revisions(id) ON DELETE SET NULL,
                created_at    TIMESTAMPTZ NOT NULL,
                updated_at    TIMESTAMPTZ NOT NULL
            )
        "#,
        )
        .await?;
        conn.execute_unprepared(
            r#"
            CREATE TABLE IF NOT EXISTS drive_file_collab_updates (
                file_id UUID NOT NULL REFERENCES drive_file_collab(file_id) ON DELETE CASCADE,
                seq     BIGINT NOT NULL,
                update  BYTEA NOT NULL,
                PRIMARY KEY (file_id, seq)
            )
        "#,
        )
        .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "DROP TABLE IF EXISTS drive_file_collab_updates;
                 DROP TABLE IF EXISTS drive_file_collab;
                 DROP TABLE IF EXISTS drive_file_revisions;",
            )
            .await?;
        Ok(())
    }
}
