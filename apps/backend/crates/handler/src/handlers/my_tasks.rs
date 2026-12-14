use axum::{
    Json,
    extract::{Path, Query, State},
};
use sea_orm::prelude::Uuid;

use crate::AppState;
use crate::error::AppError;
use crate::extractors::AuthUser;
use crate::openapi::CrudErrors;
use entity::scopes::Scope;
use payload::my_tasks::*;
use payload::projects::ProjectResponse;

// 本体は service にある。ホーム（dashboard）はこのパスで使う
pub(crate) use service::my_tasks::build_my_task_item;

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/personal-project",
    tag = "My Tasks",
    summary = "個人プロジェクトを取得（未存在なら自動生成）",
    params(("tenant_id" = Uuid, Path, description = "テナントID")),
    responses(
        (status = 200, description = "個人プロジェクト", body = ProjectResponse),
        CrudErrors,
    )
)]
pub async fn get_personal_project(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(tenant_id): Path<Uuid>,
) -> Result<Json<ProjectResponse>, AppError> {
    auth.require_scope(Scope::ReadProject)?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;
    let project =
        service::my_tasks::get_or_create_personal_project(&state.db, tenant_id, auth.user_id)
            .await?;
    Ok(Json(
        service::project_responses::build_project_response(&state.db, project).await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/tasks",
    tag = "My Tasks",
    summary = "自分に割り当てられたタスク一覧（テナント横断）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ListMyTasksQuery,
    ),
    responses(
        (status = 200, description = "My Tasks 一覧", body = MyTasksListResponse),
        CrudErrors,
    )
)]
pub async fn list_my_tasks(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(tenant_id): Path<Uuid>,
    Query(q): Query<ListMyTasksQuery>,
) -> Result<Json<MyTasksListResponse>, AppError> {
    auth.require_scope(Scope::ReadTask)?;
    // project-only の客分にも My Tasks を開く（テナント選択後の着地）。
    // 客分には明示 member の project の分だけに絞る
    let guest_project_ids = auth
        .ensure_tenant_access_or_guest_scope(&state, tenant_id)
        .await?;
    Ok(Json(
        service::my_tasks::list_my_tasks(&state.db, tenant_id, auth.user_id, guest_project_ids, &q)
            .await?,
    ))
}
