//! Forge pull request roles entity — schema-first generated output re-exported for stable module path.
use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// PR がタスクに対して持つ役割。表示とレビュー待ちへの自動移動に使い、マージ時の自動完了（`closes`）とは別に持つ。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize, ToSchema,
)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::None)")]
#[serde(rename_all = "snake_case")]
pub enum PullRequestRole {
    /// そのタスクを実装する PR
    #[sea_orm(string_value = "implementation")]
    Implementation,
    /// タスクに触れているだけの PR
    #[sea_orm(string_value = "mention")]
    Mention,
}

impl PullRequestRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Implementation => "implementation",
            Self::Mention => "mention",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "implementation" => Some(Self::Implementation),
            "mention" => Some(Self::Mention),
            _ => None,
        }
    }
}

pub use super::_generated::forge_pull_request_roles::*;
