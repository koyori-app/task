//! テナント BOT の所属と鍵の管理。
use crate::audit::{self, AuditOrigin};
use crate::auth::{
    bind_personal_token_projects, bind_personal_token_tenants, personal_token_project_ids_by_token,
    token_ids_bound_to, unbind_tenant_from_tokens,
};
use crate::db_handle::DbConn;
use chrono::{DateTime, Duration, Utc};
use common::error::AppError;
use entity::audit_logs::ActorType;
use entity::scopes::ScopeList;
use entity::users::AccountKind;
use entity::{audit_logs, personal_tokens, tenant_members, tenants, users};
use payload::{
    bots::*,
    personal_tokens::{CreatePersonalTokenResponse, PersonalTokenResponse},
};
use sea_orm::prelude::Uuid;
use sea_orm::{
    ActiveModelTrait, ActiveValue::NotSet, ActiveValue::Set, ColumnTrait, ConnectionTrait,
    DatabaseConnection, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, QuerySelect,
    TransactionTrait,
};

/// BOT の PAT の期限の上限（発行から 365 日）に足す猶予。画面は端末の時計から「1 年」を作るので、
/// 端末がサーバーより進んでいても上限で落とさない。
const BOT_TOKEN_EXPIRY_SKEW: Duration = Duration::minutes(5);

/// BOT の PAT の期限は必須で、今より後、かつ 365 日（と猶予）以内。
fn bot_token_expiry_is_valid(expires_at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    expires_at > now && expires_at <= now + Duration::days(365) + BOT_TOKEN_EXPIRY_SKEW
}

// 管理者の降格や停止が判定と書き込みの間へ割り込まないよう、同じ取引で行を押さえる。
async fn require_admin<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    actor_id: Uuid,
) -> Result<(), AppError> {
    let actor = users::Entity::find_by_id(actor_id)
        .lock_shared()
        .one(db)
        .await?
        .ok_or(AppError::Forbidden)?;
    if !actor.can_log_in() {
        return Err(AppError::Forbidden);
    }
    tenants::Entity::find_by_id(tenant_id)
        .lock_shared()
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    let member = tenant_members::Entity::find()
        .filter(tenant_members::Column::TenantId.eq(tenant_id))
        .filter(tenant_members::Column::UserId.eq(actor_id))
        .lock_shared()
        .one(db)
        .await?;
    if member.is_some_and(|m| m.role.can_administer()) {
        Ok(())
    } else {
        Err(AppError::Forbidden)
    }
}

async fn bot(
    txn: &DatabaseTransaction,
    tenant_id: Uuid,
    bot_id: Uuid,
) -> Result<users::Model, AppError> {
    users::Entity::find_by_id(bot_id)
        .filter(users::Column::AccountKind.eq(AccountKind::Bot))
        .filter(users::Column::BotTenantId.eq(tenant_id))
        .lock_exclusive()
        .one(txn)
        .await?
        .ok_or(AppError::NotFound)
}

async fn audit(
    txn: &DatabaseTransaction,
    actor_id: Uuid,
    tenant_id: Uuid,
    bot_id: Uuid,
    action: &str,
    token_id: Option<Uuid>,
) -> Result<(), AppError> {
    audit_logs::ActiveModel {
        id: Set(Uuid::new_v4()),
        actor_id: Set(Some(actor_id)),
        actor_type: Set(ActorType::User),
        action: Set(action.into()),
        resource_type: Set("bot".into()),
        resource_id: Set(bot_id.to_string()),
        tenant_id: Set(Some(tenant_id)),
        metadata: Set(Some(
            serde_json::json!({ "tenant_id": tenant_id, "token_id": token_id }),
        )),
        ip_address: Set(None),
        user_agent: Set(None),
        created_at: Set(Utc::now().into()),
    }
    .insert(txn)
    .await?;
    Ok(())
}

fn response(user: users::Model, role: tenant_members::TenantRole, tenant_id: Uuid) -> BotResponse {
    BotResponse {
        id: user.id,
        tenant_id,
        username: user.username,
        account_kind: user.account_kind.into(),
        is_suspended: user.is_suspended,
        role: role.into(),
    }
}

pub async fn list_bots(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: Uuid,
    actor_id: Uuid,
) -> Result<Vec<BotResponse>, AppError> {
    let db = db.conn();
    require_admin(db, tenant_id, actor_id).await?;
    let bots = users::Entity::find()
        .filter(users::Column::BotTenantId.eq(tenant_id))
        .filter(users::Column::AccountKind.eq(AccountKind::Bot))
        .order_by_asc(users::Column::Username)
        .order_by_asc(users::Column::Id)
        .all(db)
        .await?;
    let members = tenant_members::Entity::find()
        .filter(tenant_members::Column::TenantId.eq(tenant_id))
        .all(db)
        .await?;
    let mut result = Vec::new();
    for user in bots {
        let role = members
            .iter()
            .find(|m| m.user_id == user.id)
            .ok_or_else(|| AppError::Internal(anyhow::anyhow!("BOT membership missing")))?
            .role
            .clone();
        result.push(response(user, role, tenant_id));
    }
    Ok(result)
}

