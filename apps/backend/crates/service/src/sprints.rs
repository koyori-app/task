//! スプリントの一覧・作成・取得・更新・削除・開始・完了と、タスクの割り当て。

use crate::db_handle::DbConn;
use std::collections::HashSet;

use crate::error::AppError;
use chrono::{NaiveDate, NaiveTime};
use entity::sprints::SprintStatus;
use entity::{project_statuses, projects, sprints, tasks};
use payload::sprints::*;
use payload::tasks::TaskResponse;
use sea_orm::sea_query::LockType;
use sea_orm::{
    ActiveModelTrait,
    ActiveValue::Set,
    ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, FromQueryResult, QueryFilter,
    QueryOrder, QuerySelect, Select, TransactionTrait,
    prelude::{DateTimeWithTimeZone, Uuid},
};

/// スプリントの期間（終了日 − 開始日）の上限。スケジュール API の範囲と同じ
const MAX_SPRINT_DAYS: i64 = 92;

fn validate_date_range(start: NaiveDate, end: NaiveDate) -> Result<(), AppError> {
    if start > end || (end - start).num_days() > MAX_SPRINT_DAYS {
        return Err(AppError::BadRequest);
    }
    Ok(())
}

fn parse_sprint_status(value: &str) -> Result<SprintStatus, AppError> {
    match value {
        "planning" => Ok(SprintStatus::Planning),
        "active" => Ok(SprintStatus::Active),
        "completed" => Ok(SprintStatus::Completed),
        _ => Err(AppError::BadRequest),
    }
}

fn end_of_day_utc(date: NaiveDate) -> chrono::DateTime<chrono::Utc> {
    date.and_time(NaiveTime::from_hms_opt(23, 59, 59).unwrap())
        .and_utc()
}

async fn load_sprint<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    id: Uuid,
) -> Result<sprints::Model, AppError> {
    sprints::Entity::find_by_id(id)
        .filter(sprints::Column::ProjectId.eq(project_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)
}

async fn done_status_ids<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
) -> Result<HashSet<Uuid>, AppError> {
    Ok(project_statuses::Entity::find()
        .filter(project_statuses::Column::ProjectId.eq(project_id))
        .filter(
            project_statuses::Column::Category.eq(entity::project_statuses::StatusCategory::Done),
        )
        .all(db)
        .await?
        .into_iter()
        .map(|s| s.id)
        .collect())
}

/// 件数とバーンダウンに要る列
#[derive(FromQueryResult)]
struct SprintTaskRow {
    status_id: Uuid,
    created_at: DateTimeWithTimeZone,
    completed_at: Option<DateTimeWithTimeZone>,
}

/// スプリントのタスクから `SprintTaskRow` の列だけを選ぶ（説明文などは読まない）
fn sprint_task_select(sprint_id: Uuid) -> Select<tasks::Entity> {
    tasks::Entity::find()
        .select_only()
        .columns([
            tasks::Column::StatusId,
            tasks::Column::CreatedAt,
            tasks::Column::CompletedAt,
        ])
        .filter(tasks::Column::SprintId.eq(sprint_id))
        .filter(tasks::Column::DeletedAt.is_null())
}

fn build_burndown(
    sprint: &sprints::Model,
    sprint_tasks: &[SprintTaskRow],
    done_statuses: &HashSet<Uuid>,
) -> Vec<BurndownPoint> {
    let today = chrono::Utc::now().date_naive();
    let end_cap = if sprint.end_date < today {
        sprint.end_date
    } else {
        today
    };

    if sprint.start_date > end_cap {
        return Vec::new();
    }

    let start_naive = sprint.start_date;
    let total_at_start = sprint_tasks
        .iter()
        .filter(|t| t.created_at.date_naive() <= start_naive)
        .count();
    let span_days = (sprint.end_date - sprint.start_date).num_days();
    let mut points = Vec::new();
    // 上限より長い既存のスプリントでは、直近の日だけを返す
    let mut cursor = end_cap
        .checked_sub_signed(chrono::Duration::days(MAX_SPRINT_DAYS))
        .map_or(sprint.start_date, |d| d.max(sprint.start_date));

    while cursor <= end_cap {
        let day_offset = (cursor - sprint.start_date).num_days();
        let ideal_remaining = if span_days <= 0 || total_at_start == 0 {
            0
        } else {
            let remaining_ratio = 1.0 - (day_offset as f64 / span_days as f64);
            (total_at_start as f64 * remaining_ratio).round() as i32
        };

        let eod = end_of_day_utc(cursor);
        let actual_remaining = sprint_tasks
            .iter()
            .filter(|t| {
                let created_date = t.created_at.date_naive();
                let created_on_or_before = created_date <= cursor;
                if !created_on_or_before {
                    return false;
                }
                if done_statuses.contains(&t.status_id) {
                    t.completed_at.is_none_or(|completed_at| completed_at > eod)
                } else {
                    true
                }
            })
            .count();

        points.push(BurndownPoint {
            date: cursor,
            ideal_remaining,
            actual_remaining,
        });

        cursor += chrono::Duration::days(1);
    }

    points
}

