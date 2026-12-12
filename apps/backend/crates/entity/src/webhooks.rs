//! Webhooks entity — schema-first generated output re-exported for stable module path.
use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// 送る本文の形式
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize, ToSchema,
)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::None)")]
#[serde(rename_all = "snake_case")]
pub enum WebhookFormat {
    #[sea_orm(string_value = "json")]
    Json,
    #[sea_orm(string_value = "discord")]
    Discord,
}

pub use super::_generated::webhooks::*;
