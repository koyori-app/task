//! 予定（ガント）に出すタスク・スプリント・マイルストーンと、期間の無いタスクの読み出し。

use crate::db_handle::DbConn;
use std::collections::{HashMap, HashSet};

use chrono::NaiveDate;
use common::cursor::{decode_cursor, encode_cursor};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseBackend, EntityTrait, FromQueryResult, Order,
    PaginatorTrait, QueryFilter, QueryOrder, QueryResult, QuerySelect, QueryTrait, Select,
    Statement, Value,
    prelude::{DateTimeWithTimeZone, Uuid},
    sea_query::Expr,
};
use serde::{Deserialize, Serialize};

use crate::access::visible_among_projects;
use crate::error::AppError;
use entity::{
    milestones, project_statuses, projects, sprints, task_assignees, task_relations, tasks, users,
};
use payload::{
    my_tasks::{MyTaskProjectInfo, MyTaskStatusInfo},
    schedule::*,
    users::UserSummary,
};

const MAX_RANGE_DAYS: i64 = 92;
const DEFAULT_LIMIT: u64 = 200;
const MAX_LIMIT: u64 = 500;
const MAX_RELATIONS: u64 = 1_000;

// 開始予定日・Soft 締切・Hard 締切の日付のうち、最も早い日を始点・最も遅い日を終点にする。$1 はタイムゾーン。
// tasks の CHECK で Soft ≤ Hard なので、締切の早い方は Soft → Hard、遅い方は Hard → Soft で取れる。
// 開始予定日が締切より後のタスクも許されているため、逆転したまま重なり判定すると両端の日から落ちる。
// LEAST / GREATEST は NULL を無視するので、片方しか無ければ両端ともその日になる
const END_DATE: &str = "GREATEST(tasks.planned_start_on, (COALESCE(tasks.hard_deadline, tasks.soft_deadline) AT TIME ZONE $1)::date)";
const START_DATE: &str = "LEAST(tasks.planned_start_on, (COALESCE(tasks.soft_deadline, tasks.hard_deadline) AT TIME ZONE $1)::date)";
const NOT_DONE: &str = "NOT EXISTS (SELECT 1 FROM project_statuses s WHERE s.id = tasks.status_id AND s.category = 'done')";
// 作業記録の合計。担当者以外の記録も含め、`time-logs/summary` の `actual_minutes` と同じ定義にする。
// 合計は bigint なので、int4 に収まらない分は頭打ちにする。頭打ちの値は `time_summary` と同じ
const LOGGED_MINUTES: &str = "LEAST((SELECT COALESCE(SUM(l.logged_minutes), 0) FROM time_logs l WHERE l.task_id = tasks.id), 2147483647)::int4";

#[derive(Serialize, Deserialize)]
struct ScheduleCursor {
    start: NaiveDate,
    id: Uuid,
}

/// 予定のタスクに要る列だけを選ぶ（説明文と検索用の列は読まない）
fn schedule_task_select() -> Select<tasks::Entity> {
    tasks::Entity::find().select_only().columns([
        tasks::Column::Id,
        tasks::Column::ProjectId,
        tasks::Column::SeqId,
        tasks::Column::Title,
        tasks::Column::StatusId,
        tasks::Column::Priority,
        tasks::Column::ProgressPct,
        tasks::Column::PlannedStartOn,
        tasks::Column::SoftDeadline,
        tasks::Column::HardDeadline,
        tasks::Column::EstimatedMinutes,
        tasks::Column::SprintId,
        tasks::Column::MilestoneId,
    ])
}

/// `schedule_task_select` の列と、式の列 `logged_minutes`
#[derive(FromQueryResult)]
struct ScheduleTaskRow {
    id: Uuid,
    project_id: Uuid,
    seq_id: i32,
    title: String,
    status_id: Uuid,
    priority: tasks::TaskPriority,
    progress_pct: i16,
    planned_start_on: Option<NaiveDate>,
    soft_deadline: Option<DateTimeWithTimeZone>,
    hard_deadline: Option<DateTimeWithTimeZone>,
    estimated_minutes: Option<i32>,
    sprint_id: Option<Uuid>,
    milestone_id: Option<Uuid>,
    logged_minutes: i32,
}

