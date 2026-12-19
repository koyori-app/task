//! アクティビティの INSERT。`events` の dispatch だけが呼ぶ。

use payload::task_activities::ActivityEvent;
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ConnectionTrait, Statement, prelude::Uuid};

use crate::error::AppError;
use entity::task_activities;

pub(super) async fn record_activity<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
    user_id: Option<Uuid>,
    activity: &ActivityEvent,
) -> Result<(), AppError> {
    let (event_type, payload) = activity.clone().into_row();
    task_activities::ActiveModel {
        id: Set(Uuid::new_v4()),
        task_id: Set(task_id),
        user_id: Set(user_id),
        event_type: Set(event_type),
        payload: Set(payload),
        created_at: Set(chrono::Utc::now().into()),
        dedupe_key: Set(None),
    }
    .insert(db)
    .await?;
    Ok(())
}

/// 連携由来の出来事を、同じ `dedupe_key` につき 1 回だけ積む
/// （docs/dev/features/tasks/github-tasks/index.md の「アクティビティ」）。
///
/// 既存行を数えて判定しない。並行する 2 つの処理の事前確認はすれ違うが、UNIQUE はすれ違わない。
pub(super) async fn record_activity_once<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
    user_id: Option<Uuid>,
    activity: &ActivityEvent,
    dedupe_key: &str,
) -> Result<(), AppError> {
    let (event_type, payload) = activity.clone().into_row();
    db.execute_raw(Statement::from_sql_and_values(
        db.get_database_backend(),
        "INSERT INTO task_activities (id, task_id, user_id, event_type, payload, created_at, dedupe_key)
         VALUES ($1, $2, $3, $4, $5, now(), $6)
         ON CONFLICT (dedupe_key) DO NOTHING",
        [
            Uuid::new_v4().into(),
            task_id.into(),
            user_id.into(),
            event_type.into(),
            payload.into(),
            dedupe_key.into(),
        ],
    ))
    .await?;
    Ok(())
}
