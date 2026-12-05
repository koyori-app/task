//! 高頻度クエリに合うセカンダリインデックス（TASK-643）。
//! すべて非 UNIQUE の B-tree。SeaORM の `sync()` と衝突する部分 UNIQUE は作らない。
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::ConnectionTrait;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// (名前, 定義)。down はここに並べたものだけを消す
const INDEXES: [(&str, &str); 8] = [
    (
        "idx_task_assignees_user",
        "task_assignees (user_id, task_id)",
    ),
    (
        "idx_project_members_user",
        "project_members (user_id, project_id)",
    ),
    (
        "idx_tasks_project_created",
        "tasks (project_id, created_at DESC, id DESC) WHERE deleted_at IS NULL AND is_archived = false",
    ),
    (
        "idx_tasks_project_updated",
        "tasks (project_id, updated_at DESC, id DESC) WHERE deleted_at IS NULL AND is_archived = false",
    ),
    ("idx_drive_folders_parent", "drive_folders (parent_id)"),
    ("idx_drive_files_folder", "drive_files (folder_id)"),
    (
        "idx_drive_folder_shares_folder_user",
        "drive_folder_shares (folder_id, shared_with_user_id)",
    ),
    ("idx_tenants_owner", "tenants (owner_id)"),
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        for (name, definition) in INDEXES {
            conn.execute_unprepared(&format!(
                "CREATE INDEX IF NOT EXISTS {name} ON {definition}"
            ))
            .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        for (name, _) in INDEXES {
            conn.execute_unprepared(&format!("DROP INDEX IF EXISTS {name}"))
                .await?;
        }
        Ok(())
    }
}
