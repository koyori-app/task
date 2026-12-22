//! タスクの作業時間のログとタイマー。

use crate::access::is_tenant_admin;
use crate::db::{is_postgres_unique_violation, with_transaction};
use crate::db_handle::DbConn;
use crate::error::AppError;
use chrono::{Duration, Utc};
use entity::{task_timers, tasks, time_logs, users};
use payload::time_tracking::*;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr,
    EntityTrait, FromQueryResult, QueryFilter, QueryOrder, Statement, prelude::Uuid,
};

#[derive(Debug, FromQueryResult)]
struct DeletedTimerRow {
    started_at: chrono::DateTime<Utc>,
}

fn elapsed_minutes_from_start(started_at: chrono::DateTime<Utc>) -> i32 {
    let secs = (Utc::now() - started_at).num_seconds();
    ((secs + 59) / 60).max(1) as i32
}

async fn require_log_owner_or_tenant_admin<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    log: &time_logs::Model,
    auth_user_id: Uuid,
    allow_tenant_admin: bool,
) -> Result<(), AppError> {
    if log.user_id == auth_user_id {
        return Ok(());
    }
    if allow_tenant_admin && is_tenant_admin(db, tenant_id, auth_user_id).await? {
        return Ok(());
    }
    Err(AppError::Forbidden)
}

/// タスクの作業時間ログ（記録日・作成日の新しい順）
pub async fn list_time_logs<C: DbConn>(
    db: &C,
    task_id: Uuid,
) -> Result<Vec<time_logs::Model>, AppError> {
    let db = db.conn();
    Ok(time_logs::Entity::find()
        .filter(time_logs::Column::TaskId.eq(task_id))
        .order_by_desc(time_logs::Column::LoggedAt)
        .order_by_desc(time_logs::Column::CreatedAt)
        .all(db)
        .await?)
}

/// 手動で作業時間ログを足す
pub async fn create_time_log<C: DbConn>(
    db: &C,
    task_id: Uuid,
    user_id: Uuid,
    payload: CreateTimeLogRequest,
) -> Result<time_logs::Model, AppError> {
    let db = db.conn();
    Ok(time_logs::ActiveModel {
        id: Set(Uuid::new_v4()),
        task_id: Set(task_id),
        user_id: Set(user_id),
        logged_minutes: Set(payload.logged_minutes),
        logged_at: Set(payload.logged_at),
        note: Set(payload.note),
        created_at: Set(Utc::now().into()),
    }
    .insert(db)
    .await?)
}

