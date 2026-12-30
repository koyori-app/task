//! 自分のパーソナルアクセストークン（PAT）の DB アクセス。

use crate::db_handle::DbConn;
use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection,
    EntityTrait, QueryFilter, QueryOrder, TransactionTrait,
};
use uuid::Uuid;

use crate::{auth, user_guard};
use common::error::AppError;
use entity::personal_tokens;
use entity::scopes::ScopeList;

fn token_last_four(token: &str) -> String {
    token[token.len().saturating_sub(4)..].to_string()
}

/// 自分の PAT を 1 件引く。OAuth の許可の行は PAT として見せない。
pub async fn find_owned<C: ConnectionTrait>(
    db: &C,
    token_id: Uuid,
    user_id: Uuid,
) -> Result<personal_tokens::Model, AppError> {
    personal_tokens::Entity::find_by_id(token_id)
        .filter(personal_tokens::Column::UserId.eq(user_id))
        .filter(personal_tokens::Column::OauthClientId.is_null())
        .one(db)
        .await?
        .ok_or(AppError::NotFound)
}

/// 取り消していない自分の PAT と、その束縛（テナント、プロジェクト）。
pub async fn list_active<C: DbConn>(
    db: &C,
    user_id: Uuid,
) -> Result<Vec<(personal_tokens::Model, Vec<Uuid>, Vec<Uuid>)>, AppError> {
    let db = db.conn();
    let tokens = personal_tokens::Entity::find()
        .filter(personal_tokens::Column::UserId.eq(user_id))
        .filter(personal_tokens::Column::Revoked.eq(false))
        // OAuth の許可の行は「連携中のアプリ」（`/v1/oauth_grants`）に出す
        .filter(personal_tokens::Column::OauthClientId.is_null())
        .order_by_asc(personal_tokens::Column::Name)
        .order_by_asc(personal_tokens::Column::Id)
        .all(db)
        .await?;

    let token_ids: Vec<Uuid> = tokens.iter().map(|token| token.id).collect();
    let mut bindings = auth::personal_token_tenant_ids_by_token(db, &token_ids).await?;
    let mut projects = auth::personal_token_project_ids_by_token(db, &token_ids).await?;

    // 束縛が尽きたトークン（テナントの削除・一括失効のあと）は認証でも通らないので出さない
    Ok(tokens
        .into_iter()
        .filter_map(|token| {
            let tenant_ids = bindings.remove(&token.id)?;
            let project_ids = projects.remove(&token.id).unwrap_or_default();
            Some((token, tenant_ids, project_ids))
        })
        .collect())
}

/// PAT を発行し、テナントとプロジェクトに束縛する。戻り値の 2 つ目は束縛したプロジェクト。
#[allow(clippy::too_many_arguments)]
pub async fn create(
    db: &impl DbConn<Conn = DatabaseConnection>,
    user_id: Uuid,
    name: String,
    token_value: &str,
    token_hash: String,
    expires_at: Option<DateTime<Utc>>,
    scopes: ScopeList,
    tenant_ids: &[Uuid],
    project_ids: Option<&[Uuid]>,
) -> Result<(personal_tokens::Model, Vec<Uuid>), AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    // 認証の後に停止・強制削除された利用者に、PAT を発行しない
    let user = user_guard::lock_user_ref(&txn, user_id)
        .await?
        .ok_or(AppError::Forbidden)?;
    if user.is_suspended {
        return Err(AppError::Forbidden);
    }
    let model = personal_tokens::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set(name),
        token_last_four: Set(token_last_four(token_value)),
        token_hash: Set(token_hash),
        expires_at: Set(expires_at.map(Into::into)),
        last_used_at: Set(None),
        revoked: Set(false),
        user_id: Set(user_id),
        scopes: Set(scopes),
        oauth_client_id: Set(None),
        project_restricted: Set(project_ids.is_some()),
    }
    .insert(&txn)
    .await?;
    auth::bind_personal_token_tenants(&txn, model.id, tenant_ids).await?;
    // 検査も同じトランザクションで行う。エラーで抜ければ drop でトークンごと戻る
    let project_ids = match project_ids {
        Some(ids) => auth::bind_personal_token_projects(&txn, model.id, tenant_ids, ids).await?,
        None => Vec::new(),
    };
    txn.commit().await?;
    Ok((model, project_ids))
}

/// 自分の PAT 1 件と、その束縛（テナント、プロジェクト）。
pub async fn get<C: DbConn>(
    db: &C,
    token_id: Uuid,
    user_id: Uuid,
) -> Result<(personal_tokens::Model, Vec<Uuid>, Vec<Uuid>), AppError> {
    let db = db.conn();
    let token = find_owned(db, token_id, user_id).await?;
    let tenant_ids = auth::personal_token_tenant_ids(db, token.id).await?;
    // 束縛が尽きたトークンは一覧にも出さず認証でも通らないので、単体取得も 404 にそろえる
    if tenant_ids.is_empty() {
        return Err(AppError::NotFound);
    }
    let project_ids = auth::personal_token_project_ids(db, token.id).await?;
    Ok((token, tenant_ids, project_ids))
}

/// 自分の PAT を取り消す。取り消し済みなら何もしない。
pub async fn revoke<C: DbConn>(db: &C, token_id: Uuid, user_id: Uuid) -> Result<(), AppError> {
    let db = db.conn();
    let token = find_owned(db, token_id, user_id).await?;

    if token.revoked {
        return Ok(());
    }

    let mut active: personal_tokens::ActiveModel = token.into();
    active.revoked = Set(true);
    active.update(db).await?;

    Ok(())
}
