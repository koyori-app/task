//! 利用者の操作の監査ログ（`audit_logs`）の記録と一覧。

use crate::db_handle::DbConn;
use std::collections::HashSet;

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
use payload::admin_audit_logs::{AuditLogListResponse, AuditLogQuery};
use payload::tenant_audit_logs::{
    TenantAuditLogListResponse, TenantAuditLogQuery, TenantAuditLogResponse,
};

use crate::account::user_summaries;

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

/// テナントの口に見せるものを挙げる。新しい種類の操作は、ここに足すまで出ない。
const TENANT_VISIBLE_ACTIONS: [&str; 2] = ["tenant.", "bot."];

/// 監査ログを新しい順（同じ時刻は ID の降順）に返す。続きがあれば次のカーソルを付ける。
pub async fn list<C: DbConn>(
    db: &C,
    params: &AuditLogQuery,
) -> Result<AuditLogListResponse, AppError> {
    let db = db.conn();
    let (rows, next_cursor) = page(db, params, Condition::all()).await?;
    Ok(AuditLogListResponse {
        logs: rows.into_iter().map(Into::into).collect(),
        next_cursor,
    })
}

/// `tenant_id` の行のうち、テナントの管理者に見せる操作だけを [`list`] と同じ並びで返す。
pub async fn list_for_tenant<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    params: TenantAuditLogQuery,
) -> Result<TenantAuditLogListResponse, AppError> {
    let db = db.conn();
    let params = AuditLogQuery {
        action: params.action,
        resource_type: params.resource_type,
        resource_id: params.resource_id,
        actor_id: params.actor_id,
        tenant_id: Some(tenant_id),
        from: params.from,
        to: params.to,
        limit: params.limit,
        cursor: params.cursor,
    };
    let visible = TENANT_VISIBLE_ACTIONS
        .iter()
        .fold(Condition::any(), |any, prefix| {
            any.add(audit_logs::Column::Action.starts_with(*prefix))
        });
    let (rows, next_cursor) = page(db, &params, visible).await?;

    let ids: HashSet<Uuid> = rows
        .iter()
        .flat_map(|row| [row.actor_id, resource_user_id(row)])
        .flatten()
        .collect();
    let users = user_summaries(db, ids).await?;
    let find = |id: Option<Uuid>| id.and_then(|id| users.get(&id).cloned());
    Ok(TenantAuditLogListResponse {
        logs: rows
            .into_iter()
            .map(|row| TenantAuditLogResponse {
                actor: find(row.actor_id),
                resource_user: find(resource_user_id(&row)),
                log: row.into(),
            })
            .collect(),
        next_cursor,
    })
}

/// 対象が利用者か BOT のときの ID。読めない ID は無いものとして扱う。
fn resource_user_id(row: &audit_logs::Model) -> Option<Uuid> {
    matches!(row.resource_type.as_str(), "user" | "bot")
        .then(|| row.resource_id.parse().ok())
        .flatten()
}

async fn page<C: ConnectionTrait>(
    db: &C,
    params: &AuditLogQuery,
    extra: Condition,
) -> Result<(Vec<audit_logs::Model>, Option<String>), AppError> {
    let limit = params.limit.clamp(1, 200);
    let fetch = limit + 1;

    let mut query = audit_logs::Entity::find().filter(extra);

    if let Some(action) = &params.action
        && !action.is_empty()
    {
        query = query.filter(
            audit_logs::Column::Action.like(format!("{}%", common::db::escape_like(action))),
        );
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

    let mut rows = query
        .order_by_desc(audit_logs::Column::CreatedAt)
        .order_by_desc(audit_logs::Column::Id)
        .limit(fetch)
        .all(db)
        .await?;

    let has_more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next_cursor = rows
        .last()
        .filter(|_| has_more)
        .map(|row| encode_cursor(row.created_at.with_timezone(&Utc), row.id));

    Ok((rows, next_cursor))
}

/// 操作の出どころ。リクエストからの取り出しは handler が行う。
#[derive(Clone)]
pub struct AuditOrigin {
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
}

/// 監査ログを 1 行挿入する。対象操作と同一トランザクションに載せたい場合は
/// `DatabaseTransaction` を渡す（`DbConn` なのでどちらも受けられる）。
#[allow(clippy::too_many_arguments)]
pub async fn record<C: DbConn>(
    db: &C,
    actor_id: Uuid,
    action: &str,
    resource_type: &str,
    resource_id: &str,
    tenant_id: Option<Uuid>,
    metadata: Option<serde_json::Value>,
    origin: AuditOrigin,
) -> Result<(), DbErr> {
    let db = db.conn();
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
