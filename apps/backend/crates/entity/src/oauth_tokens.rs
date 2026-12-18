//! OAuth tokens entity（MCP の OAuth のアクセストークンとリフレッシュトークン）。
//! 親の許可は `personal_tokens` の行（`oauth_client_id` が NULL でないもの）。
use sea_orm::entity::prelude::*;

/// `kind` 列の値
#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumIter, DeriveActiveEnum)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::None)")]
pub enum TokenKind {
    #[sea_orm(string_value = "access")]
    Access,
    #[sea_orm(string_value = "refresh")]
    Refresh,
}

pub use super::_generated::oauth_tokens::*;
