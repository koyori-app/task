use chrono::{DateTime, Utc};
use sea_orm::prelude::Uuid;
use serde::Deserialize;
use utoipa::ToSchema;
use validator::Validate;

use entity::project_statuses::{self, StatusCategory};
use entity::projects;

use crate::or_unknown::OrUnknown;

#[derive(Debug, Clone, serde::Serialize, ToSchema, serde::Deserialize)]
pub struct ProjectStatusResponse {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub project_id: Uuid,
    pub name: String,
    pub color: String,
    pub position: i16,
    // 旧い版のサーバーは返さない。新しい CLI が旧いサーバーの一覧を読めるよう、欠けたら todo で受ける
    #[serde(default = "default_category")]
    #[schema(inline, required = true)]
    pub category: OrUnknown<StatusCategory>,
    /// 導出値。プロジェクトの既定のステータスがこの行を指すか
    pub is_default: bool,
    /// 導出値。`category` が `done` か
    pub is_done_state: bool,
    /// 導出値。「完了にする」操作で使う完了ステータス（プロジェクトの既定の完了）がこの行を指すか
    pub is_default_done: bool,
    #[schema(value_type = String, format = "date-time")]
    pub created_at: DateTime<Utc>,
}

fn default_category() -> OrUnknown<StatusCategory> {
    StatusCategory::default().into()
}

impl ProjectStatusResponse {
    /// `project` はステータスと同じプロジェクトの、書いた後の行
    pub fn from_parts(model: project_statuses::Model, project: &projects::Model) -> Self {
        Self {
            id: model.id,
            project_id: model.project_id,
            is_default: project.default_status_id == Some(model.id),
            is_done_state: model.is_done(),
            is_default_done: project.default_done_status_id == Some(model.id),
            name: model.name,
            color: model.color,
            position: model.position,
            category: model.category.into(),
            created_at: model.created_at.with_timezone(&Utc),
        }
    }
}

#[derive(Validate, Deserialize, ToSchema)]
pub struct CreateStatusRequest {
    #[validate(length(min = 1, max = 100))]
    pub name: String,
    #[validate(regex(path = "common::validation::COLOR_REGEX"))]
    pub color: String,
    pub position: i16,
    #[serde(default)]
    pub category: StatusCategory,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub is_default_done: bool,
}

#[derive(Validate, Deserialize, ToSchema)]
pub struct UpdateStatusRequest {
    #[validate(length(min = 1, max = 100))]
    pub name: Option<String>,
    #[validate(regex(path = "common::validation::COLOR_REGEX"))]
    pub color: Option<String>,
    pub position: Option<i16>,
    pub category: Option<StatusCategory>,
    pub is_default: Option<bool>,
    pub is_default_done: Option<bool>,
}

#[derive(Deserialize, ToSchema)]
pub struct ReorderRequest {
    pub ids: Vec<Uuid>,
}

#[derive(Deserialize, ToSchema)]
pub struct DeleteStatusQuery {
    pub migrate_to_status_id: Option<Uuid>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(default: Option<Uuid>, done: Option<Uuid>) -> projects::Model {
        projects::Model {
            id: Uuid::nil(),
            name: "p".into(),
            description: String::new(),
            tenant_id: Uuid::nil(),
            icon_emoji: None,
            icon_url: None,
            icon_storage_key: None,
            key: "P".into(),
            personal_owner_id: None,
            inherit_tenant_members: true,
            default_status_id: default,
            default_done_status_id: done,
            is_public: false,
            public_attachments: false,
            public_reviews: false,
            auto_progress_on_done: false,
        }
    }

    fn status(n: u128, category: StatusCategory) -> project_statuses::Model {
        project_statuses::Model {
            id: Uuid::from_u128(n),
            project_id: Uuid::nil(),
            name: format!("s{n}"),
            color: "#000000".into(),
            position: 0,
            created_at: Utc::now().into(),
            category,
        }
    }

    #[test]
    fn response_from_an_older_server_without_category_still_parses() {
        let old: ProjectStatusResponse = serde_json::from_value(serde_json::json!({
            "id": Uuid::nil(), "project_id": Uuid::nil(), "name": "Done", "color": "#000000",
            "position": 0, "is_default": false, "is_done_state": true, "is_default_done": true,
            "is_review_state": false, "is_in_progress_state": false,
            "created_at": "2026-01-01T00:00:00Z",
        }))
        .unwrap();
        assert!(old.is_done_state && old.is_default_done);
    }

    #[test]
    fn response_with_a_category_this_version_does_not_know_still_parses() {
        let newer: ProjectStatusResponse = serde_json::from_value(serde_json::json!({
            "id": Uuid::nil(), "project_id": Uuid::nil(), "name": "Blocked", "color": "#000000",
            "position": 0, "category": "blocked", "is_default": false, "is_done_state": false,
            "is_default_done": false, "created_at": "2026-01-01T00:00:00Z",
        }))
        .unwrap();
        assert_eq!(newer.category, OrUnknown::Unknown("blocked".into()));
    }

    #[test]
    fn from_parts_derives_flags_from_category_and_project_pointers() {
        let pointed = project(Some(Uuid::from_u128(1)), Some(Uuid::from_u128(2)));

        let default = ProjectStatusResponse::from_parts(status(1, StatusCategory::Todo), &pointed);
        assert!(default.is_default && !default.is_done_state && !default.is_default_done);

        let done = ProjectStatusResponse::from_parts(status(2, StatusCategory::Done), &pointed);
        assert!(!done.is_default && done.is_done_state && done.is_default_done);

        // 既定でない完了は、完了ではあるが既定の完了ではない
        let other = ProjectStatusResponse::from_parts(status(3, StatusCategory::Done), &pointed);
        assert!(!other.is_default && other.is_done_state && !other.is_default_done);

        // ポインターが NULL なら、どの行も既定ではない
        let unset = project(None, None);
        let done = ProjectStatusResponse::from_parts(status(2, StatusCategory::Done), &unset);
        assert!(!done.is_default && done.is_done_state && !done.is_default_done);
    }
}
