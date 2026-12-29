use chrono::{DateTime, NaiveDate, Utc};
use sea_orm::prelude::Uuid;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use validator::Validate;

use entity::{task_timers, time_logs};

/// 作業時間ログ 1 件の上限（1 日ぶん）。DB の `time_logs_logged_minutes_check` と同じ値
pub const MAX_LOGGED_MINUTES: i32 = 1440;
/// 作業時間ログのメモの上限（文字数）
pub const MAX_NOTE_LEN: u64 = 2000;

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct TimeLogResponse {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub task_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub user_id: Uuid,
    pub logged_minutes: i32,
    #[schema(value_type = String, format = "date")]
    pub logged_at: NaiveDate,
    #[schema(nullable)]
    pub note: Option<String>,
    #[schema(value_type = String, format = "date-time")]
    pub created_at: DateTime<Utc>,
}

impl From<time_logs::Model> for TimeLogResponse {
    fn from(model: time_logs::Model) -> Self {
        Self {
            id: model.id,
            task_id: model.task_id,
            user_id: model.user_id,
            logged_minutes: model.logged_minutes,
            logged_at: model.logged_at,
            note: model.note,
            created_at: model.created_at.with_timezone(&Utc),
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct TaskTimerResponse {
    #[schema(value_type = String, format = "uuid")]
    pub task_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub user_id: Uuid,
    #[schema(value_type = String, format = "date-time")]
    pub started_at: DateTime<Utc>,
}

impl From<task_timers::Model> for TaskTimerResponse {
    fn from(model: task_timers::Model) -> Self {
        Self {
            task_id: model.task_id,
            user_id: model.user_id,
            started_at: model.started_at.with_timezone(&Utc),
        }
    }
}

#[derive(Validate, Deserialize, ToSchema)]
pub struct CreateTimeLogRequest {
    #[validate(range(min = 1, max = MAX_LOGGED_MINUTES))]
    #[schema(minimum = 1, maximum = 1440)]
    // utoipa はリテラルしか受けない。MAX_LOGGED_MINUTES と同じ値
    pub logged_minutes: i32,
    #[schema(value_type = String, format = "date")]
    pub logged_at: NaiveDate,
    #[validate(length(max = MAX_NOTE_LEN))]
    #[schema(max_length = 2000)]
    // MAX_NOTE_LEN と同じ値
    pub note: Option<String>,
}

#[derive(Validate, Deserialize, ToSchema)]
pub struct UpdateTimeLogRequest {
    #[validate(range(min = 1, max = MAX_LOGGED_MINUTES))]
    #[schema(minimum = 1, maximum = 1440)]
    // utoipa はリテラルしか受けない。MAX_LOGGED_MINUTES と同じ値
    pub logged_minutes: Option<i32>,
    #[schema(value_type = Option<String>, format = "date")]
    pub logged_at: Option<NaiveDate>,
    #[validate(length(max = MAX_NOTE_LEN))]
    #[schema(max_length = 2000)]
    // MAX_NOTE_LEN と同じ値
    pub note: Option<String>,
    #[serde(default)]
    pub clear_note: bool,
}

#[derive(Serialize, ToSchema)]
pub struct TimeLogSummaryResponse {
    pub estimated_minutes: Option<i32>,
    pub actual_minutes: i32,
    pub remaining_minutes: Option<i32>,
    pub is_over: bool,
    pub by_user: Vec<UserTimeSummary>,
}

#[derive(Serialize, ToSchema)]
pub struct UserTimeSummary {
    #[schema(value_type = String, format = "uuid")]
    pub user_id: Uuid,
    pub name: String,
    pub minutes: i32,
}

#[derive(Serialize, ToSchema)]
pub struct TimerStatusResponse {
    pub is_running: bool,
    #[schema(value_type = Option<String>, format = "date-time")]
    pub started_at: Option<chrono::DateTime<Utc>>,
    pub elapsed_minutes: Option<i32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_and_update_accept_only_values_within_the_limits() {
        for (minutes, note_len, ok) in [
            (0, 0, false),
            (1, 0, true),
            (1440, 0, true),
            (1441, 0, false),
            (1, 2000, true),
            (1, 2001, false),
        ] {
            let note = Some("あ".repeat(note_len));
            let create = CreateTimeLogRequest {
                logged_minutes: minutes,
                logged_at: NaiveDate::default(),
                note: note.clone(),
            };
            let update = UpdateTimeLogRequest {
                logged_minutes: Some(minutes),
                logged_at: None,
                note,
                clear_note: false,
            };
            assert_eq!(
                create.validate().is_ok(),
                ok,
                "create {minutes} / {note_len}"
            );
            assert_eq!(
                update.validate().is_ok(),
                ok,
                "update {minutes} / {note_len}"
            );
        }
    }
}
