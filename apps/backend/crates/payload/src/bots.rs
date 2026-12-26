use chrono::{DateTime, Utc};
use entity::{scopes::Scope, tenant_members::TenantRole, users::AccountKind};
use sea_orm::prelude::Uuid;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use validator::Validate;

use crate::or_unknown::OrUnknown;
use crate::personal_tokens::MAX_TOKEN_PROJECTS;

#[derive(Debug, Deserialize, ToSchema, Validate)]
pub struct CreateBotRequest {
    #[validate(length(min = 1, max = 100))]
    pub username: String,
    pub role: TenantRole,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateBotRequest {
    pub is_suspended: bool,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct BotResponse {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub username: String,
    #[schema(inline)]
    pub account_kind: OrUnknown<AccountKind>,
    pub is_suspended: bool,
    /// 知らない値（新しいサーバーが足した役）でも、ほかの欄は読めるように包む
    #[schema(schema_with = role_schema)]
    pub role: OrUnknown<TenantRole>,
}

#[derive(Debug, Deserialize, ToSchema, Validate)]
pub struct CreateBotTokenRequest {
    #[validate(length(min = 1, max = 100))]
    pub name: String,
    #[validate(length(min = 1))]
    pub scopes: Vec<Scope>,
    #[validate(length(
        min = 1,
        max = MAX_TOKEN_PROJECTS,
        message = "1〜100 件で指定してください"
    ))]
    #[schema(min_items = 1, max_items = 100)]
    // utoipa はリテラルしか受けない。MAX_TOKEN_PROJECTS と同じ値
    pub project_ids: Option<Vec<Uuid>>,
    /// 期限は必須。最長 365 日。
    pub expires_at: DateTime<Utc>,
}

/// `role` の欄のスキーマ（説明は欄の doc と同じ文）。[`crate::or_unknown::described_schema`] を見よ。
fn role_schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
    crate::or_unknown::described_schema::<TenantRole>(
        "知らない値（新しいサーバーが足した役）でも、ほかの欄は読めるように包む",
    )
}
