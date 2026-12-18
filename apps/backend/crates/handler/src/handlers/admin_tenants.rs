use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use sea_orm::prelude::Uuid;

use crate::{
    AppState, client_ip::ClientIp, error::AppError, extractors::AdminUser,
    handlers::admin_audit::audit_origin, openapi::CrudErrors,
};
use payload::admin_tenants::*;
use payload::tenants::TenantResponse;
use service::admin_tenants;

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
    let tenants = admin_tenants::list_all(&state.db)
        .await?
        .into_iter()
        // Owner の行が欠けたテナントは飛ばす（1 件で一覧の全体を落とさない）
        .filter_map(|(tenant, owner_id)| {
            let Some(owner_id) = owner_id else {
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
    let tenant = service::tenants::find(&state.db, id).await?;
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
    admin_tenants::delete(
        &state.db,
        state.storage.as_ref(),
        id,
        admin.user_id,
        audit_origin(&headers, &client_ip),
    )
    .await?;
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
    Ok(Json(AdminProjectListResponse {
        projects: admin_tenants::list_projects(&state.db, tenant_id).await?,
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
    Ok(Json(AdminTaskListResponse {
        tasks: admin_tenants::list_project_tasks(&state.db, tenant_id, project_id).await?,
    }))
}
