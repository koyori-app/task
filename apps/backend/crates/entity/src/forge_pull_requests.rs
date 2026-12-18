//! Forge pull requests entity — schema-first generated output re-exported for stable module path.
use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// PR の状態。`merged` はホストの `merged_at` から決める
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize, ToSchema,
)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::None)")]
#[serde(rename_all = "snake_case")]
pub enum PullRequestState {
    #[sea_orm(string_value = "open")]
    Open,
    #[sea_orm(string_value = "closed")]
    Closed,
    #[sea_orm(string_value = "merged")]
    Merged,
    #[sea_orm(string_value = "unknown")]
    Unknown,
}

impl PullRequestState {
    /// ホストが送る状態の文字列から決める。`open`・`closed` 以外は `Unknown`（`Merged` は `merged_at` から決めるので返さない）
    pub fn from_host(state: &str) -> Self {
        match state {
            "open" => Self::Open,
            "closed" => Self::Closed,
            _ => Self::Unknown,
        }
    }
}

impl std::fmt::Display for PullRequestState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_value())
    }
}

pub use super::_generated::forge_pull_requests::*;
