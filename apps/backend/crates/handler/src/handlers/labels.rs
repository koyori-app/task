use crate::AppState;
use crate::error::{AppError, ServerError};
use crate::extractors::{ProjectAccess, ReadCredentials};
use crate::openapi::{BadInputErrors, CrudErrors, InvalidInputError};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use axum_valid::Valid;
use payload::labels::*;
use service::access::ReadKind;
use uuid::Uuid;

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    tag = "Labels",
    summary = "プロジェクトのラベル一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    responses(
        (status = 200, description = "ラベル一覧", body = [LabelResponse]),
        CrudErrors,
    )
)]
pub async fn list_labels(
    State(state): State<AppState>,
    credentials: ReadCredentials,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Vec<LabelResponse>>, AppError> {
    credentials
        .authorize_read(
            &state,
            tenant_id,
            project_id,
            entity::scopes::Scope::ReadTask,
            ReadKind::Standard,
        )
        .await?;
    let list = service::labels::list_labels(&state.db, project_id.into()).await?;
    Ok(Json(list.into_iter().map(Into::into).collect()))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/",
    tag = "Labels",
    summary = "ラベル作成",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body = CreateLabelRequest,
    responses(
        (status = 201, description = "作成されたラベル", body = LabelResponse),
        (status = 409, description = "同じ名前のラベルがプロジェクトにすでにある（一意制約の違反）", body = ServerError),
        CrudErrors,
        InvalidInputError,
    )
)]
pub async fn create_label(
    State(state): State<AppState>,
    access: ProjectAccess,
    Valid(Json(payload)): Valid<Json<CreateLabelRequest>>,
) -> Result<(StatusCode, Json<LabelResponse>), AppError> {
    access
        .auth
        .require_scope(entity::scopes::Scope::WriteTask)?;
    let label = service::labels::create_label(&state.db, access.project_id(), payload).await?;
    Ok((StatusCode::CREATED, Json(label.into())))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/{id}",
    tag = "Labels",
    summary = "ラベル更新",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "ラベルID"),
    ),
    request_body = UpdateLabelRequest,
    responses(
        (status = 200, description = "更新後のラベル", body = LabelResponse),
        (status = 409, description = "変更後の名前のラベルがプロジェクトにすでにある（一意制約の違反）", body = ServerError),
        CrudErrors,
        InvalidInputError,
    )
)]
pub async fn update_label(
    State(state): State<AppState>,
    access: ProjectAccess,
    Path((_, _, id)): Path<(Uuid, Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<UpdateLabelRequest>>,
) -> Result<Json<LabelResponse>, AppError> {
    access
        .auth
        .require_scope(entity::scopes::Scope::WriteTask)?;
    let label = service::labels::update_label(&state.db, access.project_id(), id, payload).await?;
    Ok(Json(label.into()))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}",
    tag = "Labels",
    summary = "ラベル削除",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "ラベルID"),
    ),
    responses(
        (status = 204, description = "削除しました"),
        CrudErrors,
    )
)]
pub async fn delete_label(
    State(state): State<AppState>,
    access: ProjectAccess,
    Path((_, _, id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    access
        .auth
        .require_scope(entity::scopes::Scope::WriteTask)?;
    service::labels::delete_label(&state.db, access.project_id(), id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/export",
    tag = "Labels",
    summary = "ラベルを JSON エクスポート",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    responses(
        (status = 200, description = "エクスポートデータ", body = LabelExport),
        CrudErrors,
    )
)]
pub async fn export_labels(
    State(state): State<AppState>,
    access: ProjectAccess,
) -> Result<Json<LabelExport>, AppError> {
    access.auth.require_scope(entity::scopes::Scope::ReadTask)?;
    let list = service::labels::list_labels(&state.db, access.project_id()).await?;
    let items = list
        .into_iter()
        .map(|l| LabelExportItem {
            name: l.name,
            color: l.color,
            description: l.description,
            icon_emoji: Some(l.icon_emoji),
        })
        .collect();
    Ok(Json(LabelExport {
        version: 1,
        labels: items,
    }))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/import",
    tag = "Labels",
    summary = "ラベルを JSON インポート",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body = ImportLabelRequest,
    responses(
        (status = 200, description = "インポート後のラベル一覧", body = [LabelResponse]),
        CrudErrors,
        BadInputErrors,
    )
)]
pub async fn import_labels(
    State(state): State<AppState>,
    access: ProjectAccess,
    Valid(Json(payload)): Valid<Json<ImportLabelRequest>>,
) -> Result<Json<Vec<LabelResponse>>, AppError> {
    access
        .auth
        .require_scope(entity::scopes::Scope::WriteTask)?;
    let list = service::labels::import_labels(&state.db, access.project_id(), payload).await?;
    Ok(Json(list.into_iter().map(Into::into).collect()))
}
