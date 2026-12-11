//! タスクの添付一覧。添付一覧 API とタスク詳細の応答で共有する。

use std::collections::HashMap;

use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder, prelude::Uuid};

use crate::error::AppError;
use entity::{drive_files, task_attachments};
use payload::task_extensions::TaskAttachmentResponse;

/// タスクの添付を新しい順に返す（Drive ファイルの行との JOIN 1 回）。
pub async fn list_for_task<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
) -> Result<Vec<TaskAttachmentResponse>, AppError> {
    Ok(list_for_tasks(db, &[task_id])
        .await?
        .remove(&task_id)
        .unwrap_or_default())
}

/// 複数タスクの添付を、JOIN 1 回でまとめて引く。返すのはタスク id ごとの新しい順の一覧。
/// 添付の無いタスクは空の一覧になる。タスクが 0 件なら問い合わせない。
pub async fn list_for_tasks<C: ConnectionTrait>(
    db: &C,
    task_ids: &[Uuid],
) -> Result<HashMap<Uuid, Vec<TaskAttachmentResponse>>, AppError> {
    if task_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = task_attachments::Entity::find()
        .filter(task_attachments::Column::TaskId.is_in(task_ids.iter().copied()))
        .order_by_desc(task_attachments::Column::CreatedAt)
        .find_also_related(drive_files::Entity)
        .all(db)
        .await?;
    // 全体が新しい順に届くので、タスクごとに振り分けても各タスクの中の順は保たれる
    let mut by_task: HashMap<Uuid, Vec<TaskAttachmentResponse>> =
        task_ids.iter().map(|id| (*id, Vec::new())).collect();
    for (row, file) in rows {
        let file = file.ok_or(AppError::NotFound)?;
        by_task
            .entry(row.task_id)
            .or_default()
            .push(TaskAttachmentResponse::from_parts(row, file));
    }
    Ok(by_task)
}
