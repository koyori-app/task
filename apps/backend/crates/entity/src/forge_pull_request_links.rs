//! Forge pull request links entity — schema-first generated output re-exported for stable module path.
use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// PR とタスクを結んだ参照元
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize, ToSchema,
)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::None)")]
#[serde(rename_all = "snake_case")]
pub enum LinkSource {
    #[sea_orm(string_value = "title")]
    Title,
    #[sea_orm(string_value = "body")]
    Body,
    #[sea_orm(string_value = "branch")]
    Branch,
    #[sea_orm(string_value = "manual")]
    Manual,
}

impl std::fmt::Display for LinkSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_value())
    }
}

pub use super::_generated::forge_pull_request_links::*;
