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

    /// ログインできる状態か。ログインを止める判定は、すべてこの関数を通す。
    ///
    /// 止まるのは、BOT と、停止中（`is_suspended`）の利用者である。管理者による停止のほか、
    /// アカウント削除で残る墓標の行も `is_suspended = true` で表すので、同じ判定で止まる。
    /// 通知メールの宛先からもこの利用者を外す（画面で読めない内容をメールで外へ出さない）。
    pub fn can_log_in(&self) -> bool {
        !self.is_bot() && !self.is_suspended
    }
}

/// BOT 専用の到達不能なメール名を判定する。
pub fn is_bot_email(email: &str) -> bool {
    email
        .trim()
        .to_ascii_lowercase()
        .ends_with("@bots.task.invalid")
}
