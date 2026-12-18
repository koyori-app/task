//! 外部向け Webhook の管理 API（docs/dev/features/tasks/10.webhooks.md の「API」）。
//!
//! 一覧は `read:project`、配信履歴と変更は `write:project` + プロジェクト Admin
//! （またはテナントオーナー・そのプロジェクトに入れるテナント Admin。`require_project_admin`）。
//! 有効 / 無効の切り替えは専用の口を作らず、PUT の `is_active` で行う。

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use axum_valid::Valid;
use sea_orm::prelude::Uuid;

use crate::AppState;
use crate::error::AppError;
use crate::extractors::AuthUser;
use crate::handlers::project_members::require_project_admin;
use crate::openapi::{BadInputErrors, CrudErrors, InvalidInputError};
use entity::scopes::Scope;
use payload::webhooks::*;

async fn ensure_read_access(
    state: &AppState,
    auth: &AuthUser,
    tenant_id: Uuid,
    project_id: Uuid,
) -> Result<(), AppError> {
    auth.require_scope(Scope::ReadProject)?;
    auth.ensure_tenant_access(state, tenant_id, Some(project_id))
        .await
}

async fn ensure_admin_access(
    state: &AppState,
    auth: &AuthUser,
    tenant_id: Uuid,
    project_id: Uuid,
) -> Result<(), AppError> {
    auth.require_scope(Scope::WriteProject)?;
    auth.ensure_tenant_access(state, tenant_id, Some(project_id))
        .await?;
    require_project_admin(&state.db, tenant_id, project_id, auth.user_id).await
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    operation_id = "list_webhooks",
    tag = "Webhooks",
    summary = "Webhook 一覧（secret は返さない）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    responses(
        (status = 200, description = "Webhook 一覧", body = [WebhookResponse]),
        CrudErrors,
    )
)]
pub async fn list_webhooks(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Vec<WebhookResponse>>, AppError> {
    ensure_read_access(&state, &auth, tenant_id, project_id).await?;
    let is_admin = if auth.require_scope(Scope::WriteProject).is_ok() {
        match require_project_admin(&state.db, tenant_id, project_id, auth.user_id).await {
            Ok(()) => true,
            Err(AppError::Forbidden) => false,
            Err(error) => return Err(error),
        }
    } else {
        false
    };
    let rows = service::webhooks::list_webhooks(&state.db, project_id.into()).await?;
    Ok(Json(
        rows.into_iter()
            .map(|row| {
                if is_admin {
                    WebhookResponse::for_admin(row)
                } else {
                    row.into()
                }
            })
            .collect(),
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/",
    operation_id = "create_webhook",
    tag = "Webhooks",
    summary = "Webhook を作成（secret はこの応答でだけ平文で返す）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body = CreateWebhookRequest,
    responses(
        (status = 201, description = "作成した Webhook", body = CreateWebhookResponse),
        CrudErrors,
        BadInputErrors,
    )
)]
pub async fn create_webhook(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<CreateWebhookRequest>>,
) -> Result<(StatusCode, Json<CreateWebhookResponse>), AppError> {
    ensure_admin_access(&state, &auth, tenant_id, project_id).await?;
    let secret = payload.secret.clone();
    let model = service::webhooks::create_webhook(
        &state.db,
        &state.settings,
        project_id.into(),
        auth.user_id,
        payload,
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(CreateWebhookResponse {
            webhook: WebhookResponse::for_admin(model),
            secret,
        }),
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/{id}",
    operation_id = "update_webhook",
    tag = "Webhooks",
    summary = "Webhook を更新（有効 / 無効の切り替えも `is_active` で行う）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "Webhook ID"),
    ),
    request_body = UpdateWebhookRequest,
    responses(
        (status = 200, description = "更新後の Webhook", body = WebhookResponse),
        CrudErrors,
        BadInputErrors,
    )
)]
pub async fn update_webhook(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<UpdateWebhookRequest>>,
) -> Result<Json<WebhookResponse>, AppError> {
    ensure_admin_access(&state, &auth, tenant_id, project_id).await?;
    let model = service::webhooks::update_webhook(
        &state.db,
        &state.settings,
        project_id.into(),
        id,
        payload,
    )
    .await?;
    Ok(Json(WebhookResponse::for_admin(model)))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}",
    operation_id = "delete_webhook",
    tag = "Webhooks",
    summary = "Webhook を削除（配信履歴も消える）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "Webhook ID"),
    ),
    responses(
        (status = 204, description = "削除しました"),
        CrudErrors,
    )
)]
pub async fn delete_webhook(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    ensure_admin_access(&state, &auth, tenant_id, project_id).await?;
    service::webhooks::delete_webhook(&state.db, project_id.into(), id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{id}/deliveries",
    operation_id = "list_webhook_deliveries",
    tag = "Webhooks",
    summary = "配信履歴（新しい順）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "Webhook ID"),
        DeliveryListQuery,
    ),
    responses(
        (status = 200, description = "配信履歴", body = [WebhookDeliveryResponse]),
        CrudErrors,
        InvalidInputError,
    )
)]
pub async fn list_webhook_deliveries(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, Uuid)>,
    Valid(Query(query)): Valid<Query<DeliveryListQuery>>,
) -> Result<Json<Vec<WebhookDeliveryResponse>>, AppError> {
    ensure_admin_access(&state, &auth, tenant_id, project_id).await?;
    let rows =
        service::webhooks::list_webhook_deliveries(&state.db, project_id.into(), id, query.limit)
            .await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/deliveries/{delivery_id}/redeliver",
    operation_id = "redeliver_webhook_delivery",
    tag = "Webhooks",
    summary = "配信を手動で再送（同じ payload で新しい配信を作る。元の行は変えない）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "Webhook ID"),
        ("delivery_id" = Uuid, Path, description = "配信ID"),
    ),
    responses(
        (status = 201, description = "新しく積んだ配信", body = WebhookDeliveryResponse),
        CrudErrors,
    )
)]
pub async fn redeliver_webhook_delivery(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id, delivery_id)): Path<(Uuid, Uuid, Uuid, Uuid)>,
) -> Result<(StatusCode, Json<WebhookDeliveryResponse>), AppError> {
    ensure_admin_access(&state, &auth, tenant_id, project_id).await?;
    let model = service::webhooks::redeliver_webhook_delivery(
        &state.db,
        project_id.into(),
        id,
        delivery_id,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(model.into())))
}