/// 期間に重なるタスク・スプリント・マイルストーン。
pub async fn get_schedule<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    user_id: Uuid,
    guest_ids: Option<HashSet<Uuid>>,
    q: &ScheduleQuery,
) -> Result<ScheduleResponse, AppError> {
    let db = db.conn();
    if q.from > q.to || (q.to - q.from).num_days() > MAX_RANGE_DAYS {
        return Err(AppError::BadRequest);
    }
    let timezone = q.timezone.as_deref().unwrap_or("UTC");
    if timezone.len() > 100 || !crate::timezone::exists(db, timezone).await? {
        return Err(AppError::BadRequest);
    }
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(AppError::BadRequest);
    }
    let cursor = q
        .cursor
        .as_deref()
        .map(decode_cursor::<ScheduleCursor>)
        .transpose()?;

    let project_map = schedule_projects(db, tenant_id, user_id, guest_ids, &q.project_id).await?;
    let project_ids: Vec<Uuid> = project_map.keys().copied().collect();

    let tz = || Value::from(timezone.to_owned());
    let mut query = schedule_task_select()
        .filter(tasks::Column::ProjectId.is_in(project_ids.clone()))
        .filter(tasks::Column::DeletedAt.is_null())
        .filter(tasks::Column::IsArchived.eq(false))
        .filter(Expr::cust_with_values(
            if q.include_overdue == Some(true) {
                // 終点が from より前でも、山積みに積める（Soft 締切・開始予定日・見積がある）未完了の
                // ものは締切超過として含める。積めないものまで返すと締切超過の backlog を毎回全部取る
                format!(
                    "{START_DATE} <= $2 AND ({END_DATE} >= $3 OR (tasks.soft_deadline IS NOT NULL \
                     AND tasks.planned_start_on IS NOT NULL AND tasks.estimated_minutes IS NOT NULL \
                     AND {NOT_DONE}))"
                )
            } else {
                format!("{START_DATE} <= $2 AND {END_DATE} >= $3")
            },
            [tz(), q.to.into(), q.from.into()],
        ))
        .column_as(Expr::cust_with_values(START_DATE, [tz()]), "schedule_start")
        .column_as(Expr::cust(LOGGED_MINUTES), "logged_minutes");
    if !q.user_id.is_empty() {
        query = query.filter(Expr::cust_with_values(
            "EXISTS (SELECT 1 FROM task_assignees a WHERE a.task_id = tasks.id AND a.user_id = ANY($1))",
            [Value::from(q.user_id.clone())],
        ));
    }
    if q.include_done == Some(false) {
        query = query.filter(Expr::cust(NOT_DONE));
    }
    if let Some(c) = &cursor {
        query = query.filter(Expr::cust_with_values(
            format!("({START_DATE}, tasks.id) > ($2, $3)"),
            [tz(), c.start.into(), c.id.into()],
        ));
    }
    let statement = query
        .order_by(Expr::cust_with_values(START_DATE, [tz()]), Order::Asc)
        .order_by_asc(tasks::Column::Id)
        .limit(limit + 1)
        .build(DatabaseBackend::Postgres);
    let mut rows = db.query_all_raw(statement).await?;
    let next_cursor = if rows.len() as u64 > limit {
        rows.truncate(limit as usize);
        let last = rows.last().ok_or(AppError::NotFound)?;
        Some(encode_cursor(&ScheduleCursor {
            start: last.try_get("", "schedule_start")?,
            id: last.try_get("", "id")?,
        }))
    } else {
        None
    };
    let (items, members) = schedule_tasks(db, &rows, &project_map).await?;

    let sprints = sprints::Entity::find()
        .filter(sprints::Column::ProjectId.is_in(project_ids.clone()))
        .filter(sprints::Column::StartDate.lte(q.to))
        .filter(sprints::Column::EndDate.gte(q.from))
        .order_by_asc(sprints::Column::StartDate)
        .order_by_asc(sprints::Column::Id)
        .all(db)
        .await?
        .into_iter()
        .map(Into::into)
        .collect();
    let milestones = milestones::Entity::find()
        .filter(milestones::Column::ProjectId.is_in(project_ids))
        .filter(milestones::Column::DueDate.between(q.from, q.to))
        .order_by_asc(milestones::Column::DueDate)
        .order_by_asc(milestones::Column::Id)
        .all(db)
        .await?
        .into_iter()
        .map(Into::into)
        .collect();

    Ok(ScheduleResponse {
        range: ScheduleRange {
            from: q.from,
            to: q.to,
            timezone: timezone.to_owned(),
        },
        tasks: items,
        sprints,
        milestones,
        members,
        next_cursor,
    })
}

