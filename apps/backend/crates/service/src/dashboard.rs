//! ホームのダッシュボード（自分のタスク・進捗・最近の更新）。

use crate::db_handle::DbConn;
use std::collections::{HashMap, HashSet};

use chrono::Utc;
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DatabaseBackend, EntityTrait, FromQueryResult,
    QueryFilter, QueryOrder, QuerySelect, Statement, Value, prelude::Uuid,
};

use common::error::AppError;
use entity::{project_statuses, projects};
use payload::{
    dashboard::*,
    task_activities::RawActivity,
    task_comments::{ActivityItem, ActivityUser},
};

use crate::access::visible_among_projects;
use crate::my_tasks::{MyTaskRow, build_my_task_item};

// Every aggregate and preview uses the same authorized project set. Counts are independent
// of the task page size; no full task/history list is loaded to calculate the dashboard.
// `scoped` lists its columns (`MyTaskRow` + completed_at) so that task descriptions are not read.
const SCOPED: &str = r#"
WITH scoped AS (
    SELECT t.id, t.project_id, t.seq_id, t.title, t.status_id, t.priority,
           t.soft_deadline, t.hard_deadline, t.planned_start_on, t.completed_at,
           (s.category = 'done') AS is_done_state,
           (COALESCE(t.soft_deadline, t.hard_deadline) AT TIME ZONE 'UTC')::date AS due_date
    FROM tasks t JOIN project_statuses s ON s.id = t.status_id
    WHERE t.project_id = ANY($1) AND t.deleted_at IS NULL AND NOT t.is_archived
), calendar AS (
    SELECT (now() AT TIME ZONE $3)::date AS today,
           date_trunc('week', now() AT TIME ZONE $3)::date AS week_start
), mine AS (
    SELECT * FROM scoped t
    WHERE EXISTS (SELECT 1 FROM task_assignees a WHERE a.task_id = t.id AND a.user_id = $2)
)
"#;

/// 表示するタスクの頁に要るステータスだけを読む（TASK-631）: 頁のタスクのステータスと、
/// 頁に出るプロジェクトの既定の完了状態（`projects.default_done_status_id`）。頁が空なら読まない。
/// 返すのは id から行への索引と、プロジェクトから既定の完了状態の id への索引。
async fn page_statuses<C: ConnectionTrait>(
    db: &C,
    page: &[MyTaskRow],
) -> Result<(HashMap<Uuid, project_statuses::Model>, HashMap<Uuid, Uuid>), sea_orm::DbErr> {
    if page.is_empty() {
        return Ok((HashMap::new(), HashMap::new()));
    }
    let status_ids: HashSet<Uuid> = page.iter().map(|t| t.status_id).collect();
    let project_ids: HashSet<Uuid> = page.iter().map(|t| t.project_id).collect();
    let rows = project_statuses::Entity::find()
        .filter(project_statuses::Column::Id.is_in(status_ids))
        .all(db)
        .await?;
    let done = projects::Entity::find()
        .select_only()
        .column(projects::Column::Id)
        .column(projects::Column::DefaultDoneStatusId)
        .filter(projects::Column::Id.is_in(project_ids))
        .filter(projects::Column::DefaultDoneStatusId.is_not_null())
        .into_tuple::<(Uuid, Uuid)>()
        .all(db)
        .await?
        .into_iter()
        .collect();
    Ok((rows.into_iter().map(|s| (s.id, s)).collect(), done))
}

