use sea_orm::prelude::Uuid;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::admin_audit_logs::{AuditLogResponse, default_limit};
use crate::users::UserSummary;

/// `AuditLogQuery` から `tenant_id` を除いたもの。
/// `#[serde(flatten)]` で共有すると、クエリ文字列の数値の `limit` が読めない。
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct TenantAuditLogQuery {
    /// アクション名の前方一致フィルタ
    pub action: Option<String>,
    pub resource_type: Option<String>,
    pub resource_id: Option<String>,
    pub actor_id: Option<Uuid>,
    /// 期間開始（ISO 8601）
    pub from: Option<String>,
    /// 期間終了（ISO 8601）
    pub to: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: u64,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct TenantAuditLogResponse {
    #[serde(flatten)]
    pub log: AuditLogResponse,
    /// 操作した人。`actor_id` が無ければ null
    #[schema(nullable)]
    pub actor: Option<UserSummary>,
    /// `resource_type` が `user` か `bot` のときの対象。それ以外と、引けないときは null
    #[schema(nullable)]
    pub resource_user: Option<UserSummary>,
}

#[derive(Serialize, ToSchema)]
pub struct TenantAuditLogListResponse {
    pub logs: Vec<TenantAuditLogResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}