#[derive(Serialize, Deserialize)]
struct UnscheduledCursor {
    id: Uuid,
}

// 担当者のいずれかが $1 に入る / 担当者がいない
const ASSIGNED_TO_ANY: &str =
    "EXISTS (SELECT 1 FROM task_assignees a WHERE a.task_id = tasks.id AND a.user_id = ANY($1))";
const UNASSIGNED: &str = "NOT EXISTS (SELECT 1 FROM task_assignees a WHERE a.task_id = tasks.id)";

/// 期間の無いタスクの絞り。一覧（`get_unscheduled`）と件数（`get_unscheduled_count`）が同じ規則を通す。
/// 担当者の絞りはガントの行の絞り（クライアントの `matchesMembers`）と同じで、選んだ者のいずれかが
/// 担当していれば通し、担当者のいないタスクは `include_unassigned` の時だけ通す
fn unscheduled_tasks_query(
    project_ids: Vec<Uuid>,
    user_ids: &[Uuid],
    include_unassigned: bool,
    include_done: bool,
) -> Select<tasks::Entity> {
    let mut query = schedule_task_select()
        .filter(tasks::Column::ProjectId.is_in(project_ids))
        .filter(tasks::Column::DeletedAt.is_null())
        .filter(tasks::Column::IsArchived.eq(false))
        .filter(tasks::Column::PlannedStartOn.is_null())
        .filter(tasks::Column::SoftDeadline.is_null())
        .filter(tasks::Column::HardDeadline.is_null());
    query = match (user_ids.is_empty(), include_unassigned) {
        (true, false) => query,
        (true, true) => query.filter(Expr::cust(UNASSIGNED)),
        (false, false) => query.filter(Expr::cust_with_values(
            ASSIGNED_TO_ANY,
            [Value::from(user_ids.to_vec())],
        )),
        (false, true) => query.filter(Expr::cust_with_values(
            format!("({ASSIGNED_TO_ANY} OR {UNASSIGNED})"),
            [Value::from(user_ids.to_vec())],
        )),
    };
    // 予定と違い既定で完了を除く。済んだ課題に日付を入れる手間は要らないため
    if !include_done {
        query = query.filter(Expr::cust(NOT_DONE));
    }
    query
}

/// 開始予定日も締切も持たないタスク。
pub async fn get_unscheduled<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    user_id: Uuid,
    guest_ids: Option<HashSet<Uuid>>,
    q: &UnscheduledQuery,
) -> Result<UnscheduledResponse, AppError> {
    let db = db.conn();
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(AppError::BadRequest);
    }
    let cursor = q
        .cursor
        .as_deref()
        .map(decode_cursor::<UnscheduledCursor>)
        .transpose()?;

    // 見えるプロジェクトの決め方は予定と同じ口を通す。ガントの棒と期間なしの数で範囲がずれないようにする
    let project_map = schedule_projects(db, tenant_id, user_id, guest_ids, &q.project_id).await?;
    let project_ids: Vec<Uuid> = project_map.keys().copied().collect();

    let mut query = unscheduled_tasks_query(
        project_ids,
        &q.user_id,
        q.include_unassigned == Some(true),
        q.include_done == Some(true),
    );
    let total = query.clone().count(db).await?;
    if let Some(c) = &cursor {
        query = query.filter(tasks::Column::Id.gt(c.id));
    }
    let statement = query
        .column_as(Expr::cust(LOGGED_MINUTES), "logged_minutes")
        .order_by_asc(tasks::Column::Id)
        .limit(limit + 1)
        .build(DatabaseBackend::Postgres);
    let mut rows = db.query_all_raw(statement).await?;
    let next_cursor = if rows.len() as u64 > limit {
        rows.truncate(limit as usize);
        let last = rows.last().ok_or(AppError::NotFound)?;
        Some(encode_cursor(&UnscheduledCursor {
            id: last.try_get("", "id")?,
        }))
    } else {
        None
    };
    let (items, members) = schedule_tasks(db, &rows, &project_map).await?;

    Ok(UnscheduledResponse {
        total,
        tasks: items,
        members,
        next_cursor,
    })
}