pub async fn create_bot(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: Uuid,
    actor_id: Uuid,
    payload: CreateBotRequest,
) -> Result<BotResponse, AppError> {
    let db = db.conn();
    if payload.username.trim().is_empty() {
        return Err(AppError::BadRequest);
    }
    if !payload.role.allowed_for_bot() {
        return Err(AppError::BadRequestDetail("bot-role-too-strong".into()));
    }
    let txn = db.begin().await?;
    require_admin(&txn, tenant_id, actor_id).await?;
    let id = Uuid::new_v4();
    let user = users::ActiveModel {
        id: Set(id),
        username: Set(payload.username.trim().to_string()),
        account_kind: Set(AccountKind::Bot),
        bot_tenant_id: Set(Some(tenant_id)),
        email: Set(format!("{id}@bots.task.invalid")),
        email_verified: Set(false),
        password_hash: Set(None),
        is_admin: Set(false),
        is_suspended: Set(false),
        sessions_revoked_at: Set(None),
        totp_enabled: Set(false),
        developer_mode: Set(false),
        review_auto_approve: NotSet,
        review_auto_request_changes: NotSet,
        bio: Set(None),
        avatar_url: Set(None),
        avatar_storage_key: Set(None),
    }
    .insert(&txn)
    .await?;
    tenant_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        tenant_id: Set(tenant_id),
        user_id: Set(id),
        role: Set(payload.role.clone()),
        department: Set(None),
        position: Set(None),
        team: Set(None),
    }
    .insert(&txn)
    .await?;
    audit(&txn, actor_id, tenant_id, id, "bot.created", None).await?;
    txn.commit().await?;
    Ok(response(user, payload.role, tenant_id))
}

/// BOT を停止・再開する。状態が変わらなければ何もしない。
pub async fn update_bot(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: Uuid,
    bot_id: Uuid,
    actor_id: Uuid,
    payload: UpdateBotRequest,
) -> Result<(), AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    require_admin(&txn, tenant_id, actor_id).await?;
    let user = bot(&txn, tenant_id, bot_id).await?;
    if user.is_suspended == payload.is_suspended {
        txn.commit().await?;
        return Ok(());
    }
    let mut active: users::ActiveModel = user.into();
    active.is_suspended = Set(payload.is_suspended);
    active.update(&txn).await?;
    if payload.is_suspended {
        crate::auth::revoke_user_personal_tokens(&txn, bot_id).await?;
    }
    audit(
        &txn,
        actor_id,
        tenant_id,
        bot_id,
        if payload.is_suspended {
            "bot.suspended"
        } else {
            "bot.resumed"
        },
        None,
    )
    .await?;
    txn.commit().await?;
    Ok(())
}

pub async fn list_bot_tokens(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: Uuid,
    bot_id: Uuid,
    actor_id: Uuid,
) -> Result<Vec<PersonalTokenResponse>, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    require_admin(&txn, tenant_id, actor_id).await?;
    bot(&txn, tenant_id, bot_id).await?;
    let tokens = personal_tokens::Entity::find()
        .filter(personal_tokens::Column::UserId.eq(bot_id))
        .filter(personal_tokens::Column::Id.in_subquery(token_ids_bound_to(tenant_id)))
        .filter(personal_tokens::Column::Revoked.eq(false))
        .order_by_asc(personal_tokens::Column::Name)
        .order_by_asc(personal_tokens::Column::Id)
        .all(&txn)
        .await?;
    let token_ids: Vec<Uuid> = tokens.iter().map(|token| token.id).collect();
    let mut projects = personal_token_project_ids_by_token(&txn, &token_ids).await?;
    let result = tokens
        .into_iter()
        .map(|token| {
            let project_ids = projects.remove(&token.id).unwrap_or_default();
            PersonalTokenResponse::from_parts(token, vec![tenant_id], project_ids)
        })
        .collect();
    txn.commit().await?;
    Ok(result)
}

