use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use axum_valid::Valid;
use uuid::Uuid;

use crate::AppState;
use crate::error::AppError;
use crate::extractors::{ProjectAccess, ReadCredentials};
use crate::openapi::{CrudErrors, InvalidInputError};
use payload::milestones::*;
use service::access::ReadKind;
#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    tag = "Milestones",
    summary = "マイルストーン一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    responses(
        (status = 200, description = "マイルストーン一覧", body = [MilestoneResponse]),
        CrudErrors,
    )
)]
pub async fn list_milestones(
    State(state): State<AppState>,
    credentials: ReadCredentials,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Vec<MilestoneResponse>>, AppError> {
    credentials
        .authorize_read(
            &state,
            tenant_id,
            project_id,
            entity::scopes::Scope::ReadMilestone,
            ReadKind::Standard,
        )
        .await?;
    let list = service::milestones::list_milestones(&state.db, project_id.into()).await?;
    Ok(Json(list.into_iter().map(Into::into).collect()))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/",
    tag = "Milestones",
    summary = "マイルストーン作成",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body = CreateMilestoneRequest,
    responses(
        (status = 201, description = "作成されたマイルストーン", body = MilestoneResponse),
        CrudErrors,
        InvalidInputError,
    )
)]
pub async fn create_milestone(
    State(state): State<AppState>,
    access: ProjectAccess,
    Valid(Json(payload)): Valid<Json<CreateMilestoneRequest>>,
) -> Result<(StatusCode, Json<MilestoneResponse>), AppError> {
    access
        .auth
        .require_scope(entity::scopes::Scope::WriteMilestone)?;
    let model = service::milestones::create_milestone(
        &state.db,
        access.project_id(),
        access.auth.user_id,
        payload,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(model.into())))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{id}",
    tag = "Milestones",
    summary = "マイルストーン取得（完了率含む）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "マイルストーンID"),
    ),
    responses(
        (status = 200, description = "マイルストーン詳細", body = MilestoneDetail),
        CrudErrors,
    )
)]
pub async fn get_milestone(
    State(state): State<AppState>,
    credentials: ReadCredentials,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<Json<MilestoneDetail>, AppError> {
    let read = credentials
        .authorize_read(
            &state,
            tenant_id,
            project_id,
            entity::scopes::Scope::ReadMilestone,
            ReadKind::Standard,
        )
        .await?;
    Ok(Json(
        service::milestones::get_milestone(&state.db, project_id.into(), id, &read).await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/{id}",
    tag = "Milestones",
    summary = "マイルストーン更新",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "マイルストーンID"),
    ),
    request_body = UpdateMilestoneRequest,
    responses(
        (status = 200, description = "更新後のマイルストーン", body = MilestoneResponse),
        CrudErrors,
        InvalidInputError,
    )
)]
pub async fn update_milestone(
    State(state): State<AppState>,
    access: ProjectAccess,
    Path((_, _, id)): Path<(Uuid, Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<UpdateMilestoneRequest>>,
) -> Result<Json<MilestoneResponse>, AppError> {
    access
        .auth
        .require_scope(entity::scopes::Scope::WriteMilestone)?;
    let model =
        service::milestones::update_milestone(&state.db, access.project_id(), id, payload).await?;
    Ok(Json(model.into()))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}",
    tag = "Milestones",
    summary = "マイルストーン削除",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "マイルストーンID"),
    ),
    responses(
        (status = 204, description = "削除しました（タスクの milestone_id は NULL リセット）"),
        CrudErrors,
    )
)]
pub async fn delete_milestone(
    State(state): State<AppState>,
    access: ProjectAccess,
    Path((_, _, id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    access
        .auth
        .require_scope(entity::scopes::Scope::WriteMilestone)?;
    service::milestones::delete_milestone(&state.db, access.project_id(), id).await?;
    Ok(StatusCode::NO_CONTENT)
}
