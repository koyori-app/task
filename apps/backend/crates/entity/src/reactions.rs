//! Reactions entity — schema-first generated output re-exported for stable module path.
use sea_orm::entity::prelude::*;

/// リアクションを付けた対象の種類
#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumIter, DeriveActiveEnum)]
#[sea_orm(rs_type = "String", db_type = "Text")]
pub enum TargetType {
    #[sea_orm(string_value = "task")]
    Task,
    #[sea_orm(string_value = "comment")]
    Comment,
}

pub use super::_generated::reactions::*;
