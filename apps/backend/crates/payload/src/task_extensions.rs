use chrono::{DateTime, Utc};
use sea_orm::prelude::Uuid;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use validator::Validate;

use crate::tasks::TaskResponse;
use entity::project_task_views::{self, ViewType};
use entity::task_attachments::AttachmentSource;

use crate::or_unknown::OrUnknown;

/// `source` の欄のスキーマ（説明は欄の doc と同じ文）。[`crate::or_unknown::described_schema`] を見よ。
pub(crate) fn attachment_source_schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema>
{
    crate::or_unknown::described_schema::<AttachmentSource>(
        "添付の由来。`manual`（手動）または `body`（Drive の Markdown 本文から抽出）",
    )
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProjectTaskViewResponse {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub project_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub created_by: Uuid,
    pub name: String,
    pub is_shared: bool,
    pub filters: Value,
    pub sort: Value,
    #[schema(inline)]
    pub view_type: OrUnknown<ViewType>,
    #[schema(value_type = String, format = "date-time")]
    pub created_at: DateTime<Utc>,
    #[schema(value_type = String, format = "date-time")]
    pub updated_at: DateTime<Utc>,
}

impl From<project_task_views::Model> for ProjectTaskViewResponse {
    fn from(model: project_task_views::Model) -> Self {
        Self {
            id: model.id,
            project_id: model.project_id,
            created_by: model.created_by,
            name: model.name,
            is_shared: model.is_shared,
            filters: model.filters,
            sort: model.sort,
            view_type: model.view_type.into(),
            created_at: model.created_at.with_timezone(&Utc),
            updated_at: model.updated_at.with_timezone(&Utc),
        }
    }
}

#[derive(Deserialize, ToSchema, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SearchTasksQuery {
    /// 検索語。trim 後に空、255 文字を超える、NUL を含む、空白で分けた語が 30 を超える、
    /// `@名` の語が 10 を超える、のどれかで 400
    #[param(max_length = 255)]
    pub q: String,
    /// 最大件数。100 を超える値は 100 に丸める
    #[serde(default = "default_search_limit")]
    pub limit: u64,
    /// 読み飛ばす件数
    #[serde(default)]
    pub offset: u64,
}

fn default_search_limit() -> u64 {
    20
}

#[derive(Serialize, ToSchema, serde::Deserialize)]
pub struct SearchTaskHit {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub seq_id: i32,
    pub title: String,
    pub highlight: String,
    pub score: f32,
}

#[derive(Serialize, ToSchema, serde::Deserialize)]
pub struct SearchTasksResponse {
    pub tasks: Vec<SearchTaskHit>,
    pub total: u64,
}

#[derive(Deserialize, Serialize, ToSchema, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SimilarTasksQuery {
    /// 比較するタイトル。trim 後に空、255 文字を超える、NUL を含む、のどれかで 400
    pub title: String,
    /// 候補から除くタスク（タスク詳細で自分自身を除く）
    #[serde(default)]
    pub exclude_task_id: Option<Uuid>,
    /// 最大件数。20 を超える値は 20 に丸める
    #[serde(default = "default_similar_limit")]
    pub limit: u64,
}

fn default_similar_limit() -> u64 {
    5
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct SimilarTaskHit {
    /// 一覧の行にそのまま出せるよう、タスクの応答（ステータス・担当・期限・優先度・ラベル）を平らに持つ
    #[serde(flatten)]
    pub task: TaskResponse,
    /// trigram 類似度（0〜1）
    pub score: f32,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct SimilarTasksResponse {
    pub tasks: Vec<SimilarTaskHit>,
}

#[derive(Deserialize, Serialize, ToSchema)]
pub struct BulkUpdateFields {
    #[schema(value_type = Option<String>, format = "uuid")]
    pub status_id: Option<Uuid>,
    #[schema(value_type = Option<String>, format = "uuid")]
    pub assignee_id: Option<Uuid>,
    /// 既存ラベルに追加する ID 一覧（上書きではない）。
    pub add_label_ids: Option<Vec<Uuid>>,
    /// 既存ラベルから外す ID 一覧。未付与・プロジェクト外の ID は単に無視される。
    /// add_label_ids と同じ ID を含む場合は 400
    pub remove_label_ids: Option<Vec<Uuid>>,
    #[schema(value_type = Option<String>, format = "uuid")]
    pub sprint_id: Option<Uuid>,
    #[serde(default)]
    pub clear_sprint_id: bool,
}

#[derive(Validate, Deserialize, Serialize, ToSchema)]
pub struct BulkUpdateRequest {
    #[validate(length(min = 1))]
    pub task_ids: Vec<Uuid>,
    pub update: BulkUpdateFields,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct BulkUpdateResponse {
    pub updated: u32,
    pub failed: Vec<BulkFailure>,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct BulkFailure {
    #[schema(value_type = String, format = "uuid")]
    pub task_id: Uuid,
    pub reason: String,
}

#[derive(Serialize, ToSchema)]
pub struct TaskViewListResponse {
    pub views: Vec<ProjectTaskViewResponse>,
}

#[derive(Validate, Deserialize, ToSchema)]
pub struct CreateTaskViewRequest {
    #[validate(length(min = 1, max = 100))]
    pub name: String,
    #[serde(default)]
    pub is_shared: bool,
    #[serde(default)]
    pub filters: serde_json::Value,
    #[serde(default)]
    pub sort: serde_json::Value,
    #[serde(default = "default_view_type")]
    pub view_type: ViewType,
}

fn default_view_type() -> ViewType {
    ViewType::List
}

#[derive(Validate, Deserialize, ToSchema)]
pub struct UpdateTaskViewRequest {
    #[validate(length(min = 1, max = 100))]
    pub name: Option<String>,
    pub is_shared: Option<bool>,
    pub filters: Option<serde_json::Value>,
    pub sort: Option<serde_json::Value>,
    pub view_type: Option<ViewType>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TaskAttachmentResponse {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub drive_file_id: Uuid,
    pub name: String,
    pub mime_type: String,
    pub size: i64,
    pub url: String,
    #[schema(value_type = String, format = "date-time")]
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// 添付を作成した利用者。解除できるのはこの利用者とテナントのオーナー・`Admin`。
    /// この欄を返さない旧いサーバーの応答では `None`
    #[schema(value_type = Option<String>, format = "uuid", nullable)]
    pub created_by: Option<Uuid>,
    /// 添付の由来。`manual`（手動）または `body`（Drive の Markdown 本文から抽出）
    #[schema(schema_with = attachment_source_schema)]
    pub source: OrUnknown<AttachmentSource>,
}

impl TaskAttachmentResponse {
    /// 添付の行と、結び付いた Drive ファイルの行から応答を組む。
    pub fn from_parts(
        row: entity::task_attachments::Model,
        file: entity::drive_files::Model,
    ) -> Self {
        Self {
            id: row.id,
            drive_file_id: row.drive_file_id,
            url: crate::drive_files::content_url(file.id),
            name: file.name,
            mime_type: file.mime_type,
            size: file.size,
            created_at: row.created_at.with_timezone(&chrono::Utc),
            created_by: Some(row.created_by),
            source: row.source.into(),
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct TaskAttachmentListResponse {
    pub attachments: Vec<TaskAttachmentResponse>,
}

#[derive(Validate, Deserialize, ToSchema)]
pub struct AttachFileRequest {
    #[schema(value_type = String, format = "uuid")]
    pub drive_file_id: Uuid,
}
