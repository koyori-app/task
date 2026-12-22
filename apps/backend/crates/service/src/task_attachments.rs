//! タスクの添付一覧。添付一覧 API とタスク詳細の応答で共有する。

use crate::db_handle::DbConn;
use std::collections::HashMap;

use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter,
    QueryOrder, prelude::Uuid,
};

use crate::access::is_tenant_admin;
use crate::db::is_postgres_unique_violation;
use crate::error::AppError;
use entity::{drive_files, task_attachments};
use payload::task_extensions::TaskAttachmentResponse;

/// タスクの添付を新しい順に返す（Drive ファイルの行との JOIN 1 回）。
pub async fn list_for_task<C: DbConn>(
    db: &C,
    task_id: Uuid,
) -> Result<Vec<TaskAttachmentResponse>, AppError> {
    let db = db.conn();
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

/// Drive のファイルをタスクに添付する。先頭の bool は「新しく作った」
/// （true = 201、false = 本文由来を手動へ昇格 = 200）。
pub async fn attach<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    project_id: Uuid,
    task_id: Uuid,
    user_id: Uuid,
    drive_file_id: Uuid,
) -> Result<(bool, task_attachments::Model, drive_files::Model), AppError> {
    let db = db.conn();
    let file = drive_files::Entity::find_by_id(drive_file_id)
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;

    if file.tenant_id != tenant_id {
        return Err(AppError::Forbidden);
    }
    if let Some(pid) = file.project_id
        && pid != project_id
    {
        return Err(AppError::Forbidden);
    }

    let existing = task_attachments::Entity::find()
        .filter(task_attachments::Column::TaskId.eq(task_id))
        .filter(task_attachments::Column::DriveFileId.eq(drive_file_id))
        .one(db)
        .await?;

    let (created, model) = match existing {
        // 本文から付いた行は手動へ昇格する（本文から参照が消えても残したい意思を優先）。
        // 解除できるのは昇格させた人になる
        Some(row) if row.source == task_attachments::AttachmentSource::Body => {
            let promoted = task_attachments::Entity::update_many()
                .col_expr(
                    task_attachments::Column::Source,
                    Expr::value(task_attachments::AttachmentSource::Manual),
                )
                .col_expr(task_attachments::Column::CreatedBy, Expr::value(user_id))
                .filter(task_attachments::Column::Id.eq(row.id))
                .filter(
                    task_attachments::Column::Source.eq(task_attachments::AttachmentSource::Body),
                )
                .exec(db)
                .await?;
            // 本文の保存と競合して行が消えた・先に昇格された
            if promoted.rows_affected == 0 {
                return Err(AppError::Conflict);
            }
            let model = task_attachments::Model {
                source: task_attachments::AttachmentSource::Manual,
                created_by: user_id,
                ..row
            };
            (false, model)
        }
        Some(_) => return Err(AppError::Conflict),
        None => {
            let model = match (task_attachments::ActiveModel {
                id: Set(Uuid::new_v4()),
                task_id: Set(task_id),
                drive_file_id: Set(drive_file_id),
                created_by: Set(user_id),
                created_at: Set(chrono::Utc::now().into()),
                source: Set(task_attachments::AttachmentSource::Manual),
            })
            .insert(db)
            .await
            {
                Ok(model) => model,
                Err(e) if is_postgres_unique_violation(&e) => return Err(AppError::Conflict),
                Err(e) => return Err(e.into()),
            };
            (true, model)
        }
    };

    Ok((created, model, file))
}

/// 手動の添付を解除する。作成者かテナントのオーナー・`Admin` だけが解除できる。
pub async fn detach<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    task_id: Uuid,
    attachment_id: Uuid,
    user_id: Uuid,
) -> Result<(), AppError> {
    let db = db.conn();
    let attachment = task_attachments::Entity::find()
        .filter(task_attachments::Column::Id.eq(attachment_id))
        .filter(task_attachments::Column::TaskId.eq(task_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;

    // ここで消しても次の本文保存で付き直すので、本文側で外させる
    if attachment.source == task_attachments::AttachmentSource::Body {
        return Err(AppError::ConflictDetail(
            "本文から抽出した参照は解除できません。Drive ファイルの本文を編集して参照を外してください"
                .into(),
        ));
    }

    let admin = is_tenant_admin(db, tenant_id, user_id).await?;
    if attachment.created_by != user_id && !admin {
        return Err(AppError::Forbidden);
    }

    task_attachments::Entity::delete_by_id(attachment.id)
        .exec(db)
        .await?;
    Ok(())
}
