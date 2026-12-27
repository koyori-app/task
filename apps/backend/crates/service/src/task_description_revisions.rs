//! タスクの説明文の変更履歴（版）。説明文を書き換えるのと同じトランザクションで残す。
//! 規則は docs/dev/features/tasks/1.core.md の「説明文」。

use crate::db_handle::DbConn;
use chrono::Utc;
use sea_orm::{
    ActiveModelTrait,
    ActiveValue::Set,
    ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, FromQueryResult, QueryFilter,
    QueryOrder, QuerySelect, TransactionTrait,
    prelude::{DateTimeWithTimeZone, Uuid},
    sea_query::LockType,
};

use crate::audit::AuditOrigin;
use crate::error::AppError;
use crate::events::task::{TaskEvent, TaskEventContext, dispatch};
use crate::project_members::project_admin_ground;
use entity::{task_description_revisions, tasks};

/// 1 タスクに残す版の上限。越えたら古い順に消す
pub const MAX_REVISIONS: u64 = 100;

/// 一覧用（本文を読まない）
#[derive(Debug, Clone, FromQueryResult)]
pub struct RevisionMeta {
    pub id: Uuid,
    pub created_at: DateTimeWithTimeZone,
    pub editor_id: Option<Uuid>,
}

async fn insert<C: ConnectionTrait>(
    txn: &C,
    task_id: Uuid,
    body: &str,
    editor: Option<Uuid>,
    at: DateTimeWithTimeZone,
) -> Result<(), AppError> {
    task_description_revisions::ActiveModel {
        id: Set(Uuid::new_v4()),
        task_id: Set(task_id),
        body: Set(body.to_string()),
        editor_id: Set(editor),
        created_at: Set(at),
    }
    .insert(txn)
    .await?;
    Ok(())
}

/// 最新の版（`created_at DESC, id DESC` の先頭）
async fn latest<C: ConnectionTrait>(
    conn: &C,
    task_id: Uuid,
) -> Result<Option<task_description_revisions::Model>, AppError> {
    Ok(task_description_revisions::Entity::find()
        .filter(task_description_revisions::Column::TaskId.eq(task_id))
        .order_by_desc(task_description_revisions::Column::CreatedAt)
        .order_by_desc(task_description_revisions::Column::Id)
        .one(conn)
        .await?)
}

/// 説明文の書き換えを版に残す。タスク行を書き換えるトランザクションの中から呼ぶ。
///
/// 説明文が変わらなければ何もしない（NULL と空文字は同じ）。最新の版が書き換え前の本文と
/// 違えば（版が無い場合を含む）、先に書き換え前の本文を編集者なし・`before_at` で版にする。
pub async fn record<C: ConnectionTrait>(
    txn: &C,
    task_id: Uuid,
    before: Option<&str>,
    before_at: DateTimeWithTimeZone,
    after: Option<&str>,
    editor: Option<Uuid>,
) -> Result<(), AppError> {
    let before = before.unwrap_or("");
    let after = after.unwrap_or("");
    if before == after {
        return Ok(());
    }
    if latest(txn, task_id)
        .await?
        .is_none_or(|rev| rev.body != before)
    {
        insert(txn, task_id, before, None, before_at).await?;
    }
    insert(txn, task_id, after, editor, Utc::now().into()).await?;
    prune(txn, task_id).await
}

async fn prune<C: ConnectionTrait>(txn: &C, task_id: Uuid) -> Result<(), AppError> {
    let stale: Vec<Uuid> = task_description_revisions::Entity::find()
        .select_only()
        .column(task_description_revisions::Column::Id)
        .filter(task_description_revisions::Column::TaskId.eq(task_id))
        .order_by_desc(task_description_revisions::Column::CreatedAt)
        .order_by_desc(task_description_revisions::Column::Id)
        .offset(MAX_REVISIONS)
        .into_tuple()
        .all(txn)
        .await?;
    if !stale.is_empty() {
        task_description_revisions::Entity::delete_many()
            .filter(task_description_revisions::Column::Id.is_in(stale))
            .exec(txn)
            .await?;
    }
    Ok(())
}

