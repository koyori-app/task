//! 個人プロジェクト（Inbox）の用意と、自分に割り当てられたタスクの一覧。

use crate::db_handle::DbConn;
use std::collections::HashSet;

use chrono::{NaiveDate, Utc};
use sea_orm::{
    ActiveModelTrait,
    ActiveValue::Set,
    ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, FromQueryResult, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, Select, TransactionTrait,
    prelude::{DateTimeWithTimeZone, Uuid},
    sea_query::Expr,
};

use crate::access::visible_among_projects;
use crate::db::is_postgres_unique_violation;
use crate::error::AppError;
use entity::{
    drive_folders, project_members,
    project_statuses::{self, StatusCategory},
    project_task_counters, projects, tasks, users,
};
use payload::my_tasks::*;

fn personal_project_key(user_id: Uuid) -> String {
    let id_hex = user_id.simple().to_string().to_ascii_uppercase();
    format!("ME{}", &id_hex[..4])
}

async fn seed_personal_project_defaults<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    user_id: Uuid,
) -> Result<(), AppError> {
    let (todo_id, done_id) = (Uuid::new_v4(), Uuid::new_v4());
    for (id, name, color, position, category) in [
        (todo_id, "Todo", "#6b7280", 0, StatusCategory::Todo),
        (done_id, "Done", "#22c55e", 1, StatusCategory::Done),
    ] {
        project_statuses::ActiveModel {
            id: Set(id),
            project_id: Set(project_id),
            name: Set(name.into()),
            color: Set(color.into()),
            position: Set(position),
            category: Set(category),
            created_at: Set(Utc::now().into()),
        }
        .insert(db)
        .await?;
    }
    projects::Entity::update_many()
        .col_expr(projects::Column::DefaultStatusId, Expr::value(todo_id))
        .col_expr(projects::Column::DefaultDoneStatusId, Expr::value(done_id))
        .filter(projects::Column::Id.eq(project_id))
        .exec(db)
        .await?;

    project_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id),
        user_id: Set(user_id),
        role: Set(project_members::ProjectRole::Admin),
    }
    .insert(db)
    .await?;

    project_task_counters::ActiveModel {
        project_id: Set(project_id),
        last_seq: Set(0),
    }
    .insert(db)
    .await?;

    crate::task_types::seed_default_task_types(db, project_id).await?;

    Ok(())
}

/// 利用者の個人プロジェクトを返す。無ければ作る。
pub async fn get_or_create_personal_project(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: Uuid,
    user_id: Uuid,
) -> Result<projects::Model, AppError> {
    let db = db.conn();
    // BOT は個人用プロジェクトを持たない。持てば、その Admin として外の人を客分に招けてしまう。
    // BOT には無い資源なので 404 にする（既に行が在っても見せない）
    if users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .is_some_and(|user| user.is_bot())
    {
        return Err(AppError::NotFound);
    }
    if let Some(existing) = projects::Entity::find()
        .filter(projects::Column::TenantId.eq(tenant_id))
        .filter(projects::Column::PersonalOwnerId.eq(user_id))
        .one(db)
        .await?
    {
        return Ok(existing);
    }

    let user = users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;

    let mut key = personal_project_key(user_id);
    let name = format!("{}'s Inbox", user.username);

    loop {
        let txn = db.begin().await?;

        // txn 内で再確認（並行リクエストが先に作成した場合に対応）
        if let Some(existing) = projects::Entity::find()
            .filter(projects::Column::TenantId.eq(tenant_id))
            .filter(projects::Column::PersonalOwnerId.eq(user_id))
            .one(&txn)
            .await?
        {
            txn.commit().await?;
            return Ok(existing);
        }

        let project_id = Uuid::new_v4();
        let project = projects::ActiveModel {
            id: Set(project_id),
            name: Set(name.clone()),
            description: Set(String::new()),
            tenant_id: Set(tenant_id),
            icon_emoji: Set(None),
            icon_url: Set(None),
            icon_storage_key: Set(None),
            key: Set(key.clone()),
            personal_owner_id: Set(Some(user_id)),
            inherit_tenant_members: Set(true),
            default_status_id: Set(None),
            default_done_status_id: Set(None),
            is_public: Set(false),
            public_attachments: Set(false),
            public_reviews: Set(false),
            auto_progress_on_done: Set(false),
        };

        let model = match project.insert(&txn).await {
            Ok(model) => model,
            Err(e) if is_postgres_unique_violation(&e) => {
                txn.rollback().await?;
                // キーの衝突か、同時の作成による持ち主の重複（idx_projects_personal_owner）。
                // 新しいキーでやり直す。持ち主の重複なら次の周の再確認が既存の行を返す
                let suffix = Uuid::new_v4().simple().to_string().to_ascii_uppercase();
                key = format!("ME{}", &suffix[..4]);
                continue;
            }
            Err(e) => {
                txn.rollback().await?;
                return Err(e.into());
            }
        };

        drive_folders::ActiveModel {
            id: Set(Uuid::new_v4()),
            name: Set(model.name.clone()),
            parent_id: Set(None),
            tenant_id: Set(tenant_id),
            project_id: Set(Some(model.id)),
            created_by: Set(user_id),
            created_at: Set(Utc::now().into()),
        }
        .insert(&txn)
        .await?;

        seed_personal_project_defaults(&txn, model.id, user_id).await?;
        txn.commit().await?;
        return Ok(model);
    }
}