async fn build_sprint_detail<C: ConnectionTrait>(
    db: &C,
    sprint: sprints::Model,
    public: bool,
) -> Result<SprintDetail, AppError> {
    let done_statuses = done_status_ids(db, sprint.project_id).await?;
    let mut query = sprint_task_select(sprint.id);
    if public {
        query = query.filter(tasks::Column::MembersOnly.eq(false));
    }
    let sprint_tasks = query.into_model::<SprintTaskRow>().all(db).await?;

    let total = sprint_tasks.len();
    let done = sprint_tasks
        .iter()
        .filter(|t| done_statuses.contains(&t.status_id))
        .count();
    let in_progress = total.saturating_sub(done);

    let burndown = build_burndown(&sprint, &sprint_tasks, &done_statuses);

    Ok(SprintDetail {
        sprint: sprint.into(),
        task_counts: SprintTaskCounts {
            total,
            done,
            in_progress,
        },
        burndown,
    })
}

/// プロジェクトのスプリント。`status` があればその状態のものだけ
pub async fn list_sprints<C: DbConn>(
    db: &C,
    project_id: Uuid,
    status: Option<&str>,
) -> Result<Vec<sprints::Model>, AppError> {
    let db = db.conn();
    let mut query = sprints::Entity::find().filter(sprints::Column::ProjectId.eq(project_id));
    if let Some(status) = status {
        let status = parse_sprint_status(status)?;
        query = query.filter(sprints::Column::Status.eq(status));
    }
    Ok(query.all(db).await?)
}

/// planning のスプリントを作る
pub async fn create_sprint<C: DbConn>(
    db: &C,
    project_id: Uuid,
    created_by: Uuid,
    payload: CreateSprintRequest,
) -> Result<sprints::Model, AppError> {
    let db = db.conn();
    validate_date_range(payload.start_date, payload.end_date)?;

    Ok(sprints::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id),
        name: Set(payload.name),
        goal: Set(payload.goal),
        start_date: Set(payload.start_date),
        end_date: Set(payload.end_date),
        status: Set(SprintStatus::Planning),
        created_by: Set(created_by),
        created_at: Set(chrono::Utc::now().into()),
        updated_at: Set(chrono::Utc::now().into()),
    }
    .insert(db)
    .await?)
}

/// スプリントの詳細（タスクの件数とバーンダウン）
pub async fn get_sprint_detail<C: DbConn>(
    db: &C,
    project_id: Uuid,
    id: Uuid,
    read: &crate::access::ProjectRead,
) -> Result<SprintDetail, AppError> {
    let db = db.conn();
    let sprint = load_sprint(db, project_id, id).await?;
    build_sprint_detail(db, sprint, read.is_public()).await
}

