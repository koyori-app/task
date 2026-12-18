//! ドキュメントの変更履歴（版）の DTO。

use chrono::{DateTime, Utc};
use sea_orm::prelude::Uuid;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::users::UserSummary;

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct FileRevisionSummary {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "date-time")]
    pub created_at: DateTime<Utc>,
    #[schema(value_type = String, format = "date-time")]
    pub updated_at: DateTime<Utc>,
    pub editors: Vec<UserSummary>,
    /// 本文のバイト数
    pub size: i64,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ListFileRevisionsResponse {
    /// 新しい順
    pub revisions: Vec<FileRevisionSummary>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct FileRevisionResponse {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "date-time")]
    pub created_at: DateTime<Utc>,
    #[schema(value_type = String, format = "date-time")]
    pub updated_at: DateTime<Utc>,
    pub editors: Vec<UserSummary>,
    pub body: String,
}
