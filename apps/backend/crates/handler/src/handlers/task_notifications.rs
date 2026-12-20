use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use axum_valid::Valid;
use sea_orm::prelude::Uuid;

use crate::AppState;
use crate::error::AppError;
use crate::extractors::{AuthMethod, AuthUser};
use crate::handlers::tasks::resolve_task;
use crate::openapi::CrudErrors;
use entity::scopes::Scope;
use payload::task_notifications::*;
use service::notifications::ensure_watcher;
use service::task_notifications::{self as svc, NotificationScope, PatBinding};

/// 認証方式ごとの通知の視界を出す（中身は `service::task_notifications::notification_scope`）。
///
/// どちらの区分のスコープも無ければ、DB を引く前に Forbidden。
async fn notification_scope_for(
    db: &sea_orm::DatabaseConnection,
    auth: &AuthUser,
    task_scope: Scope,
    review_scope: Scope,
) -> Result<NotificationScope, AppError> {
    let allow_tasks = auth.require_scope(task_scope).is_ok();
    let allow_reviews = auth.require_scope(review_scope).is_ok();
    if !allow_tasks && !allow_reviews {
        return Err(AppError::Forbidden);
    }
    let pat = match &auth.method {
        AuthMethod::Session | AuthMethod::DeviceToken { .. } => None,
        AuthMethod::PersonalToken {
            tenant_ids,
            allowed_project_ids,
            ..
        } => Some(PatBinding {
            tenant_ids,
            allowed_project_ids: allowed_project_ids.as_deref(),
            allow_tasks,
            allow_reviews,
        }),
    };
    svc::notification_scope(db, auth.user_id, auth.totp_enabled, pat).await
}

#[utoipa::path(get, path = "/{id}/watchers", tag = "Tasks", params(("tenant_id" = Uuid, Path, description = "テナントID"), ("project_id" = Uuid, Path, description = "プロジェクトID"), ("id" = String, Path, description = "タスクID")), responses((status = 200, body = WatcherListResponse, description = "ウォッチャー一覧"), CrudErrors))]
#[axum::debug_handler]
pub async fn list_watchers(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<Json<WatcherListResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::ReadTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    Ok(Json(svc::list_watchers(&state.db, task.id).await?))
}

#[utoipa::path(post, path = "/{id}/watch", tag = "Tasks", params(("tenant_id" = Uuid, Path, description = "テナントID"), ("project_id" = Uuid, Path, description = "プロジェクトID"), ("id" = String, Path, description = "タスクID")), responses((status = 201, description = "ウォッチしました"), CrudErrors))]
#[axum::debug_handler]
pub async fn start_watch(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    ensure_watcher(&state.db, task.id, auth.user_id).await?;
    Ok(StatusCode::CREATED)
}

#[utoipa::path(delete, path = "/{id}/watch", tag = "Tasks", params(("tenant_id" = Uuid, Path, description = "テナントID"), ("project_id" = Uuid, Path, description = "プロジェクトID"), ("id" = String, Path, description = "タスクID")), responses((status = 204, description = "ウォッチを解除しました"), CrudErrors))]
#[axum::debug_handler]
pub async fn stop_watch(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    svc::remove_watcher(&state.db, task.id, auth.user_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/me/notifications",
    tag = "Notifications",
    params(ListNotificationsQuery),
    responses((status = 200, body = NotificationListResponse, description = "通知一覧"), CrudErrors)
)]
pub async fn list_notifications(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(q): Query<ListNotificationsQuery>,
) -> Result<Json<NotificationListResponse>, AppError> {
    let scope =
        notification_scope_for(&state.db, &auth, Scope::ReadTask, Scope::ReadReview).await?;
    Ok(Json(
        svc::list_notifications(&state.db, auth.user_id, &scope, &q).await?,
    ))
}

#[utoipa::path(patch, path = "/me/notifications/{id}/read", tag = "Notifications", params(("id" = Uuid, Path, description = "通知ID")), responses((status = 200, body = NotificationItem, description = "既読にした通知"), CrudErrors))]
#[axum::debug_handler]
pub async fn mark_notification_read(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<NotificationItem>, AppError> {
    let scope =
        notification_scope_for(&state.db, &auth, Scope::WriteTask, Scope::WriteReview).await?;
    Ok(Json(
        svc::mark_notification_read(&state.db, auth.user_id, &scope, id).await?,
    ))
}

#[utoipa::path(patch, path = "/me/notifications/read-all", tag = "Notifications", responses((status = 204, description = "すべて既読にしました"), CrudErrors))]
#[axum::debug_handler]
pub async fn mark_all_notifications_read(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<StatusCode, AppError> {
    let scope =
        notification_scope_for(&state.db, &auth, Scope::WriteTask, Scope::WriteReview).await?;
    svc::mark_all_notifications_read(&state.db, auth.user_id, &scope).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(get, path = "/me/notification-settings/{project_id}", tag = "Notifications",
    params(("project_id" = Uuid, Path)), responses((status = 200, body = NotificationSettingsResponse, description = "通知設定"), CrudErrors))]
#[axum::debug_handler]
pub async fn get_notification_settings(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(project_id): Path<Uuid>,
) -> Result<Json<NotificationSettingsResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::ReadTask)?;
    let tenant_id = svc::project_tenant_id(&state.db, project_id).await?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    Ok(Json(
        svc::get_notification_settings(&state.db, auth.user_id, project_id).await?,
    ))
}

#[utoipa::path(put, path = "/me/notification-settings/{project_id}", tag = "Notifications", request_body = UpdateNotificationSettingsRequest,
    params(("project_id" = Uuid, Path)), responses((status = 200, body = NotificationSettingsResponse, description = "更新後の通知設定"), CrudErrors, crate::openapi::InvalidInputError))]
#[axum::debug_handler]
pub async fn update_notification_settings(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(project_id): Path<Uuid>,
    Valid(Json(payload)): Valid<Json<UpdateNotificationSettingsRequest>>,
) -> Result<Json<NotificationSettingsResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    let tenant_id = svc::project_tenant_id(&state.db, project_id).await?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    Ok(Json(
        svc::update_notification_settings(&state.db, auth.user_id, project_id, payload).await?,
    ))
}