/// `guest_ids` は、客分として見えるプロジェクトの集合（客分でなければ `None`）。
pub async fn get_dashboard<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    user_id: Uuid,
    guest_ids: Option<HashSet<Uuid>>,
    q: &DashboardQuery,
) -> Result<DashboardResponse, AppError> {
    let db = db.conn();
    let filter = q.filter.as_deref().unwrap_or("today");
    let predicate =
        crate::deadline_filter::predicate(filter, "due_date", "c.today", "c.week_start")
            .ok_or(AppError::BadRequest)?;
    let timezone = q.timezone.as_deref().unwrap_or("UTC");
    if timezone.len() > 100 || !crate::timezone::exists(db, timezone).await? {
        return Err(AppError::BadRequest);
    }
    let limit = q.limit.unwrap_or(5).clamp(1, 50);
    let offset = i64::try_from(q.offset.unwrap_or(0)).map_err(|_| AppError::BadRequest)?;
    let candidates = projects::Entity::find()
        .filter(projects::Column::TenantId.eq(tenant_id))
        .filter(
            Condition::any()
                .add(projects::Column::PersonalOwnerId.is_null())
                .add(projects::Column::PersonalOwnerId.eq(user_id)),
        )
        .order_by_asc(projects::Column::Name)
        .order_by_asc(projects::Column::Id)
        .all(db)
        .await?;
    let visible_ids = if let Some(ids) = guest_ids {
        ids
    } else {
        visible_among_projects(db, tenant_id, &candidates, user_id).await?
    };
    let projects: Vec<_> = candidates
        .into_iter()
        .filter(|p| visible_ids.contains(&p.id))
        .collect();
    let project_ids: Vec<Uuid> = projects.iter().map(|p| p.id).collect();
    let values: Vec<Value> = vec![project_ids.clone().into(), user_id.into(), timezone.into()];
    let sql = |suffix: &str| {
        Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            format!("{SCOPED}{suffix}"),
            values.clone(),
        )
    };
    // Deadlines are calendar dates stored at UTC midnight, as in the task date inputs.
    // Completion timestamps, in contrast, are converted to the viewer's timezone.
    let row = db.query_one_raw(sql(r#"
SELECT count(*) FILTER (WHERE NOT is_done_state AND due_date = c.today) AS today,
       count(*) FILTER (WHERE NOT is_done_state AND due_date >= c.week_start AND due_date < c.week_start + 7) AS week,
       count(*) FILTER (WHERE NOT is_done_state AND due_date < c.today) AS overdue,
       count(*) FILTER (WHERE NOT is_done_state) AS open,
       count(*) FILTER (WHERE is_done_state AND (completed_at AT TIME ZONE $3)::date >= c.week_start AND (completed_at AT TIME ZONE $3)::date < c.week_start + 7) AS completed_week
FROM mine CROSS JOIN calendar c
"#)).await?.ok_or(AppError::NotFound)?;
    let counts = DashboardCounts {
        today: row.try_get("", "today")?,
        week: row.try_get("", "week")?,
        overdue: row.try_get("", "overdue")?,
        open: row.try_get("", "open")?,
        completed_week: row.try_get("", "completed_week")?,
    };
    let days = db.query_all_raw(sql(r#"
SELECT (c.week_start + d.day)::text AS date, count(t.id) AS count
FROM calendar c CROSS JOIN generate_series(0, 6) d(day)
LEFT JOIN mine t ON t.is_done_state AND (t.completed_at AT TIME ZONE $3)::date = c.week_start + d.day
GROUP BY c.week_start, d.day ORDER BY d.day
"#)).await?.into_iter().map(|row| Ok(DashboardDay {date:row.try_get("", "date")?, count:row.try_get("", "count")?})).collect::<Result<Vec<_>, sea_orm::DbErr>>()?;
    let project_map: HashMap<_, _> = projects.iter().map(|p| (p.id, p)).collect();
    let mut page_values = values.clone();
    page_values.extend([Value::from(limit as i64), Value::from(offset)]);
    let rows = db.query_all_raw(Statement::from_sql_and_values(DatabaseBackend::Postgres, format!("{SCOPED} SELECT t.* FROM mine t CROSS JOIN calendar c WHERE NOT is_done_state AND {predicate} ORDER BY due_date ASC NULLS LAST, id ASC LIMIT $4 OFFSET $5"), page_values)).await?;
    let page = rows
        .iter()
        .map(|row| MyTaskRow::from_query_result(row, ""))
        .collect::<Result<Vec<_>, _>>()?;
    let (statuses, done_status_ids) = page_statuses(db, &page).await?;
    let mut task_items = Vec::with_capacity(page.len());
    for task in page {
        let project = project_map
            .get(&task.project_id)
            .ok_or(AppError::NotFound)?;
        let status = statuses.get(&task.status_id).ok_or(AppError::NotFound)?;
        let done_status_id = done_status_ids.get(&task.project_id).copied();
        task_items.push(DashboardTask {
            task: build_my_task_item(task, project, status),
            done_status_id,
        });
    }
    let project_counts = db.query_all_raw(sql("SELECT project_id, count(*) AS total, count(*) FILTER (WHERE is_done_state) AS completed FROM scoped GROUP BY project_id")).await?;
    let project_counts = project_counts
        .into_iter()
        .map(|r| {
            Ok((
                r.try_get::<Uuid>("", "project_id")?,
                (
                    r.try_get::<i64>("", "total")?,
                    r.try_get::<i64>("", "completed")?,
                ),
            ))
        })
        .collect::<Result<HashMap<_, _>, sea_orm::DbErr>>()?;
    let recent = db
        .query_all_raw(sql(r#"
SELECT a.id, a.event_type, a.payload, a.created_at, a.user_id, u.username, u.account_kind,
       t.title, t.seq_id, p.key, p.name
FROM task_activities a JOIN scoped t ON t.id = a.task_id
JOIN projects p ON p.id = t.project_id LEFT JOIN users u ON u.id = a.user_id
ORDER BY a.created_at DESC, a.id DESC LIMIT 3
"#))
        .await?;
    let mut activities = Vec::with_capacity(recent.len());
    for row in recent {
        let user_id: Option<Uuid> = row.try_get("", "user_id")?;
        let username: Option<String> = row.try_get("", "username")?;
        let account_kind: Option<entity::users::AccountKind> = row.try_get("", "account_kind")?;
        activities.push(DashboardActivity {
            activity: ActivityItem {
                id: row.try_get("", "id")?,
                event: RawActivity {
                    event_type: row.try_get("", "event_type")?,
                    payload: row.try_get("", "payload")?,
                },
                created_at: row
                    .try_get::<chrono::DateTime<chrono::FixedOffset>>("", "created_at")?
                    .with_timezone(&Utc),
                user: user_id.map(|id| ActivityUser {
                    id,
                    account_kind: account_kind
                        .unwrap_or(entity::users::AccountKind::Human)
                        .into(),
                    name: username.unwrap_or_else(|| "unknown".into()),
                }),
            },
            task_title: row.try_get("", "title")?,
            task_seq_id: row.try_get("", "seq_id")?,
            project_key: row.try_get("", "key")?,
            project_name: row.try_get("", "name")?,
        });
    }
    let total = match filter {
        "today" => counts.today,
        "week" => counts.week,
        "overdue" => counts.overdue,
        _ => counts.open,
    };
    let project_responses = crate::project_responses::build_project_responses(db, projects).await?;
    Ok(DashboardResponse {
        counts,
        days,
        tasks: task_items,
        total,
        activities,
        projects: project_responses
            .into_iter()
            .map(|project| {
                let (total, completed) =
                    project_counts.get(&project.id).copied().unwrap_or_default();
                DashboardProject {
                    project,
                    total,
                    completed,
                }
            })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_lists_only_the_columns_the_dashboard_uses() {
        assert!(!SCOPED.contains("t.*"));
        let (columns, _) = SCOPED.split_once("FROM tasks t").unwrap();
        assert!(!columns.contains('*'), "{columns}");
        assert!(!columns.contains("description"), "{columns}");
        for column in [
            "id",
            "project_id",
            "seq_id",
            "title",
            "status_id",
            "priority",
            "soft_deadline",
            "hard_deadline",
            "planned_start_on",
            "completed_at",
        ] {
            assert!(columns.contains(&format!("t.{column},")), "{column}");
        }
    }
}