const DUE_NOT_DONE: &str = "EXISTS (
    SELECT 1 FROM project_statuses
    WHERE project_statuses.id = tasks.status_id
      AND project_statuses.category <> 'done'
)";

/// ステータスが完了状態かどうかで絞る（`done` クエリ）。
fn done_state_filter(done: bool) -> sea_orm::sea_query::SimpleExpr {
    Expr::cust_with_values(
        "EXISTS (
            SELECT 1 FROM project_statuses
            WHERE project_statuses.id = tasks.status_id
              AND (project_statuses.category = 'done') = $1
        )",
        vec![sea_orm::Value::from(done)],
    )
}

/// 期限の判定はホーム（dashboard）と同じ `service::deadline_filter` を使う。
/// 今日・今週・期限超過は完了済みを除く。
fn apply_my_tasks_filter(
    query: sea_orm::Select<tasks::Entity>,
    filter: &str,
    timezone: &str,
) -> Result<sea_orm::Select<tasks::Entity>, AppError> {
    use crate::deadline_filter as df;
    match filter {
        "all" => Ok(query),
        "no_due_date" => Ok(query
            .filter(tasks::Column::SoftDeadline.is_null())
            .filter(tasks::Column::HardDeadline.is_null())),
        "today" | "week" | "overdue" => {
            let predicate = df::predicate(
                filter,
                &df::due_date_sql("tasks"),
                &df::today_sql("$1"),
                &df::week_start_sql("$1"),
            )
            .ok_or(AppError::BadRequest)?;
            Ok(query
                .filter(Expr::cust(DUE_NOT_DONE))
                .filter(Expr::cust_with_values(
                    predicate,
                    vec![sea_orm::Value::from(timezone)],
                )))
        }
        _ => Err(AppError::BadRequest),
    }
}

/// My Tasks とホームの 1 行に要る列
#[derive(FromQueryResult)]
pub struct MyTaskRow {
    pub id: Uuid,
    pub project_id: Uuid,
    pub seq_id: i32,
    pub title: String,
    pub status_id: Uuid,
    pub priority: tasks::TaskPriority,
    pub soft_deadline: Option<DateTimeWithTimeZone>,
    pub hard_deadline: Option<DateTimeWithTimeZone>,
    pub planned_start_on: Option<NaiveDate>,
}

/// `MyTaskRow` の列だけを選ぶ（説明文と検索用の列は読まない）
fn my_task_select() -> Select<tasks::Entity> {
    tasks::Entity::find().select_only().columns([
        tasks::Column::Id,
        tasks::Column::ProjectId,
        tasks::Column::SeqId,
        tasks::Column::Title,
        tasks::Column::StatusId,
        tasks::Column::Priority,
        tasks::Column::SoftDeadline,
        tasks::Column::HardDeadline,
        tasks::Column::PlannedStartOn,
    ])
}

pub fn build_my_task_item(
    task: MyTaskRow,
    project: &projects::Model,
    status: &project_statuses::Model,
) -> MyTaskItem {
    MyTaskItem {
        id: task.id,
        seq_id: task.seq_id,
        seq_key: format!("{}-{}", project.key, task.seq_id),
        title: task.title,
        status: MyTaskStatusInfo {
            id: status.id,
            name: status.name.clone(),
            color: status.color.clone(),
            is_done_state: status.is_done(),
        },
        priority: task.priority.into(),
        soft_deadline: task.soft_deadline.map(|dt| dt.with_timezone(&Utc)),
        hard_deadline: task.hard_deadline.map(|dt| dt.with_timezone(&Utc)),
        planned_start_on: task.planned_start_on,
        project: MyTaskProjectInfo {
            id: project.id,
            name: project.name.clone(),
            key: project.key.clone(),
            is_personal: project.is_personal(),
        },
        is_personal: project.is_personal(),
    }
}

