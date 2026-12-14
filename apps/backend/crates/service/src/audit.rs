//! 利用者の操作の監査ログ（`audit_logs`）の記録。

use sea_orm::{ActiveModelTrait, ActiveValue::Set, ConnectionTrait, DbErr};
use uuid::Uuid;

use entity::audit_logs;

/// 操作の出どころ。リクエストからの取り出しは handler が行う。
pub struct AuditOrigin {
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
}

/// 監査ログを 1 行挿入する。対象操作と同一トランザクションに載せたい場合は
/// `DatabaseTransaction` を渡す（`ConnectionTrait` なのでどちらも受けられる）。
#[allow(clippy::too_many_arguments)]
pub async fn record<C: ConnectionTrait>(
    db: &C,
    actor_id: Uuid,
    action: &str,
    resource_type: &str,
    resource_id: &str,
    tenant_id: Option<Uuid>,
    metadata: Option<serde_json::Value>,
    origin: AuditOrigin,
) -> Result<(), DbErr> {
    audit_logs::ActiveModel {
        id: Set(Uuid::new_v4()),
        actor_id: Set(Some(actor_id)),
        actor_type: Set(entity::audit_logs::ActorType::User),
        action: Set(action.to_string()),
        resource_type: Set(resource_type.to_string()),
        resource_id: Set(resource_id.to_string()),
        tenant_id: Set(tenant_id),
        metadata: Set(metadata),
        ip_address: Set(origin.ip_address),
        user_agent: Set(origin.user_agent),
        created_at: Set(chrono::Utc::now().into()),
    }
    .insert(db)
    .await?;

    Ok(())
}