pub async fn create_bot_token(
    db: &impl DbConn<Conn = DatabaseConnection>,
    token_secret: &str,
    tenant_id: Uuid,
    bot_id: Uuid,
    actor_id: Uuid,
    payload: CreateBotTokenRequest,
) -> Result<CreatePersonalTokenResponse, AppError> {
    let db = db.conn();
    if !bot_token_expiry_is_valid(payload.expires_at, Utc::now()) || payload.name.trim().is_empty()
    {
        return Err(AppError::BadRequest);
    }
    let txn = db.begin().await?;
    require_admin(&txn, tenant_id, actor_id).await?;
    if bot(&txn, tenant_id, bot_id).await?.is_suspended {
        return Err(AppError::Forbidden);
    }
    let (secret, hash) = crate::auth::generate_personal_token(token_secret)
        .map_err(|e| AppError::Internal(e.into()))?;
    let token_id = Uuid::new_v4();
    let token = personal_tokens::ActiveModel {
        id: Set(token_id),
        user_id: Set(bot_id),
        name: Set(payload.name),
        token_last_four: Set(secret[secret.len() - 4..].into()),
        token_hash: Set(hash),
        scopes: Set(ScopeList(payload.scopes)),
        oauth_client_id: Set(None),
        project_restricted: Set(payload.project_ids.is_some()),
        expires_at: Set(Some(payload.expires_at.into())),
        last_used_at: Set(None),
        revoked: Set(false),
    }
    .insert(&txn)
    .await?;
    bind_personal_token_tenants(&txn, token_id, &[tenant_id]).await?;
    let project_ids = match &payload.project_ids {
        Some(ids) => bind_personal_token_projects(&txn, token_id, &[tenant_id], ids).await?,
        None => Vec::new(),
    };
    audit(
        &txn,
        actor_id,
        tenant_id,
        bot_id,
        "bot.token_issued",
        Some(token_id),
    )
    .await?;
    txn.commit().await?;
    Ok(CreatePersonalTokenResponse::new(
        secret,
        token,
        vec![tenant_id],
        project_ids,
    ))
}

/// BOT の鍵を取り消す。取り消し済みなら何もしない。
pub async fn revoke_bot_token(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: Uuid,
    bot_id: Uuid,
    token_id: Uuid,
    actor_id: Uuid,
) -> Result<(), AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    require_admin(&txn, tenant_id, actor_id).await?;
    bot(&txn, tenant_id, bot_id).await?;
    let token = personal_tokens::Entity::find_by_id(token_id)
        .filter(personal_tokens::Column::UserId.eq(bot_id))
        .filter(personal_tokens::Column::Id.in_subquery(token_ids_bound_to(tenant_id)))
        // BOT 自身の取り消し（personal_tokens::revoke）は BOT 行をロックしないので、鍵の行も取る。
        .lock_exclusive()
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    if token.revoked {
        txn.commit().await?;
        return Ok(());
    }
    let mut active: personal_tokens::ActiveModel = token.into();
    active.revoked = Set(true);
    active.update(&txn).await?;
    audit(
        &txn,
        actor_id,
        tenant_id,
        bot_id,
        "bot.token_revoked",
        Some(token_id),
    )
    .await?;
    txn.commit().await?;
    Ok(())
}

/// テナントの PAT を一括で失効させる。全体で 1 行と、BOT の鍵ごとの行を監査に残す。
pub async fn revoke_all_tenant_tokens(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: Uuid,
    actor_id: Uuid,
    origin: AuditOrigin,
) -> Result<(), AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    require_admin(&txn, tenant_id, actor_id).await?;
    let bots = users::Entity::find()
        .filter(users::Column::BotTenantId.eq(tenant_id))
        .filter(users::Column::AccountKind.eq(AccountKind::Bot))
        .lock_exclusive()
        .all(&txn)
        .await?;
    let bot_ids: std::collections::HashSet<Uuid> = bots.into_iter().map(|user| user.id).collect();
    // このテナントの束縛を外す。操作者の権限はこのテナントまでなので、ほかのテナントにも
    // 結び付いたトークンは残し、束縛が 1 つも無くなったトークンだけを取り消す。
    let unbound = unbind_tenant_from_tokens(&txn, tenant_id).await?;
    let revoked_count = unbound.revoked.len();
    for token in unbound.revoked {
        if bot_ids.contains(&token.user_id) {
            audit(
                &txn,
                actor_id,
                tenant_id,
                token.user_id,
                "bot.token_revoked",
                Some(token.id),
            )
            .await?;
        }
    }
    audit::record(
        &txn,
        actor_id,
        "tenant.pat.revoke_all",
        "tenant",
        &tenant_id.to_string(),
        Some(tenant_id),
        Some(serde_json::json!({
            "revoked_count": revoked_count,
            "unbound_count": unbound.kept,
        })),
        origin,
    )
    .await?;
    txn.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn bot_token_expiry_allows_five_minutes_of_clock_skew_past_a_year() {
        let now = Utc.with_ymd_and_hms(2026, 11, 5, 0, 0, 0).unwrap();
        let limit = now + Duration::days(365) + Duration::minutes(5);
        assert!(bot_token_expiry_is_valid(limit, now));
        assert!(!bot_token_expiry_is_valid(
            limit + Duration::seconds(1),
            now
        ));
        assert!(bot_token_expiry_is_valid(now + Duration::seconds(1), now));
        assert!(!bot_token_expiry_is_valid(now, now));
    }
}