/// 自分に割り当てられたタスクの一覧。今入れるプロジェクトの分だけを返す。
/// `guest_project_ids` があれば、そのプロジェクトの分だけに絞る。
pub async fn list_my_tasks<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    user_id: Uuid,
    guest_project_ids: Option<HashSet<Uuid>>,
    q: &ListMyTasksQuery,
) -> Result<MyTasksListResponse, AppError> {
    let db = db.conn();
    // 担当の行は、プロジェクトに入れなくなった後も残る
    let project_ids = match guest_project_ids {
        Some(ids) => ids,
        None => {
            let candidates = projects::Entity::find()
                .filter(projects::Column::TenantId.eq(tenant_id))
                .all(db)
                .await?;
            visible_among_projects(db, tenant_id, &candidates, user_id).await?
        }
    };

    let mut query = my_task_select()
        .filter(tasks::Column::DeletedAt.is_null())
        .filter(tasks::Column::IsArchived.eq(false))
        .filter(Expr::cust_with_values(
            "tasks.project_id = ANY($1)",
            [project_ids.into_iter().collect::<Vec<_>>()],
        ))
        .filter(Expr::cust_with_values(
            "EXISTS (
                SELECT 1 FROM task_assignees
                WHERE task_assignees.task_id = tasks.id
                  AND task_assignees.user_id = $1
            )",
            vec![sea_orm::Value::from(user_id)],
        ))
        .filter(Expr::cust_with_values(
            "EXISTS (
                SELECT 1 FROM projects
                WHERE projects.id = tasks.project_id
                  AND projects.tenant_id = $1
            )",
            vec![sea_orm::Value::from(tenant_id)],
        ));

    if !q.include_personal {
        query = query.filter(Expr::cust(
            "EXISTS (
                SELECT 1 FROM projects
                WHERE projects.id = tasks.project_id
                  AND projects.personal_owner_id IS NULL
            )",
        ));
    }

    if let Some(project_id) = q.project_id {
        query = query.filter(tasks::Column::ProjectId.eq(project_id));
    }

    let timezone = q.timezone.as_deref().unwrap_or("UTC");
    if timezone.len() > 100 || !crate::timezone::exists(db, timezone).await? {
        return Err(AppError::BadRequest);
    }
    query = apply_my_tasks_filter(query, &q.filter, timezone)?;
    if let Some(done) = q.done {
        query = query.filter(done_state_filter(done));
    }

    // sea-query の Postgres バインダーは u64 を i64 へ unwrap で変換するので、越える値は先に弾く
    if i64::try_from(q.offset).is_err() {
        return Err(AppError::BadRequest);
    }
    let limit = std::cmp::min(q.limit, 200);
    let total = query.clone().count(db).await?;
    let task_rows = query
        .order_by_with_nulls(
            Expr::cust(crate::deadline_filter::due_date_sql("tasks")),
            sea_orm::Order::Asc,
            sea_orm::sea_query::NullOrdering::Last,
        )
        .order_by_desc(tasks::Column::CreatedAt)
        .order_by_asc(tasks::Column::Id)
        .offset(q.offset)
        .limit(limit)
        .into_model::<MyTaskRow>()
        .all(db)
        .await?;

    let project_ids: Vec<Uuid> = task_rows.iter().map(|t| t.project_id).collect();
    let status_ids: Vec<Uuid> = task_rows.iter().map(|t| t.status_id).collect();

    let projects_map: std::collections::HashMap<Uuid, projects::Model> = if project_ids.is_empty() {
        std::collections::HashMap::new()
    } else {
        projects::Entity::find()
            .filter(projects::Column::Id.is_in(project_ids))
            .all(db)
            .await?
            .into_iter()
            .map(|p| (p.id, p))
            .collect()
    };

    let statuses_map: std::collections::HashMap<Uuid, project_statuses::Model> =
        if status_ids.is_empty() {
            std::collections::HashMap::new()
        } else {
            project_statuses::Entity::find()
                .filter(project_statuses::Column::Id.is_in(status_ids))
                .all(db)
                .await?
                .into_iter()
                .map(|s| (s.id, s))
                .collect()
        };

    let mut items = Vec::with_capacity(task_rows.len());
    for task in task_rows {
        let project = projects_map
            .get(&task.project_id)
            .ok_or(AppError::NotFound)?;
        let status = statuses_map
            .get(&task.status_id)
            .ok_or(AppError::NotFound)?;
        items.push(build_my_task_item(task, project, status));
    }

    Ok(MyTasksListResponse {
        tasks: items,
        total,
    })
}

#[cfg(test)]
mod tests {
    use sea_orm::{DbBackend, QueryTrait};

    use super::*;

    #[test]
    fn my_task_select_does_not_read_description() {
        let sql = my_task_select().build(DbBackend::Postgres).sql;
        assert!(sql.contains(r#""title""#), "{sql}");
        assert!(!sql.contains(r#""description""#), "{sql}");
        assert!(!sql.contains(r#""search_vector""#), "{sql}");
    }
}