/// 新しい順
pub async fn list<C: DbConn>(conn: &C, task_id: Uuid) -> Result<Vec<RevisionMeta>, AppError> {
    let conn = conn.conn();
    Ok(task_description_revisions::Entity::find()
        .select_only()
        .column(task_description_revisions::Column::Id)
        .column(task_description_revisions::Column::CreatedAt)
        .column(task_description_revisions::Column::EditorId)
        .filter(task_description_revisions::Column::TaskId.eq(task_id))
        .order_by_desc(task_description_revisions::Column::CreatedAt)
        .order_by_desc(task_description_revisions::Column::Id)
        .limit(MAX_REVISIONS)
        .into_model::<RevisionMeta>()
        .all(conn)
        .await?)
}

pub async fn get<C: DbConn>(
    conn: &C,
    task_id: Uuid,
    revision_id: Uuid,
) -> Result<Option<task_description_revisions::Model>, AppError> {
    let conn = conn.conn();
    Ok(task_description_revisions::Entity::find_by_id(revision_id)
        .filter(task_description_revisions::Column::TaskId.eq(task_id))
        .one(conn)
        .await?)
}

/// 版を 1 つ消す。最新の版は現在の説明文と同じなので消さない（`ConflictDetail`）。
///
/// 呼び出し側はタスク行を `FOR NO KEY UPDATE` で取ったトランザクションを渡す。`record` と直列にして、
/// 最新の判定が版の追加とずれないようにするため。
pub async fn delete<C: ConnectionTrait>(
    txn: &C,
    task_id: Uuid,
    revision_id: Uuid,
) -> Result<(), AppError> {
    if latest(txn, task_id)
        .await?
        .is_some_and(|rev| rev.id == revision_id)
    {
        return Err(AppError::ConflictDetail(
            "現在の説明と同じ最新の版は削除できません".into(),
        ));
    }
    let result = task_description_revisions::Entity::delete_many()
        .filter(task_description_revisions::Column::Id.eq(revision_id))
        .filter(task_description_revisions::Column::TaskId.eq(task_id))
        .exec(txn)
        .await?;
    if result.rows_affected == 0 {
        return Err(AppError::NotFound);
    }
    Ok(())
}

/// 版を履歴から消し、活動と監査を同じトランザクションで残す。
/// 版の編集者本人か、プロジェクトを管理できる人だけが消せる（`Forbidden`）。
#[allow(clippy::too_many_arguments)]
pub async fn delete_revision(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: Uuid,
    project_id: Uuid,
    task_id: Uuid,
    revision_id: Uuid,
    actor_id: Uuid,
    origin: AuditOrigin,
) -> Result<(), AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    // 操作者の行はタスク行より先に取る（強制削除の「利用者の行 → タスク行」と同じ向き）
    crate::user_guard::ensure_active_actor(&txn, actor_id).await?;
    // update_task と同じくタスク行だけを取り、版の追加と最新の判定を直列にする
    let task = tasks::Entity::find_by_id(task_id)
        .filter(tasks::Column::ProjectId.eq(project_id))
        .filter(tasks::Column::DeletedAt.is_null())
        .lock(LockType::NoKeyUpdate)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    let revision = get(&txn, task.id, revision_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if revision.editor_id != Some(actor_id)
        && project_admin_ground(&txn, tenant_id, project_id, actor_id)
            .await?
            .is_none()
    {
        return Err(AppError::Forbidden);
    }
    delete(&txn, task.id, revision_id).await?;
    // 消した本文は記録に写さない（写すとそこから読めてしまう）
    let ctx = TaskEventContext {
        project_id,
        task_id: task.id,
        actor_id: Some(actor_id),
        notify: true,
    };
    let event = TaskEvent::DescriptionRevisionDeleted {
        revision_id: revision.id,
        revision_created_at: revision.created_at,
        revision_editor_id: revision.editor_id,
    };
    dispatch(&txn, &ctx, event).await?;
    crate::audit::record(
        &txn,
        actor_id,
        "task.description_revision.delete",
        "task_description_revision",
        &revision.id.to_string(),
        Some(tenant_id),
        Some(serde_json::json!({
            "tenant_id": tenant_id,
            "task_id": task.id,
            "project_id": project_id,
            "revision_created_at": revision.created_at,
            "revision_editor_id": revision.editor_id,
        })),
        origin,
    )
    .await?;
    txn.commit().await?;
    Ok(())
}
