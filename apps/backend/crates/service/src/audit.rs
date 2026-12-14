//! 利用者の操作の監査ログ（`audit_logs`）の記録と一覧。

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, FixedOffset, Utc};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, Condition, ConnectionTrait, DbErr,
    EntityTrait, QueryFilter, QueryOrder, QuerySelect,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use common::error::AppError;
use entity::audit_logs;
use payload::admin_audit_logs::{AuditLogListResponse, AuditLogQuery, AuditLogResponse};

#[derive(Serialize, Deserialize)]
struct AuditLogCursor {
    created_at: DateTime<Utc>,
    id: Uuid,
}

fn encode_cursor(created_at: DateTime<Utc>, id: Uuid) -> String {
    let payload = serde_json::to_string(&AuditLogCursor { created_at, id }).expect("cursor json");
    URL_SAFE_NO_PAD.encode(payload.as_bytes())
}

fn decode_cursor(cursor: &str) -> Result<AuditLogCursor, AppError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(cursor.trim())
        .map_err(|_| AppError::BadRequest)?;
    let s = String::from_utf8(bytes).map_err(|_| AppError::BadRequest)?;
    serde_json::from_str(&s).map_err(|_| AppError::BadRequest)
}

fn parse_rfc3339(s: &str) -> Result<DateTime<Utc>, AppError> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|_| AppError::BadRequest)
}

/// 監査ログを新しい順（同じ時刻は ID の降順）に返す。続きがあれば次のカーソルを付ける。
pub async fn list<C: ConnectionTrait>(
    db: &C,
    params: &AuditLogQuery,
) -> Result<AuditLogListResponse, AppError> {
    let limit = params.limit.clamp(1, 200);
    let fetch = limit + 1;

    let mut query = audit_logs::Entity::find();

    if let Some(action) = &params.action
        && !action.is_empty()
    {
        query = query.filter(audit_logs::Column::Action.starts_with(action.as_str()));
    }
    if let Some(rt) = &params.resource_type {
        query = query.filter(audit_logs::Column::ResourceType.eq(rt.as_str()));
    }
    if let Some(rid) = &params.resource_id {
        query = query.filter(audit_logs::Column::ResourceId.eq(rid.as_str()));
    }
    if let Some(actor_id) = params.actor_id {
        query = query.filter(audit_logs::Column::ActorId.eq(actor_id));
    }
    if let Some(tenant_id) = params.tenant_id {
        query = query.filter(audit_logs::Column::TenantId.eq(tenant_id));
    }
    if let Some(from) = &params.from {
        let dt = parse_rfc3339(from)?;
        query = query.filter(audit_logs::Column::CreatedAt.gte(DateTime::<FixedOffset>::from(dt)));
    }
    if let Some(to) = &params.to {
        let dt = parse_rfc3339(to)?;
        query = query.filter(audit_logs::Column::CreatedAt.lte(DateTime::<FixedOffset>::from(dt)));
    }

    if let Some(cursor_str) = &params.cursor {
        let c = decode_cursor(cursor_str)?;
        let cursor_at: DateTime<FixedOffset> = c.created_at.into();
        query = query.filter(
            Condition::any()
                .add(audit_logs::Column::CreatedAt.lt(cursor_at))
                .add(
                    Condition::all()
                        .add(audit_logs::Column::CreatedAt.eq(cursor_at))
                        .add(audit_logs::Column::Id.lt(c.id)),
                ),
        );
    }

    let rows = query
        .order_by_desc(audit_logs::Column::CreatedAt)
        .order_by_desc(audit_logs::Column::Id)
        .limit(fetch)
        .all(db)
        .await?;

    let has_more = rows.len() > limit as usize;
    let logs: Vec<AuditLogResponse> = rows
        .into_iter()
        .take(limit as usize)
        .map(Into::into)
        .collect();
    let next_cursor = if has_more {
        logs.last().map(|log| encode_cursor(log.created_at, log.id))
    } else {
        None
    };

    Ok(AuditLogListResponse { logs, next_cursor })
}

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
