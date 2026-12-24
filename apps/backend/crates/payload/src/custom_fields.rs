use chrono::{DateTime, Utc};
use sea_orm::prelude::Uuid;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use validator::Validate;

use crate::or_unknown::OrUnknown;
use entity::project_custom_fields;

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProjectCustomFieldResponse {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub project_id: Uuid,
    pub name: String,
    pub field_type: project_custom_fields::CustomFieldType,
    #[schema(nullable)]
    pub options: Option<Value>,
    pub is_required: bool,
    pub position: i16,
    #[schema(value_type = String, format = "date-time")]
    pub created_at: DateTime<Utc>,
}

impl From<project_custom_fields::Model> for ProjectCustomFieldResponse {
    fn from(model: project_custom_fields::Model) -> Self {
        Self {
            id: model.id,
            project_id: model.project_id,
            name: model.name,
            field_type: model.field_type,
            options: model.options,
            is_required: model.is_required,
            position: model.position,
            created_at: model.created_at.with_timezone(&Utc),
        }
    }
}

#[derive(Validate, Deserialize, ToSchema)]
pub struct CreateCustomFieldRequest {
    #[validate(length(min = 1, max = 100))]
    pub name: String,
    pub field_type: project_custom_fields::CustomFieldType,
    pub options: Option<Value>,
    #[serde(default)]
    pub is_required: bool,
    pub position: Option<i16>,
}

#[derive(Validate, Deserialize, ToSchema)]
pub struct UpdateCustomFieldRequest {
    #[validate(length(min = 1, max = 100))]
    pub name: Option<String>,
    pub options: Option<Value>,
    pub is_required: Option<bool>,
    pub position: Option<i16>,
}

#[derive(Serialize, ToSchema)]
pub struct CustomFieldListResponse {
    pub fields: Vec<ProjectCustomFieldResponse>,
}

#[derive(Serialize, ToSchema, serde::Deserialize)]
pub struct CustomFieldDefinitionSummary {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub name: String,
    #[schema(inline)]
    pub field_type: OrUnknown<project_custom_fields::CustomFieldType>,
    pub is_required: bool,
    pub position: i16,
}

impl From<&project_custom_fields::Model> for CustomFieldDefinitionSummary {
    fn from(field: &project_custom_fields::Model) -> Self {
        Self {
            id: field.id,
            name: field.name.clone(),
            field_type: field.field_type.into(),
            is_required: field.is_required,
            position: field.position,
        }
    }
}

/// カスタムフィールドの値の上限（文字数）。全型に共通で、`select` 型の選択肢の `value` にも使う
pub const MAX_CUSTOM_FIELD_VALUE_LEN: u64 = 10_000;
/// `url` 型の値の上限（文字数）。型は項目の定義を引くまで分からないので service が見る
pub const MAX_CUSTOM_FIELD_URL_LEN: usize = 2_048;

#[derive(Validate, Deserialize, ToSchema, serde::Serialize)]
pub struct CustomFieldValueInput {
    #[schema(value_type = String, format = "uuid")]
    pub field_id: Uuid,
    /// 値。`url` 型のフィールドでは 2,048 文字までで、超えると 400 になる
    #[validate(length(
        max = MAX_CUSTOM_FIELD_VALUE_LEN,
        message = "10,000 文字以内で指定してください"
    ))]
    #[schema(nullable, max_length = 10_000)]
    // utoipa はリテラルしか受けない。MAX_CUSTOM_FIELD_VALUE_LEN と同じ値
    pub value: Option<String>,
}

#[derive(Serialize, ToSchema, serde::Deserialize)]
pub struct TaskCustomFieldValueResponse {
    pub field: CustomFieldDefinitionSummary,
    #[schema(nullable)]
    pub value: Option<String>,
    #[schema(nullable)]
    pub display_value: Option<String>,
}
