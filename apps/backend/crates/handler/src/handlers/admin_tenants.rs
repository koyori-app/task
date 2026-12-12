use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, prelude::Uuid};

use sea_orm::{ConnectionTrait, Statement, TransactionTrait};

use common::db::table_exists;
use entity::{projects, tenants};

use crate::{
    AppState, client_ip::ClientIp, error::AppError, extractors::AdminUser,
    handlers::admin_audit::record_audit, openapi::CrudErrors,
};
use payload::admin_tenants::*;
use payload::tenants::TenantResponse;

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    // tenants::list_tenants と関数名が同じで operationId が重複すると、
    // openapi-typescript の生成型が両者のユニオンになる（OpenAPI 仕様違反）
    operation_id = "list_admin_tenants",
    tag = "Admin Tenants",
    summary = "全テナント一覧（管理者）",
    responses(
        (status = 200, description = "テナント一覧", body = AdminTenantListResponse),
        CrudErrors,
    )
)]
pub async fn list_tenants(
    State(state): State<AppState>,
    _admin: AdminUser,
) -> Result<Json<AdminTenantListResponse>, AppError> {
    let tenants = tenants::Entity::find()
        .order_by_asc(tenants::Column::Name)
        .all(&state.db)
        .await?;
    let ids: Vec<Uuid> = tenants.iter().map(|tenant| tenant.id).collect();
    let owner_ids = service::access::tenant_owner_ids(&state.db, &ids).await?;
    let tenants = tenants
        .into_iter()
        // Owner の行が欠けたテナントは飛ばす（1 件で一覧の全体を落とさない）
        .filter_map(|tenant| {
            let Some(owner_id) = owner_ids.get(&tenant.id).copied() else {
                tracing::error!(tenant_id = %tenant.id, "tenant has no owner row");
                return None;
            };
            Some(TenantResponse::from_parts(tenant, owner_id))
        })
        .collect();
    Ok(Json(AdminTenantListResponse { tenants }))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{id}",
    operation_id = "get_admin_tenant",
    tag = "Admin Tenants",
    summary = "テナント詳細（管理者）",
    params(("id" = Uuid, Path, description = "テナントID")),
    responses(
        (status = 200, description = "テナント", body = TenantResponse),
        CrudErrors,
    )
)]
pub async fn get_tenant(
    State(state): State<AppState>,
    _admin: AdminUser,
    Path(id): Path<Uuid>,
) -> Result<Json<TenantResponse>, AppError> {
    let tenant = tenants::Entity::find_by_id(id)
        .one(&state.db)
        .await?
        .ok_or(AppError::NotFound)?;
    let owner_id = crate::auth_helpers::require_tenant_owner_id(&state.db, id).await?;
    Ok(Json(TenantResponse::from_parts(tenant, owner_id)))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}",
    operation_id = "delete_admin_tenant",
    tag = "Admin Tenants",
    summary = "テナント強制削除（管理者）",
    params(("id" = Uuid, Path, description = "テナントID")),
    responses(
        (status = 204, description = "削除しました"),
        CrudErrors,
    )
)]
pub async fn delete_tenant(
    State(state): State<AppState>,
    admin: AdminUser,
    headers: HeaderMap,
    client_ip: ClientIp,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    // 監査ログを削除より先に書き、同じトランザクションで確定する。
    // 削除後に消したテナントの ID を `audit_logs.tenant_id`（外部キー）へ入れると違反になる。
    // 先に書いておけば、削除時に外部キー（ON DELETE SET NULL）がログの tenant_id を NULL にする。
    // 削除後も追えるよう、テナントの識別情報は metadata に残す。
    // テナント行は最初に FOR UPDATE で取る。一括失効（テナント行 → 束縛行）と逆順になるとデッドロックする。
    let txn = state.db.begin().await?;
    let tenant = tenants::Entity::find_by_id(id)
        .lock_exclusive()
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    record_audit(
        &txn,
        admin.user_id,
        "tenant.delete",
        "tenant",
        &id.to_string(),
        Some(id),
        Some(serde_json::json!({
            "tenant_id": id,
            "tenant_display_id": tenant.display_id,
            "tenant_name": tenant.name,
        })),
        &headers,
        &client_ip,
    )
    .await?;
    // 束縛が尽きた PAT を、束縛の Cascade より先に同じトランザクションで取り消す（`tenants::delete_tenant` と同じ）
    service::auth::unbind_tenant_from_tokens(&txn, id).await?;
    // プロジェクトも Cascade で消えるので、その画像も消す
    let project_icon_keys = service::project_icon::lock_tenant_icon_keys(&txn, id).await?;
    tenants::Entity::delete_by_id(id).exec(&txn).await?;
    txn.commit().await?;
    if let Some(key) = tenant.icon_storage_key {
        service::tenant_icon::delete_object(state.storage.as_ref(), &key).await;
    }
    for key in project_icon_keys {
        service::project_icon::delete_object(state.storage.as_ref(), &key).await;
    }

    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{tenant_id}/projects",
    tag = "Admin Tenants",
    summary = "テナント配下プロジェクト一覧（管理者・読取専用）",
    params(("tenant_id" = Uuid, Path, description = "テナントID")),
    responses(
        (status = 200, description = "プロジェクト一覧", body = AdminProjectListResponse),
        CrudErrors,
    )
)]
pub async fn list_tenant_projects(
    State(state): State<AppState>,
    _admin: AdminUser,
    Path(tenant_id): Path<Uuid>,
) -> Result<Json<AdminProjectListResponse>, AppError> {
    if tenants::Entity::find_by_id(tenant_id)
        .one(&state.db)
        .await?
        .is_none()
    {
        return Err(AppError::NotFound);
    }
    let projects = projects::Entity::find()
        .filter(projects::Column::TenantId.eq(tenant_id))
        .order_by_asc(projects::Column::Name)
        .all(&state.db)
        .await?;
    Ok(Json(AdminProjectListResponse {
        projects: service::project_responses::build_project_responses(&state.db, projects).await?,
    }))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{tenant_id}/projects/{project_id}/tasks",
    tag = "Admin Tenants",
    summary = "プロジェクト配下タスク一覧（管理者・読取専用）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    responses(
        (status = 200, description = "タスク一覧", body = AdminTaskListResponse),
        CrudErrors,
    )
)]
pub async fn list_tenant_project_tasks(
    State(state): State<AppState>,
    _admin: AdminUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<AdminTaskListResponse>, AppError> {
    let project_exists = projects::Entity::find_by_id(project_id)
        .filter(projects::Column::TenantId.eq(tenant_id))
        .one(&state.db)
        .await?
        .is_some();
    if !project_exists {
        return Err(AppError::NotFound);
    }
    if !table_exists(&state.db, "tasks").await? {
        return Ok(Json(AdminTaskListResponse { tasks: vec![] }));
    }

    let sql = "SELECT id, project_id, title FROM tasks
         WHERE project_id = $1 AND deleted_at IS NULL
         ORDER BY created_at DESC";
    let rows = state
        .db
        .query_all_raw(Statement::from_sql_and_values(
            state.db.get_database_backend(),
            sql,
            vec![project_id.into()],
        ))
        .await?;

    let tasks = rows
        .into_iter()
        .filter_map(|row| {
            Some(AdminTaskRow {
                id: row.try_get_by_index(0).ok()?,
                project_id: row.try_get_by_index(1).ok()?,
                title: row.try_get_by_index(2).ok()?,
            })
        })
        .collect();

    Ok(Json(AdminTaskListResponse { tasks }))
}