/// 自分の作業時間ログを編集する
pub async fn update_time_log<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    task_id: Uuid,
    log_id: Uuid,
    user_id: Uuid,
    payload: UpdateTimeLogRequest,
) -> Result<time_logs::Model, AppError> {
    let db = db.conn();
    let log = time_logs::Entity::find_by_id(log_id)
        .filter(time_logs::Column::TaskId.eq(task_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    require_log_owner_or_tenant_admin(db, tenant_id, &log, user_id, false).await?;
    let mut active: time_logs::ActiveModel = log.into();
    if let Some(minutes) = payload.logged_minutes {
        active.logged_minutes = Set(minutes);
    }
    if let Some(date) = payload.logged_at {
        active.logged_at = Set(date);
    }
    if payload.clear_note {
        active.note = Set(None);
    } else if let Some(note) = payload.note {
        active.note = Set(Some(note));
    }
    Ok(active.update(db).await?)
}

/// 作業時間ログを消す（自分のログか、テナントのオーナー・`Admin`）
pub async fn delete_time_log<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    task_id: Uuid,
    log_id: Uuid,
    user_id: Uuid,
) -> Result<(), AppError> {
    let db = db.conn();
    let log = time_logs::Entity::find_by_id(log_id)
        .filter(time_logs::Column::TaskId.eq(task_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    require_log_owner_or_tenant_admin(db, tenant_id, &log, user_id, true).await?;
    time_logs::Entity::delete_by_id(log_id).exec(db).await?;
    Ok(())
}

/// タスクの見積もりと実績、ユーザーごとの実績
pub async fn time_summary<C: DbConn>(
    db: &C,
    task: &tasks::Model,
) -> Result<TimeLogSummaryResponse, AppError> {
    let db = db.conn();
    let logs = time_logs::Entity::find()
        .filter(time_logs::Column::TaskId.eq(task.id))
        .all(db)
        .await?;

    let mut by_user_map: std::collections::HashMap<Uuid, i32> = std::collections::HashMap::new();
    let mut actual_minutes = 0i32;
    for log in &logs {
        actual_minutes += log.logged_minutes;
        *by_user_map.entry(log.user_id).or_insert(0) += log.logged_minutes;
    }

    let user_ids: Vec<Uuid> = by_user_map.keys().copied().collect();
    let user_rows = if user_ids.is_empty() {
        vec![]
    } else {
        users::Entity::find()
            .filter(users::Column::Id.is_in(user_ids))
            .all(db)
            .await?
    };
    let user_names: std::collections::HashMap<Uuid, String> =
        user_rows.into_iter().map(|u| (u.id, u.username)).collect();

    let by_user = by_user_map
        .into_iter()
        .map(|(user_id, minutes)| UserTimeSummary {
            name: user_names
                .get(&user_id)
                .cloned()
                .unwrap_or_else(|| "unknown".into()),
            user_id,
            minutes,
        })
        .collect();

    let estimated = task.estimated_minutes;
    let remaining = estimated.map(|e| e - actual_minutes);
    let is_over = estimated.is_some_and(|e| actual_minutes > e);

    Ok(TimeLogSummaryResponse {
        estimated_minutes: estimated,
        actual_minutes,
        remaining_minutes: remaining,
        is_over,
        by_user,
    })
}

/// タイマーを始める。既に動いていれば Conflict
pub async fn start_timer<C: DbConn>(
    db: &C,
    task_id: Uuid,
    user_id: Uuid,
) -> Result<task_timers::Model, AppError> {
    let db = db.conn();
    let existing = task_timers::Entity::find()
        .filter(task_timers::Column::TaskId.eq(task_id))
        .filter(task_timers::Column::UserId.eq(user_id))
        .one(db)
        .await?;
    if existing.is_some() {
        return Err(AppError::Conflict);
    }
    match (task_timers::ActiveModel {
        task_id: Set(task_id),
        user_id: Set(user_id),
        started_at: Set(Utc::now().into()),
    })
    .insert(db)
    .await
    {
        Ok(timer) => Ok(timer),
        Err(DbErr::RecordNotInserted) => Err(AppError::Conflict),
        Err(e) if is_postgres_unique_violation(&e) => Err(AppError::Conflict),
        Err(e) => Err(e.into()),
    }
}

/// タイマーを止めて、経過時間を作業時間ログにする。タイマーが無ければ Conflict
pub async fn stop_timer(
    db: &impl DbConn<Conn = DatabaseConnection>,
    task_id: Uuid,
    user_id: Uuid,
) -> Result<time_logs::Model, AppError> {
    let db = db.conn();
    with_transaction::<time_logs::Model, AppError, _>(db, |txn| {
        Box::pin(async move {
            let deleted = DeletedTimerRow::find_by_statement(Statement::from_sql_and_values(
                txn.get_database_backend(),
                "DELETE FROM task_timers \
                 WHERE task_id = $1 AND user_id = $2 \
                 RETURNING started_at",
                vec![task_id.into(), user_id.into()],
            ))
            .one(txn)
            .await?;

            let timer = match deleted {
                Some(row) => row,
                None => return Err(AppError::Conflict),
            };
            let logged_minutes = elapsed_minutes_from_start(timer.started_at);
            let logged_at = (Utc::now() + Duration::hours(9)).date_naive();
            let log = time_logs::ActiveModel {
                id: Set(Uuid::new_v4()),
                task_id: Set(task_id),
                user_id: Set(user_id),
                logged_minutes: Set(logged_minutes),
                logged_at: Set(logged_at),
                note: Set(None),
                created_at: Set(Utc::now().into()),
            }
            .insert(txn)
            .await?;
            Ok(log)
        })
    })
    .await
}

/// 自分のタイマーが動いているかと、その経過時間
pub async fn timer_status<C: DbConn>(
    db: &C,
    task_id: Uuid,
    user_id: Uuid,
) -> Result<TimerStatusResponse, AppError> {
    let db = db.conn();
    let timer = task_timers::Entity::find()
        .filter(task_timers::Column::TaskId.eq(task_id))
        .filter(task_timers::Column::UserId.eq(user_id))
        .one(db)
        .await?;
    Ok(match timer {
        Some(t) => TimerStatusResponse {
            is_running: true,
            started_at: Some(t.started_at.with_timezone(&Utc)),
            elapsed_minutes: Some(elapsed_minutes_from_start(t.started_at.with_timezone(&Utc))),
        },
        None => TimerStatusResponse {
            is_running: false,
            started_at: None,
            elapsed_minutes: None,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    /// 端数は切り上げ、開始直後や未来の開始時刻でも 0 分にはしない。
    #[test]
    fn elapsed_minutes_from_start_rounds_up_and_never_returns_zero() {
        for (seconds, expected) in [(0, 1), (59, 1), (60, 1), (61, 2), (-30, 1)] {
            assert_eq!(
                elapsed_minutes_from_start(Utc::now() - Duration::seconds(seconds)),
                expected,
                "{seconds}s"
            );
        }
    }
}
