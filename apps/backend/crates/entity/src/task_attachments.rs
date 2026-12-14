//! Task attachments entity — schema-first generated output re-exported for stable module path.
use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// 添付の出どころ
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize, ToSchema,
)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::N(16))")]
#[serde(rename_all = "snake_case")]
pub enum AttachmentSource {
    /// 手動で添付した行
    #[sea_orm(string_value = "manual")]
    Manual,
    /// Drive の Markdown 本文から抽出して結び付けた行
    #[sea_orm(string_value = "body")]
    Body,
}

pub use super::_generated::task_attachments::*;
