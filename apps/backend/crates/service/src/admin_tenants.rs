//! 管理者によるテナントの一覧・強制削除と、配下のプロジェクト・タスクの読み取り。

use crate::db_handle::DbConn;
use sea_orm::prelude::Uuid;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Statement,
};

use common::db::table_exists;
use common::error::AppError;
use entity::{projects, tenants};
use payload::admin_tenants::AdminTaskRow;
use payload::projects::ProjectResponse;

use crate::audit::AuditOrigin;
use crate::storage::StorageBackend;

/// 全テナントを名前順に、オーナーの ID と組で返す。`Owner` の行が欠けたテナントは `None`。
pub async fn list_all<C: DbConn>(db: &C) -> Result<Vec<(tenants::Model, Option<Uuid>)>, AppError> {
    let db = db.conn();
    let tenants = tenants::Entity::find()
        .order_by_asc(tenants::Column::Name)
        .all(db)
        .await?;
    let ids: Vec<Uuid> = tenants.iter().map(|tenant| tenant.id).collect();
    let owner_ids = crate::access::tenant_owner_ids(db, &ids).await?;
    Ok(tenants
        .into_iter()
        .map(|tenant| {
            let owner_id = owner_ids.get(&tenant.id).copied();
            (tenant, owner_id)
        })
        .collect())
}

pub async fn delete(
    db: &impl DbConn<Conn = DatabaseConnection>,
    storage: &dyn StorageBackend,
    id: Uuid,
    actor_id: Uuid,
    origin: AuditOrigin,
) -> Result<(), AppError> {
    let db = db.conn();
    // 使用中の行に当たったら譲ってやり直す（`tenants::delete_owned` と同じ）
    let (tenant, project_icon_keys) = crate::projects::delete_yielding(|lock_timeout| {
        delete_once(db, id, actor_id, origin.clone(), lock_timeout)
    })
    .await?;
    if let Some(key) = tenant.icon_storage_key {
        crate::tenant_icon::delete_object(storage, &key).await;
    }
    for key in project_icon_keys {
        crate::project_icon::delete_object(storage, &key).await;
    }

    Ok(())
}

async fn delete_once(
    db: &DatabaseConnection,
    id: Uuid,
    actor_id: Uuid,
    origin: AuditOrigin,
    lock_timeout: Option<std::time::Duration>,
) -> Result<(tenants::Model, Vec<String>), AppError> {
    // テナント行は最初に FOR UPDATE で取る。一括失効（テナント行 → 束縛行）と逆順になるとデッドロックする。
    let txn = crate::projects::begin_delete(db, lock_timeout).await?;
    let tenant = tenants::Entity::find_by_id(id)
        .lock_exclusive()
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    crate::tenants::record_deletion(&txn, &tenant, actor_id, origin).await?;
    // 束縛が尽きた PAT を、束縛の Cascade より先に同じトランザクションで取り消す（`tenants::delete_owned` と同じ）
    crate::auth::unbind_tenant_from_tokens(&txn, id).await?;
    // プロジェクトも Cascade で消えるので、その画像も消す
    let project_icon_keys = crate::project_icon::lock_tenant_icon_keys(&txn, id).await?;
    tenants::Entity::delete_by_id(id).exec(&txn).await?;
    txn.commit().await?;
    Ok((tenant, project_icon_keys))
}

/// テナントのプロジェクトを名前順に返す。テナントが無ければ 404。
pub async fn list_projects<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
) -> Result<Vec<ProjectResponse>, AppError> {
    let db = db.conn();
    if tenants::Entity::find_by_id(tenant_id)
        .one(db)
        .await?
        .is_none()
    {
        return Err(AppError::NotFound);
    }
    let projects = projects::Entity::find()
        .filter(projects::Column::TenantId.eq(tenant_id))
        .order_by_asc(projects::Column::Name)
        .all(db)
        .await?;
    crate::project_responses::build_project_responses(db, projects).await
}

/// プロジェクトのタスクを新しい順に返す。プロジェクトがテナントに無ければ 404。
pub async fn list_project_tasks<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    project_id: Uuid,
) -> Result<Vec<AdminTaskRow>, AppError> {
    let db = db.conn();
    let project_exists = projects::Entity::find_by_id(project_id)
        .filter(projects::Column::TenantId.eq(tenant_id))
        .one(db)
        .await?
        .is_some();
    if !project_exists {
        return Err(AppError::NotFound);
    }
    if !table_exists(db, "tasks").await? {
        return Ok(vec![]);
    }

    let sql = "SELECT id, project_id, title FROM tasks
         WHERE project_id = $1 AND deleted_at IS NULL
         ORDER BY created_at DESC";
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(
            db.get_database_backend(),
            sql,
            vec![project_id.into()],
        ))
        .await?;

    Ok(rows
        .into_iter()
        .filter_map(|row| {
            Some(AdminTaskRow {
                id: row.try_get_by_index(0).ok()?,
                project_id: row.try_get_by_index(1).ok()?,
                title: row.try_get_by_index(2).ok()?,
            })
        })
        .collect())
}