/// 開始予定日も締切も持たないタスクの件数。
pub async fn get_unscheduled_count<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    user_id: Uuid,
    guest_ids: Option<HashSet<Uuid>>,
    q: &UnscheduledCountQuery,
) -> Result<UnscheduledCountResponse, AppError> {
    let db = db.conn();
    // 見えるプロジェクトと絞りは一覧と同じ口・同じ関数を通す（件数と一覧で規則がずれないように）
    let project_map = schedule_projects(db, tenant_id, user_id, guest_ids, &q.project_id).await?;
    let total = unscheduled_tasks_query(
        project_map.keys().copied().collect(),
        &q.user_id,
        q.include_unassigned == Some(true),
        q.include_done == Some(true),
    )
    .count(db)
    .await?;
    Ok(UnscheduledCountResponse { total })
}

/// 引いた行を予定のタスクと、その担当者に写す
async fn schedule_tasks<C: ConnectionTrait>(
    db: &C,
    rows: &[QueryResult],
    project_map: &HashMap<Uuid, projects::Model>,
) -> Result<(Vec<ScheduleTask>, Vec<UserSummary>), AppError> {
    let page = rows
        .iter()
        .map(|row| ScheduleTaskRow::from_query_result(row, ""))
        .collect::<Result<Vec<_>, _>>()?;

    let task_ids: Vec<Uuid> = page.iter().map(|t| t.id).collect();
    let statuses: HashMap<Uuid, project_statuses::Model> = project_statuses::Entity::find()
        .filter(project_statuses::Column::Id.is_in(page.iter().map(|t| t.status_id)))
        .all(db)
        .await?
        .into_iter()
        .map(|s| (s.id, s))
        .collect();
    let mut assignees: HashMap<Uuid, Vec<ScheduleAssignee>> = HashMap::new();
    let mut member_ids = Vec::new();
    for a in task_assignees::Entity::find()
        .filter(task_assignees::Column::TaskId.is_in(task_ids))
        .order_by_asc(task_assignees::Column::AssignedAt)
        .order_by_asc(task_assignees::Column::Id)
        .all(db)
        .await?
    {
        member_ids.push(a.user_id);
        assignees
            .entry(a.task_id)
            .or_default()
            .push(ScheduleAssignee {
                user_id: a.user_id,
                role: a.role,
            });
    }
    let members = users::Entity::find()
        .filter(users::Column::Id.is_in(member_ids))
        .order_by_asc(users::Column::Username)
        .order_by_asc(users::Column::Id)
        .all(db)
        .await?
        .into_iter()
        .map(Into::into)
        .collect();

    let mut items = Vec::with_capacity(page.len());
    for task in page {
        let project = project_map
            .get(&task.project_id)
            .ok_or(AppError::NotFound)?;
        let status = statuses.get(&task.status_id).ok_or(AppError::NotFound)?;
        items.push(ScheduleTask {
            id: task.id,
            seq_id: task.seq_id,
            seq_key: format!("{}-{}", project.key, task.seq_id),
            title: task.title,
            project: MyTaskProjectInfo {
                id: project.id,
                name: project.name.clone(),
                key: project.key.clone(),
                is_personal: project.is_personal(),
            },
            status: MyTaskStatusInfo {
                id: status.id,
                name: status.name.clone(),
                color: status.color.clone(),
                is_done_state: status.is_done(),
            },
            priority: task.priority.into(),
            progress_pct: task.progress_pct,
            planned_start_on: task.planned_start_on,
            soft_deadline: task.soft_deadline.map(|d| d.to_utc()),
            hard_deadline: task.hard_deadline.map(|d| d.to_utc()),
            estimated_minutes: task.estimated_minutes,
            logged_minutes: task.logged_minutes,
            assignees: assignees.remove(&task.id).unwrap_or_default(),
            sprint_id: task.sprint_id,
            milestone_id: task.milestone_id,
        });
    }
    Ok((items, members))
}

