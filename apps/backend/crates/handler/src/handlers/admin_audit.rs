//! 管理者操作の監査ログ記録ヘルパー。

use axum::http::HeaderMap;
use sea_orm::ConnectionTrait;
use sea_orm::prelude::Uuid;

use service::audit::AuditOrigin;

use crate::client_ip::ClientIp;

/// 監査ログに残す IP と User-Agent をリクエストから取り出す。
pub fn audit_origin(headers: &HeaderMap, client_ip: &ClientIp) -> AuditOrigin {
    // IpAddr の文字列なので ip_address（VARCHAR(45)）を超えない
    let ip_address = client_ip.0.map(|ip| ip.to_string());
    let user_agent = headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    AuditOrigin {
        ip_address,
        user_agent,
    }
}

/// 監査ログを 1 行挿入する。対象操作と同一トランザクションに載せたい場合は
/// `DatabaseTransaction` を渡す（`ConnectionTrait` なのでどちらも受けられる）。
#[allow(clippy::too_many_arguments)]
pub async fn record_audit<C: ConnectionTrait>(
    db: &C,
    actor_id: Uuid,
    action: &str,
    resource_type: &str,
    resource_id: &str,
    tenant_id: Option<Uuid>,
    metadata: Option<serde_json::Value>,
    headers: &HeaderMap,
    client_ip: &ClientIp,
) -> Result<(), sea_orm::DbErr> {
    service::audit::record(
        db,
        actor_id,
        action,
        resource_type,
        resource_id,
        tenant_id,
        metadata,
        audit_origin(headers, client_ip),
    )
    .await
}
