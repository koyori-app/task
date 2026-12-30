//! Tasks entity — schema-first with hand-written DeriveActiveEnum (OpenAPI core).
use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize, ToSchema,
)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::None)")]
pub enum TaskPriority {
    #[sea_orm(string_value = "critical_fire")]
    CriticalFire,
    #[sea_orm(string_value = "critical")]
    Critical,
    #[sea_orm(string_value = "high")]
    High,
    #[sea_orm(string_value = "medium")]
    Medium,
    #[sea_orm(string_value = "low")]
    Low,
    #[sea_orm(string_value = "trivial")]
    Trivial,
}

/// タスクを作った経路。サーバーが作成の要求から決め、作成後は変えない
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize, ToSchema,
)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::N(16))")]
#[serde(rename_all = "snake_case")]
pub enum TaskCreatedVia {
    /// セッション、または Device Token（Koyori Desktop）で作った
    #[sea_orm(string_value = "user")]
    User,
    /// PAT で REST を直接呼んで作った（CLI を含む）
    #[sea_orm(string_value = "api")]
    Api,
    /// MCP のツールで作った
    #[sea_orm(string_value = "mcp")]
    Mcp,
    /// レビュー指摘の繰り延べで作られた
    #[sea_orm(string_value = "review")]
    Review,
    /// ホストの issue の取り込みで作られた
    #[sea_orm(string_value = "issue_sync")]
    IssueSync,
}

pub use super::_generated::tasks::*;
