//! PR の実装対象を、そのプロジェクトの作業中・レビュー待ちへ進める。
//! 呼び出し側の PR ロック・トランザクション内で実行する。

use super::pull_requests::{PullRequestRole, pull_request_role};
use entity::{project_statuses, tasks};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseTransaction,
    EntityTrait, FromQueryResult, QueryFilter, QueryOrder, QuerySelect, Statement, prelude::Uuid,
    sea_query::LockType,
};

#[derive(FromQueryResult)]
struct Target {
    id: Uuid,
    key: String,
    seq_id: i32,
    sources: String,
    closes: bool,
    role_override: Option<String>,
}

pub async fn advance_implementation_tasks(
    txn: &DatabaseTransaction,
    pull_request_id: Uuid,
    tenant_id: Uuid,
    title: &str,
    target_status: project_statuses::Column,
) -> Result<(), anyhow::Error> {
    let targets = Target::find_by_statement(Statement::from_sql_and_values(
        txn.get_database_backend(),
        "SELECT t.id, p.key, t.seq_id, string_agg(l.source, ',' ORDER BY l.source) AS sources,
                bool_or(l.closes) AS closes, r.role AS role_override
         FROM forge_pull_request_links l
         JOIN tasks t ON t.id = l.task_id
         JOIN projects p ON p.id = t.project_id
         LEFT JOIN forge_pull_request_roles r ON r.pull_request_id = l.pull_request_id AND r.task_id = t.id
         WHERE l.pull_request_id = $1 AND p.tenant_id = $2
           AND t.deleted_at IS NULL AND t.is_archived = false
         GROUP BY t.id, p.key, r.role ORDER BY t.id",
        [pull_request_id.into(), tenant_id.into()],
    )).all(txn).await?;
    for target in targets {
        let sources = target
            .sources
            .split(',')
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if pull_request_role(
            title,
            &sources,
            target.closes,
            &target.key,
            target.seq_id,
            target
                .role_override
                .as_deref()
                .and_then(PullRequestRole::parse),
        ) != PullRequestRole::Implementation
        {
            continue;
        }
        let Some(task) = tasks::Entity::find_by_id(target.id)
            .filter(tasks::Column::DeletedAt.is_null())
            .filter(tasks::Column::IsArchived.eq(false))
            .lock(LockType::Update)
            .one(txn)
            .await?
        else {
            continue;
        };
        let Some(review) = project_statuses::Entity::find()
            .filter(project_statuses::Column::ProjectId.eq(task.project_id))
            .filter(target_status.eq(true))
            .filter(project_statuses::Column::IsDoneState.eq(false))
            .order_by_asc(project_statuses::Column::Position)
            .one(txn)
            .await?
        else {
            continue;
        };
        let Some(current) = project_statuses::Entity::find_by_id(task.status_id)
            .one(txn)
            .await?
        else {
            continue;
        };
        if current.is_done_state || current.id == review.id || current.position >= review.position {
            continue;
        }
        let task_id = task.id;
        let project_id = task.project_id;
        let mut active: tasks::ActiveModel = task.into();
        active.status_id = Set(review.id);
        active.updated_at = Set(chrono::Utc::now().into());
        active.update(txn).await?;
        crate::task_activities::record_activity(
            txn,
            task_id,
            None,
            "status_changed",
            serde_json::json!({"from": current.name, "to": review.name}),
        )
        .await?;
        crate::notifications::notify_status_changed(
            txn,
            project_id,
            task_id,
            None,
            &current.name,
            &review.name,
        )
        .await?;
    }
    Ok(())
}
