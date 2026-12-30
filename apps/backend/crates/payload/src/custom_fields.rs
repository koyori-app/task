use chrono::{DateTime, Utc};
use sea_orm::prelude::Uuid;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use validator::Validate;

use crate::or_unknown::OrUnknown;
use entity::project_custom_fields;

/// `select` 型の選択肢の件数の上限
pub const SELECT_OPTIONS_MAX: u64 = 200;
/// 選択肢の `label` / `value` それぞれの上限（文字数）
pub const SELECT_OPTION_TEXT_MAX: u64 = 100;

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

/// `select` 型の選択肢。`label` / `value` 以外のキーは読み捨てる
// `value` の上限（100 文字）は値の上限（MAX_CUSTOM_FIELD_VALUE_LEN）の内にあるので、定義できた選択肢は必ずタスクに設定できる
// 構造体の派生のままだと、`["High", "high"]` のような配列も宣言順に読んでしまう
#[derive(Debug, Clone, Validate, Serialize, Deserialize, ToSchema)]
#[serde(try_from = "serde_json::Map<String, Value>")]
pub struct SelectOption {
    // utoipa はリテラルしか受けない。schema と validator の文言の 100 は SELECT_OPTION_TEXT_MAX と同じ値
    #[validate(length(
        min = 1,
        max = SELECT_OPTION_TEXT_MAX,
        message = "1〜100 文字で指定してください"
    ))]
    #[schema(min_length = 1, max_length = 100)]
    pub label: String,
    #[validate(length(
        min = 1,
        max = SELECT_OPTION_TEXT_MAX,
        message = "1〜100 文字で指定してください"
    ))]
    #[schema(min_length = 1, max_length = 100)]
    pub value: String,
}

impl TryFrom<serde_json::Map<String, Value>> for SelectOption {
    type Error = &'static str;

    fn try_from(mut map: serde_json::Map<String, Value>) -> Result<Self, Self::Error> {
        match (map.remove("label"), map.remove("value")) {
            (Some(Value::String(label)), Some(Value::String(value))) => Ok(Self { label, value }),
            _ => Err("label and value must be strings"),
        }
    }
}

#[derive(Validate, Deserialize, ToSchema)]
pub struct CreateCustomFieldRequest {
    #[validate(length(min = 1, max = 100))]
    pub name: String,
    pub field_type: project_custom_fields::CustomFieldType,
    #[validate(
        length(min = 1, max = SELECT_OPTIONS_MAX, message = "1〜200 件で指定してください"),
        nested
    )]
    #[schema(min_items = 1, max_items = 200)]
    // schema と validator の文言の 200 は SELECT_OPTIONS_MAX と同じ値
    pub options: Option<Vec<SelectOption>>,
    #[serde(default)]
    pub is_required: bool,
    pub position: Option<i16>,
}

#[derive(Validate, Deserialize, ToSchema)]
pub struct UpdateCustomFieldRequest {
    #[validate(length(min = 1, max = 100))]
    pub name: Option<String>,
    #[validate(
        length(min = 1, max = SELECT_OPTIONS_MAX, message = "1〜200 件で指定してください"),
        nested
    )]
    #[schema(min_items = 1, max_items = 200)]
    // schema と validator の文言の 200 は SELECT_OPTIONS_MAX と同じ値
    pub options: Option<Vec<SelectOption>>,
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

/// タスクに設定する値の上限（文字数。全ての型に共通）。選択肢の `value` は `SELECT_OPTION_TEXT_MAX` で、この内に収まる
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
