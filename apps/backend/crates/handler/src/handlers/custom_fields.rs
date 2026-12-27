use crate::AppState;
use crate::error::{AppError, ServerError};
use crate::extractors::{ProjectAccess, ReadCredentials};
use crate::openapi::{BadInputErrors, CrudErrors};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use axum_valid::Valid;
use payload::custom_fields::*;
use service::access::ReadKind;
use uuid::Uuid;

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    tag = "Custom Fields",
    summary = "プロジェクトのカスタムフィールド一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    responses(
        (status = 200, description = "カスタムフィールド一覧", body = CustomFieldListResponse),
        CrudErrors,
    )
)]
pub async fn list_custom_fields(
    State(state): State<AppState>,
    credentials: ReadCredentials,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<CustomFieldListResponse>, AppError> {
    credentials
        .authorize_read(
            &state,
            tenant_id,
            project_id,
            entity::scopes::Scope::ReadTask,
            ReadKind::Standard,
        )
        .await?;
    let fields = service::custom_fields::list_custom_fields(&state.db, project_id.into()).await?;
    Ok(Json(CustomFieldListResponse {
        fields: fields.into_iter().map(Into::into).collect(),
    }))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/",
    tag = "Custom Fields",
    summary = "カスタムフィールド作成",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body = CreateCustomFieldRequest,
    responses(
        (status = 201, description = "作成されたカスタムフィールド", body = ProjectCustomFieldResponse),
        (status = 409, description = "同じ名前のカスタムフィールドがプロジェクトにすでにある（一意制約の違反）", body = ServerError),
        CrudErrors,
        BadInputErrors,
    )
)]
pub async fn create_custom_field(
    State(state): State<AppState>,
    access: ProjectAccess,
    Valid(Json(payload)): Valid<Json<CreateCustomFieldRequest>>,
) -> Result<(StatusCode, Json<ProjectCustomFieldResponse>), AppError> {
    access
        .auth
        .require_scope(entity::scopes::Scope::WriteTask)?;
    let field =
        service::custom_fields::create_custom_field(&state.db, access.project_id(), payload)
            .await?;
    Ok((StatusCode::CREATED, Json(field.into())))
}

#[axum::debug_handler]
#[utoipa::path(
    patch,
    path = "/{field_id}",
    tag = "Custom Fields",
    summary = "カスタムフィールド更新",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("field_id" = Uuid, Path, description = "カスタムフィールドID"),
    ),
    request_body = UpdateCustomFieldRequest,
    responses(
        (status = 200, description = "更新後のカスタムフィールド", body = ProjectCustomFieldResponse),
        (status = 409, description = "変更後の名前のカスタムフィールドがすでにある、または外す選択肢を使っているタスクがある", body = ServerError),
        CrudErrors,
        BadInputErrors,
    )
)]
pub async fn update_custom_field(
    State(state): State<AppState>,
    access: ProjectAccess,
    Path((_, _, field_id)): Path<(Uuid, Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<UpdateCustomFieldRequest>>,
) -> Result<Json<ProjectCustomFieldResponse>, AppError> {
    access
        .auth
        .require_scope(entity::scopes::Scope::WriteTask)?;
    let field = service::custom_fields::update_custom_field(
        &state.db,
        access.project_id(),
        field_id,
        payload,
    )
    .await?;
    Ok(Json(field.into()))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{field_id}",
    tag = "Custom Fields",
    summary = "カスタムフィールド削除",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("field_id" = Uuid, Path, description = "カスタムフィールドID"),
    ),
    responses(
        (status = 204, description = "削除しました"),
        CrudErrors,
    )
)]
pub async fn delete_custom_field(
    State(state): State<AppState>,
    access: ProjectAccess,
    Path((_, _, field_id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    access
        .auth
        .require_scope(entity::scopes::Scope::WriteTask)?;
    service::custom_fields::delete_custom_field(&state.db, access.project_id(), field_id).await?;
    Ok(StatusCode::NO_CONTENT)
}
