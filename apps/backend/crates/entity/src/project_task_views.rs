//! Project task views entity — schema-first generated output re-exported for stable module path.
use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// ビューの種類
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize, ToSchema,
)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::None)")]
#[serde(rename_all = "snake_case")]
pub enum ViewType {
    #[sea_orm(string_value = "board")]
    Board,
    #[sea_orm(string_value = "list")]
    List,
    #[sea_orm(string_value = "table")]
    Table,
}

pub use super::_generated::project_task_views::*;
