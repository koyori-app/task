//! タスクの説明文の変更履歴（版）の DTO。

use chrono::{DateTime, Utc};
use sea_orm::prelude::Uuid;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::users::UserSummary;

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct TaskDescriptionRevisionSummary {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "date-time")]
    pub created_at: DateTime<Utc>,
    /// 書いた人。GitHub の取り込みや補完の版、退会した人の版は null
    pub editor: Option<UserSummary>,
    /// 呼び出した人がこの版を削除できるか（最新の版は常に false）
    pub can_delete: bool,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ListTaskDescriptionRevisionsResponse {
    /// 新しい順
    pub revisions: Vec<TaskDescriptionRevisionSummary>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct TaskDescriptionRevisionResponse {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "date-time")]
    pub created_at: DateTime<Utc>,
    pub editor: Option<UserSummary>,
    /// その時点の説明文の全文（空の説明文は空文字）
    pub body: String,
}