/// planning のスプリントを更新する
pub async fn update_sprint(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: Uuid,
    id: Uuid,
    payload: UpdateSprintRequest,
) -> Result<sprints::Model, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;

    let sprint = sprints::Entity::find_by_id(id)
        .filter(sprints::Column::ProjectId.eq(project_id))
        .lock(LockType::Update)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    if sprint.status != SprintStatus::Planning {
        return Err(AppError::Conflict);
    }

    // 日付を送らない更新は、上限より長い既存のスプリントでも通す
    if payload.start_date.is_some() || payload.end_date.is_some() {
        let start = payload.start_date.unwrap_or(sprint.start_date);
        let end = payload.end_date.unwrap_or(sprint.end_date);
        validate_date_range(start, end)?;
    }

    let mut active: sprints::ActiveModel = sprint.into();
    if let Some(v) = payload.name {
        active.name = Set(v);
    }
    if payload.clear_goal {
        active.goal = Set(None);
    } else if let Some(v) = payload.goal {
        active.goal = Set(Some(v));
    }
    if let Some(v) = payload.start_date {
        active.start_date = Set(v);
    }
    if let Some(v) = payload.end_date {
        active.end_date = Set(v);
    }
    active.updated_at = Set(chrono::Utc::now().into());

    let updated = active.update(&txn).await?;
    txn.commit().await?;
    Ok(updated)
}

/// planning のスプリントを消す
pub async fn delete_sprint(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: Uuid,
    id: Uuid,
) -> Result<(), AppError> {
    let db = db.conn();
    let txn = db.begin().await?;

    let sprint = sprints::Entity::find_by_id(id)
        .filter(sprints::Column::ProjectId.eq(project_id))
        .lock(LockType::Update)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    if sprint.status != SprintStatus::Planning {
        return Err(AppError::Conflict);
    }

    // 外部キーの ON DELETE SET NULL はタスク行を物理順に書くので、先に ID 順で取る。削除済みのタスクも書かれるので含める
    tasks::Entity::find()
        .filter(tasks::Column::SprintId.eq(id))
        .order_by_asc(tasks::Column::Id)
        .lock(LockType::NoKeyUpdate)
        .all(&txn)
        .await?;

    sprints::Entity::delete_by_id(id).exec(&txn).await?;
    txn.commit().await?;
    Ok(())
}

/// planning のスプリントを active にする。active は 1 プロジェクトに 1 つまで
pub async fn start_sprint(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: Uuid,
    id: Uuid,
) -> Result<sprints::Model, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;

    // The sprint row cannot be the mutex: another start locks a different sprint.
    // Serialize on the project row; NO KEY UPDATE so task FK checks (KEY SHARE) don't wait.
    projects::Entity::find_by_id(project_id)
        .lock(LockType::NoKeyUpdate)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;

    let sprint = sprints::Entity::find_by_id(id)
        .filter(sprints::Column::ProjectId.eq(project_id))
        .lock(LockType::Update)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    if sprint.status != SprintStatus::Planning {
        return Err(AppError::Conflict);
    }

    let active_exists = sprints::Entity::find()
        .filter(sprints::Column::ProjectId.eq(project_id))
        .filter(sprints::Column::Status.eq(SprintStatus::Active))
        .one(&txn)
        .await?;
    if active_exists.is_some() {
        return Err(AppError::Conflict);
    }

    let mut active: sprints::ActiveModel = sprint.into();
    active.status = Set(SprintStatus::Active);
    active.updated_at = Set(chrono::Utc::now().into());
    let updated = active.update(&txn).await?;
    txn.commit().await?;
    Ok(updated)
}