/// 期間内のタスク同士のブロッキング関係。
pub async fn get_schedule_relations<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    user_id: Uuid,
    guest_ids: Option<HashSet<Uuid>>,
    q: &ScheduleQuery,
) -> Result<ScheduleRelationsResponse, AppError> {
    let db = db.conn();
    if q.from > q.to || (q.to - q.from).num_days() > MAX_RANGE_DAYS {
        return Err(AppError::BadRequest);
    }
    let timezone = q.timezone.as_deref().unwrap_or("UTC");
    if timezone.len() > 100 || !crate::timezone::exists(db, timezone).await? {
        return Err(AppError::BadRequest);
    }

    let project_map = schedule_projects(db, tenant_id, user_id, guest_ids, &q.project_id).await?;
    let project_ids: Vec<Uuid> = project_map.keys().copied().collect();
    let tz = || Value::from(timezone.to_owned());
    let mut query = tasks::Entity::find()
        .filter(tasks::Column::ProjectId.is_in(project_ids))
        .filter(tasks::Column::DeletedAt.is_null())
        .filter(tasks::Column::IsArchived.eq(false))
        .filter(Expr::cust_with_values(
            if q.include_overdue == Some(true) {
                format!(
                    "{START_DATE} <= $2 AND ({END_DATE} >= $3 OR (tasks.soft_deadline IS NOT NULL \
                     AND tasks.planned_start_on IS NOT NULL AND tasks.estimated_minutes IS NOT NULL \
                     AND {NOT_DONE}))"
                )
            } else {
                format!("{START_DATE} <= $2 AND {END_DATE} >= $3")
            },
            [tz(), q.to.into(), q.from.into()],
        ));
    if !q.user_id.is_empty() {
        query = query.filter(Expr::cust_with_values(
            "EXISTS (SELECT 1 FROM task_assignees a WHERE a.task_id = tasks.id AND a.user_id = ANY($1))",
            [Value::from(q.user_id.clone())],
        ));
    }
    if q.include_done == Some(false) {
        query = query.filter(Expr::cust(NOT_DONE));
    }
    let task_ids = query
        .select_only()
        .column(tasks::Column::Id)
        .into_tuple::<Uuid>()
        .all(db)
        .await?;

    fetch_schedule_relations(db, task_ids).await
}

/// 予定に出してよいプロジェクト。テナントの個人でないプロジェクトのうち、
/// 客分は明示のメンバーのもの、テナントのメンバーは見えるもの。`requested` が空でなければその中に絞る。
async fn schedule_projects<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    user_id: Uuid,
    guest_ids: Option<HashSet<Uuid>>,
    requested: &[Uuid],
) -> Result<HashMap<Uuid, projects::Model>, AppError> {
    let candidates = projects::Entity::find()
        .filter(projects::Column::TenantId.eq(tenant_id))
        .filter(projects::Column::PersonalOwnerId.is_null())
        .all(db)
        .await?;
    let visible = if let Some(ids) = guest_ids {
        ids
    } else {
        visible_among_projects(db, tenant_id, &candidates, user_id).await?
    };
    let requested: HashSet<Uuid> = requested.iter().copied().collect();
    Ok(candidates
        .into_iter()
        .filter(|p| visible.contains(&p.id) && (requested.is_empty() || requested.contains(&p.id)))
        .map(|p| (p.id, p))
        .collect())
}

async fn fetch_schedule_relations<C: ConnectionTrait>(
    db: &C,
    task_ids: Vec<Uuid>,
) -> Result<ScheduleRelationsResponse, AppError> {
    let relations = task_relations::Entity::find()
        .from_raw_sql(schedule_relations_statement(task_ids))
        .all(db)
        .await?;
    Ok(schedule_relations_response(relations))
}

fn schedule_relations_statement(task_ids: Vec<Uuid>) -> Statement {
    let statement = task_relations::Entity::find()
        .filter(Expr::cust(
            r#""task_relations"."blocker_task_id" = ANY($1) AND "task_relations"."blocked_task_id" = ANY($1)"#,
        ))
        .order_by_asc(task_relations::Column::CreatedAt)
        .order_by_asc(task_relations::Column::Id)
        .build(DatabaseBackend::Postgres);
    let sql = format!("{} LIMIT {}", statement.sql, MAX_RELATIONS + 1);

    Statement::from_sql_and_values(DatabaseBackend::Postgres, sql, [Value::from(task_ids)])
}

