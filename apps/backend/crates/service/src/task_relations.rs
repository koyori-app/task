//! タスクの依存関係（一覧・追加・削除）。

use crate::db_handle::DbConn;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection,
    EntityTrait, IsolationLevel, QueryFilter, QueryOrder, TransactionTrait, prelude::Uuid,
};
use std::collections::HashMap;

use common::db::is_postgres_unique_violation;
use common::error::AppError;
use entity::{task_relations, tasks};
use payload::tasks::{AddRelationRequest, RelationEntry, TaskRelationsResponse, TaskResponse};

use crate::events::task::{TaskEvent, TaskEventContext, dispatch};

fn event_ctx(project_id: Uuid, task_id: Uuid, actor_id: Uuid) -> TaskEventContext {
    TaskEventContext {
        project_id,
        task_id,
        actor_id: Some(actor_id),
        notify: true,
    }
}
use crate::tasks::resolve_task;

/// `blocker → blocked` を足すと循環になるか（`blocked` から依存を辿って `blocker` に届くか）。
/// 同じプロジェクトの削除されていないタスクだけを辿る。再帰 CTE 1 本で判定し、
/// UNION の重複除去が id 単位なので、既存の循環や菱形があっても止まる（TASK-647）。
async fn would_create_cycle<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    blocker: Uuid,
    blocked: Uuid,
) -> Result<bool, AppError> {
    let row = db
        .query_one_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            r#"WITH RECURSIVE reachable(id) AS (
                SELECT t.id FROM tasks t
                WHERE t.id = $3 AND t.project_id = $1 AND t.deleted_at IS NULL
                UNION
                SELECT n.id FROM reachable r
                JOIN task_relations rel ON rel.blocker_task_id = r.id
                JOIN tasks n ON n.id = rel.blocked_task_id
                    AND n.project_id = $1 AND n.deleted_at IS NULL
            )
            SELECT EXISTS (SELECT 1 FROM reachable WHERE id = $2) AS cycle"#,
            [project_id.into(), blocker.into(), blocked.into()],
        ))
        .await?
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!("cycle check returned no row")))?;
    Ok(row.try_get("", "cycle")?)
}

pub async fn list<C: DbConn>(
    db: &C,
    project_id: Uuid,
    task: &tasks::Model,
    read: &crate::access::ProjectRead,
) -> Result<TaskRelationsResponse, AppError> {
    let db = db.conn();
    let public = read.is_public();
    let parent = if let Some(parent_id) = task.parent_task_id {
        let mut q = tasks::Entity::find_by_id(parent_id)
            .filter(tasks::Column::ProjectId.eq(project_id))
            .filter(tasks::Column::DeletedAt.is_null());
        if public {
            q = q.filter(tasks::Column::MembersOnly.eq(false));
        }
        q.one(db).await?
    } else {
        None
    };

    let mut subtask_query = tasks::Entity::find()
        .filter(tasks::Column::ParentTaskId.eq(task.id))
        .filter(tasks::Column::DeletedAt.is_null());
    if public {
        subtask_query = subtask_query.filter(tasks::Column::MembersOnly.eq(false));
    }
    let subtasks = subtask_query
        .order_by_asc(tasks::Column::CreatedAt)
        .order_by_asc(tasks::Column::Id)
        .all(db)
        .await?;

    let blocks_rels = task_relations::Entity::find()
        .filter(task_relations::Column::BlockerTaskId.eq(task.id))
        .all(db)
        .await?;
    let blocked_ids: Vec<Uuid> = blocks_rels.iter().map(|r| r.blocked_task_id).collect();
    let blocked_models = if blocked_ids.is_empty() {
        vec![]
    } else {
        let mut q = tasks::Entity::find()
            .filter(tasks::Column::Id.is_in(blocked_ids))
            .filter(tasks::Column::ProjectId.eq(project_id))
            .filter(tasks::Column::DeletedAt.is_null());
        if public {
            q = q.filter(tasks::Column::MembersOnly.eq(false));
        }
        q.all(db).await?
    };
    let blocked_tasks: HashMap<Uuid, TaskResponse> =
        crate::task_responses::build_task_responses_read(db, blocked_models, read)
            .await?
            .into_iter()
            .map(|t| (t.id, t))
            .collect();
    let mut blocks: Vec<RelationEntry> = blocks_rels
        .into_iter()
        .filter_map(|rel| {
            blocked_tasks
                .get(&rel.blocked_task_id)
                .map(|t| RelationEntry {
                    relation_id: rel.id,
                    task: t.clone(),
                })
        })
        .collect();

    let blocked_rels = task_relations::Entity::find()
        .filter(task_relations::Column::BlockedTaskId.eq(task.id))
        .all(db)
        .await?;
    let blocker_ids: Vec<Uuid> = blocked_rels.iter().map(|r| r.blocker_task_id).collect();
    let blocker_models = if blocker_ids.is_empty() {
        vec![]
    } else {
        let mut q = tasks::Entity::find()
            .filter(tasks::Column::Id.is_in(blocker_ids))
            .filter(tasks::Column::ProjectId.eq(project_id))
            .filter(tasks::Column::DeletedAt.is_null());
        if public {
            q = q.filter(tasks::Column::MembersOnly.eq(false));
        }
        q.all(db).await?
    };
    let blocker_tasks: HashMap<Uuid, TaskResponse> =
        crate::task_responses::build_task_responses_read(db, blocker_models, read)
            .await?
            .into_iter()
            .map(|t| (t.id, t))
            .collect();
    let mut blocked_by: Vec<RelationEntry> = blocked_rels
        .into_iter()
        .filter_map(|rel| {
            blocker_tasks
                .get(&rel.blocker_task_id)
                .map(|t| RelationEntry {
                    relation_id: rel.id,
                    task: t.clone(),
                })
        })
        .collect();

    // 一覧の行の blockers（seq_id 昇順）とホバーカードの並びを揃える
    for entries in [&mut blocks, &mut blocked_by] {
        entries.sort_by(|a, b| {
            a.task
                .seq_id
                .cmp(&b.task.seq_id)
                .then(a.relation_id.cmp(&b.relation_id))
        });
    }

    let parent =
        crate::task_responses::build_task_responses_read(db, parent.into_iter().collect(), read)
            .await?
            .into_iter()
            .next();
    Ok(TaskRelationsResponse {
        parent,
        subtasks: crate::task_responses::build_task_responses_read(db, subtasks, read).await?,
        blocks,
        blocked_by,
    })
}