/// active のスプリントを完了し、未完了のタスクをバックログか別のスプリントへ移す
pub async fn complete_sprint(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: Uuid,
    id: Uuid,
    payload: CompleteSprintRequest,
) -> Result<sprints::Model, AppError> {
    let db = db.conn();
    if payload.move_incomplete_to_backlog && payload.move_incomplete_to_sprint_id.is_some() {
        return Err(AppError::BadRequest);
    }

    if let Some(target_id) = payload.move_incomplete_to_sprint_id
        && target_id == id
    {
        return Err(AppError::BadRequest);
    }

    let txn = db.begin().await?;

    let mut sprint_ids = vec![id];
    if let Some(target_id) = payload.move_incomplete_to_sprint_id {
        sprint_ids.push(target_id);
        sprint_ids.sort();
    }
    let locked_sprints = sprints::Entity::find()
        .filter(sprints::Column::ProjectId.eq(project_id))
        .filter(sprints::Column::Id.is_in(sprint_ids))
        .order_by_asc(sprints::Column::Id)
        .lock(LockType::Update)
        .all(&txn)
        .await?;
    let sprint = locked_sprints
        .iter()
        .find(|sprint| sprint.id == id)
        .cloned()
        .ok_or(AppError::NotFound)?;
    if sprint.status != SprintStatus::Active {
        return Err(AppError::Conflict);
    }
    if let Some(target_id) = payload.move_incomplete_to_sprint_id {
        let target = locked_sprints
            .iter()
            .find(|sprint| sprint.id == target_id)
            .ok_or(AppError::NotFound)?;
        if target.status == SprintStatus::Completed {
            return Err(AppError::BadRequest);
        }
    }

    // 完了済みのタスクも ID 順にロックしてから区分を読む。タスク行を持つ間は、居るステータスの完了区分が動かない
    let sprint_tasks = tasks::Entity::find()
        .filter(tasks::Column::SprintId.eq(id))
        .filter(tasks::Column::DeletedAt.is_null())
        .order_by_asc(tasks::Column::Id)
        .lock(LockType::NoKeyUpdate)
        .all(&txn)
        .await?;
    let done_statuses = done_status_ids(&txn, project_id).await?;
    let incomplete = sprint_tasks
        .into_iter()
        .filter(|t| !done_statuses.contains(&t.status_id))
        .collect::<Vec<_>>();

    let new_sprint_id = if payload.move_incomplete_to_backlog {
        None
    } else {
        payload.move_incomplete_to_sprint_id
    };

    for task in incomplete {
        let mut active: tasks::ActiveModel = task.into();
        active.sprint_id = Set(new_sprint_id);
        active.updated_at = Set(chrono::Utc::now().into());
        active.update(&txn).await?;
    }

    let mut active: sprints::ActiveModel = sprint.into();
    active.status = Set(SprintStatus::Completed);
    active.updated_at = Set(chrono::Utc::now().into());
    let updated = active.update(&txn).await?;

    txn.commit().await?;
    Ok(updated)
}

/// タスクをスプリントへ割り当てる。割り当てたタスクの応答を返す
pub async fn assign_tasks_to_sprint(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: Uuid,
    id: Uuid,
    task_ids: Vec<Uuid>,
) -> Result<Vec<TaskResponse>, AppError> {
    let db = db.conn();
    let unique_ids: Vec<Uuid> = {
        let mut ids = task_ids;
        ids.sort();
        ids.dedup();
        ids
    };

    let txn = db.begin().await?;
    let sprint = sprints::Entity::find_by_id(id)
        .filter(sprints::Column::ProjectId.eq(project_id))
        .lock(LockType::Update)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    if sprint.status == SprintStatus::Completed {
        return Err(AppError::Conflict);
    }

    let found = tasks::Entity::find()
        .filter(tasks::Column::Id.is_in(unique_ids.clone()))
        .filter(tasks::Column::ProjectId.eq(project_id))
        .filter(tasks::Column::DeletedAt.is_null())
        .order_by_asc(tasks::Column::Id)
        .lock(LockType::NoKeyUpdate)
        .all(&txn)
        .await?;

    // 待つ間に削除されたタスクは条件から外れ、件数が合わなくなる
    if found.len() != unique_ids.len() {
        return Err(AppError::NotFound);
    }

    let mut updated = Vec::with_capacity(found.len());
    for task in found {
        let mut active: tasks::ActiveModel = task.into();
        active.sprint_id = Set(Some(id));
        active.updated_at = Set(chrono::Utc::now().into());
        updated.push(active.update(&txn).await?);
    }

    txn.commit().await?;
    crate::task_responses::build_task_responses(db, updated).await
}

#[cfg(test)]
mod tests {
    use sea_orm::{DbBackend, QueryTrait};

    use super::*;

    #[test]
    fn sprint_task_select_reads_only_the_columns_for_counts_and_burndown() {
        let sql = sprint_task_select(Uuid::new_v4())
            .build(DbBackend::Postgres)
            .sql;
        for column in [r#""status_id""#, r#""created_at""#, r#""completed_at""#] {
            assert!(sql.contains(column), "{sql}");
        }
        assert!(!sql.contains(r#""description""#), "{sql}");
        assert!(!sql.contains(r#""title""#), "{sql}");
    }
}
