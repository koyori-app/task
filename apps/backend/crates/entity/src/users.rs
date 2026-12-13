//! Users entity — schema-first generated output re-exported for stable module path.
use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// アカウントの種類
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize, ToSchema,
)]
#[sea_orm(rs_type = "String", db_type = "Text")]
#[serde(rename_all = "snake_case")]
pub enum AccountKind {
    #[sea_orm(string_value = "human")]
    Human,
    #[sea_orm(string_value = "bot")]
    Bot,
}

pub use super::_generated::users::*;

impl Model {
    pub fn is_bot(&self) -> bool {
        self.account_kind == AccountKind::Bot
    }
}

/// BOT 専用の到達不能なメール名を判定する。
pub fn is_bot_email(email: &str) -> bool {
    email
        .trim()
        .to_ascii_lowercase()
        .ends_with("@bots.task.invalid")
}