fn schedule_relations_response(
    mut relations: Vec<task_relations::Model>,
) -> ScheduleRelationsResponse {
    let truncated = relations.len() as u64 > MAX_RELATIONS;
    relations.truncate(MAX_RELATIONS as usize);
    ScheduleRelationsResponse {
        relations: relations
            .into_iter()
            .map(|relation| ScheduleRelation {
                from_task_id: relation.blocker_task_id,
                to_task_id: relation.blocked_task_id,
                r#type: "blocks".to_owned(),
            })
            .collect(),
        truncated,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use sea_orm::{DbBackend, DbErr, ExecResult, QueryResult, Statement};

    use super::*;

    #[derive(Default)]
    struct CountingConnection {
        queries: AtomicUsize,
    }

    #[sea_orm::entity::prelude::async_trait::async_trait]
    impl ConnectionTrait for CountingConnection {
        fn get_database_backend(&self) -> DbBackend {
            DbBackend::Postgres
        }

        async fn execute_raw(&self, _: Statement) -> Result<ExecResult, DbErr> {
            Err(DbErr::Custom("execute is not expected".to_owned()))
        }

        async fn execute_unprepared(&self, _: &str) -> Result<ExecResult, DbErr> {
            Err(DbErr::Custom("execute is not expected".to_owned()))
        }

        async fn query_one_raw(&self, _: Statement) -> Result<Option<QueryResult>, DbErr> {
            Err(DbErr::Custom("query_one is not expected".to_owned()))
        }

        async fn query_all_raw(&self, _: Statement) -> Result<Vec<QueryResult>, DbErr> {
            self.queries.fetch_add(1, Ordering::SeqCst);
            Ok(Vec::new())
        }
    }

    fn relation(index: usize) -> task_relations::Model {
        task_relations::Model {
            id: Uuid::new_v4(),
            blocker_task_id: Uuid::new_v4(),
            blocked_task_id: Uuid::new_v4(),
            created_at: (chrono::Utc::now() + chrono::TimeDelta::seconds(index as i64)).into(),
        }
    }

    #[tokio::test]
    async fn relation_query_count_does_not_grow_with_task_count() {
        for task_count in [2, 500] {
            let db = CountingConnection::default();
            let task_ids = (0..task_count).map(|_| Uuid::new_v4()).collect();

            fetch_schedule_relations(&db, task_ids).await.unwrap();

            assert_eq!(db.queries.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn relation_query_uses_one_array_binding_for_more_than_postgres_parameter_limit() {
        let task_ids = (0..32_769).map(|_| Uuid::new_v4()).collect();

        let statement = schedule_relations_statement(task_ids);

        assert_eq!(statement.values.unwrap().0.len(), 1);
        assert_eq!(statement.sql.matches("$1").count(), 2);
        assert!(!statement.sql.contains("$2"));
    }

    #[test]
    fn relation_limit_sets_truncated_and_returns_only_the_limit() {
        let rows = (0..=MAX_RELATIONS as usize)
            .map(relation)
            .collect::<Vec<_>>();
        let first = rows[0].clone();
        let task_ids = rows
            .iter()
            .flat_map(|row| [row.blocker_task_id, row.blocked_task_id])
            .collect();

        let response = schedule_relations_response(rows);

        assert_eq!(response.relations.len(), MAX_RELATIONS as usize);
        assert!(response.truncated);
        assert_eq!(response.relations[0].from_task_id, first.blocker_task_id);
        assert_eq!(response.relations[0].to_task_id, first.blocked_task_id);
        assert_eq!(response.relations[0].r#type, "blocks");

        let statement = schedule_relations_statement(task_ids);
        assert!(statement.sql.contains("LIMIT 1001"));
    }

    #[test]
    fn schedule_selects_do_not_read_description() {
        for query in [
            schedule_task_select(),
            unscheduled_tasks_query(vec![Uuid::new_v4()], &[], false, false),
        ] {
            let sql = query.build(DbBackend::Postgres).sql;
            assert!(sql.contains(r#""title""#), "{sql}");
            assert!(!sql.contains(r#""description""#), "{sql}");
            assert!(!sql.contains(r#""search_vector""#), "{sql}");
        }
    }
}