pub async fn add(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: Uuid,
    project_id: Uuid,
    task: &tasks::Model,
    actor_id: Uuid,
    payload: &AddRelationRequest,
) -> Result<task_relations::Model, AppError> {
    let db = db.conn();
    resolve_task(
        db,
        tenant_id,
        project_id,
        &payload.target_task_id.to_string(),
    )
    .await?;

    let (blocker, blocked) = match payload.relation_type.as_str() {
        "blocks" => (task.id, payload.target_task_id),
        "blocked_by" => (payload.target_task_id, task.id),
        _ => return Err(AppError::BadRequest),
    };

    // 逆向きの追加と重なると直列化の失敗になる。やり直すと相手の関係が見え、循環の 409 になる
    crate::projects::retry_serializable("add task relation", task.id, || {
        add_once(db, project_id, task, actor_id, payload, blocker, blocked)
    })
    .await
}

async fn add_once(
    db: &DatabaseConnection,
    project_id: Uuid,
    task: &tasks::Model,
    actor_id: Uuid,
    payload: &AddRelationRequest,
    blocker: Uuid,
    blocked: Uuid,
) -> Result<task_relations::Model, AppError> {
    // SERIALIZABLE: prevent concurrent inverse relations from bypassing cycle detection
    // (READ COMMITTED allows both T1/T2 to pass would_create_cycle before either commits).
    let txn = db
        .begin_with_config(Some(IsolationLevel::Serializable), None)
        .await?;
    if would_create_cycle(&txn, project_id, blocker, blocked).await? {
        return Err(AppError::Conflict);
    }

    let rel = match (task_relations::ActiveModel {
        id: Set(Uuid::new_v4()),
        blocker_task_id: Set(blocker),
        blocked_task_id: Set(blocked),
        created_at: Set(chrono::Utc::now().into()),
    }
    .insert(&txn)
    .await)
    {
        Ok(rel) => rel,
        Err(e) if is_postgres_unique_violation(&e) => return Err(AppError::Conflict),
        Err(e) => return Err(e.into()),
    };
    let target_task = tasks::Entity::find_by_id(payload.target_task_id)
        .filter(tasks::Column::ProjectId.eq(project_id))
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    let relation_type = if payload.relation_type == "blocked_by" {
        "blocks"
    } else {
        payload.relation_type.as_str()
    };
    let event = TaskEvent::RelationAdded {
        relation_type,
        target_seq_id: target_task.seq_id,
    };
    dispatch(&txn, &event_ctx(project_id, task.id, actor_id), event).await?;
    txn.commit().await?;
    Ok(rel)
}

pub async fn remove(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: Uuid,
    task: &tasks::Model,
    relation_id: Uuid,
    actor_id: Uuid,
) -> Result<(), AppError> {
    let db = db.conn();
    let rel = task_relations::Entity::find_by_id(relation_id)
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    if rel.blocker_task_id != task.id && rel.blocked_task_id != task.id {
        return Err(AppError::NotFound);
    }
    let other_task_id = if rel.blocker_task_id == task.id {
        rel.blocked_task_id
    } else {
        rel.blocker_task_id
    };
    let other_task = tasks::Entity::find_by_id(other_task_id)
        .filter(tasks::Column::ProjectId.eq(project_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    let relation_type = if rel.blocker_task_id == task.id {
        "blocks"
    } else {
        "blocked_by"
    };
    let txn = db.begin().await?;
    task_relations::Entity::delete_by_id(relation_id)
        .exec(&txn)
        .await?;
    let event = TaskEvent::RelationRemoved {
        relation_type,
        target_seq_id: other_task.seq_id,
    };
    dispatch(&txn, &event_ctx(project_id, task.id, actor_id), event).await?;
    txn.commit().await?;
    Ok(())
}
