use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use axum_valid::Valid;
use sea_orm::sea_query::{CaseStatement, Expr, Func, LockType};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseTransaction, EntityTrait,
    PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, TransactionTrait, prelude::Uuid,
};
use std::collections::HashSet;

use crate::AppState;
use crate::error::AppError;
use crate::extractors::AuthUser;
use crate::openapi::CrudErrors;
use entity::project_statuses::{self, StatusCategory};
use entity::{projects, tasks};
use payload::statuses::*;

// プロジェクトの行のロックの中で呼ぶ。`project` の 2 つの参照を DB へ書く
async fn save_default_pointers(
    txn: &DatabaseTransaction,
    project: &projects::Model,
) -> Result<(), AppError> {
    projects::Entity::update_many()
        .col_expr(
            projects::Column::DefaultStatusId,
            Expr::value(project.default_status_id),
        )
        .col_expr(
            projects::Column::DefaultDoneStatusId,
            Expr::value(project.default_done_status_id),
        )
        .filter(projects::Column::Id.eq(project.id))
        .exec(txn)
        .await?;
    Ok(())
}

/// `except` を除いた完了ステータスのうち、並び順が最初のもの
fn next_done(statuses: &[project_statuses::Model], except: Uuid) -> Option<Uuid> {
    statuses
        .iter()
        .filter(|status| status.is_done() && status.id != except)
        .min_by_key(|status| (status.position, status.id))
        .map(|status| status.id)
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    tag = "Statuses",
    summary = "カスタムステータス一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    responses(
        (status = 200, description = "ステータス一覧（position 順）", body = [ProjectStatusResponse]),
        CrudErrors,
    )
)]
pub async fn list_statuses(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Vec<ProjectStatusResponse>>, AppError> {
    auth.require_scope(entity::scopes::Scope::ReadTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let statuses = project_statuses::Entity::find()
        .filter(project_statuses::Column::ProjectId.eq(project_id))
        .order_by_asc(project_statuses::Column::Position)
        .all(&state.db)
        .await?;
    // ステータスより後に読む。先に読むと、間に作られて既定になった行が既定でなく見える
    let project = projects::Entity::find_by_id(project_id)
        .one(&state.db)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(Json(
        statuses
            .into_iter()
            .map(|status| ProjectStatusResponse::from_parts(status, &project))
            .collect(),
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/",
    tag = "Statuses",
    summary = "カスタムステータス作成",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body = CreateStatusRequest,
    responses(
        (status = 201, description = "作成されたステータス", body = ProjectStatusResponse),
        CrudErrors,
    )
)]
pub async fn create_status(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<CreateStatusRequest>>,
) -> Result<(StatusCode, Json<ProjectStatusResponse>), AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    // 完了ステータスは複数持てる。既定の完了（「完了にする」操作の移動先）は
    // 完了ステータスにしか付けられない。
    if payload.is_default_done && payload.category != StatusCategory::Done {
        return Err(AppError::BadRequest);
    }
    let txn = state.db.begin().await?;
    // 既定の参照はプロジェクトの行が持つ。その行のロックで、このプロジェクトの
    // ステータスの書き込みを直列にする（update_status と同じ順）。
    let mut project = projects::Entity::find_by_id(project_id)
        .lock(LockType::Update)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    let status = project_statuses::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id),
        name: Set(payload.name),
        color: Set(payload.color),
        position: Set(payload.position),
        category: Set(payload.category),
        created_at: Set(chrono::Utc::now().into()),
    }
    .insert(&txn)
    .await?;
    if payload.is_default {
        project.default_status_id = Some(status.id);
    }
    // 既定の完了が無いプロジェクトへ足す完了ステータスは、既定の完了にする。
    if payload.is_default_done || (status.is_done() && project.default_done_status_id.is_none()) {
        project.default_done_status_id = Some(status.id);
    }
    save_default_pointers(&txn, &project).await?;
    txn.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(ProjectStatusResponse::from_parts(status, &project)),
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/{id}",
    tag = "Statuses",
    summary = "カスタムステータス更新",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "ステータスID"),
    ),
    request_body = UpdateStatusRequest,
    responses(
        (status = 200, description = "更新後のステータス", body = ProjectStatusResponse),
        CrudErrors,
    )
)]
pub async fn update_status(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<UpdateStatusRequest>>,
) -> Result<Json<ProjectStatusResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let txn = state.db.begin().await?;
    // Serialize status changes for the project. In particular, two concurrent requests
    // must not both observe themselves as the next Done state.
    let mut project = projects::Entity::find_by_id(project_id)
        .lock(LockType::Update)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    let statuses = project_statuses::Entity::find()
        .filter(project_statuses::Column::ProjectId.eq(project_id))
        .lock(LockType::Update)
        .all(&txn)
        .await?;
    let status = statuses
        .iter()
        .find(|status| status.id == id)
        .cloned()
        .ok_or(AppError::NotFound)?;
    let was_done = status.is_done();
    let becomes_done = payload.category.unwrap_or(status.category) == StatusCategory::Done;
    // 既定と既定の完了は外すだけの操作ができない。別のステータスへ付け替える。
    if payload.is_default == Some(false) && project.default_status_id == Some(id) {
        return Err(AppError::BadRequest);
    }
    if payload.is_default_done == Some(false) && project.default_done_status_id == Some(id) {
        return Err(AppError::BadRequest);
    }
    // 完了ステータスは複数持てるが、0 個にはできない（完了の行き先が無くなる）。
    let demoting_done = was_done && !becomes_done;
    let fallback_done = next_done(&statuses, id);
    if demoting_done && fallback_done.is_none() {
        return Err(AppError::BadRequest);
    }
    // 既定の完了は完了ステータスにしか付けられない。
    if payload.is_default_done == Some(true) && !becomes_done {
        return Err(AppError::BadRequest);
    }
    if payload.is_default == Some(true) {
        project.default_status_id = Some(id);
    }
    if payload.is_default_done == Some(true)
        || (becomes_done && project.default_done_status_id.is_none())
    {
        project.default_done_status_id = Some(id);
    }
    if demoting_done && project.default_done_status_id == Some(id) {
        project.default_done_status_id = fallback_done;
    }
    let mut active: project_statuses::ActiveModel = status.into();
    if demoting_done {
        // 完了でなくなったので、このステータスに居るタスクの完了時刻と担当者の完了を消す。
        tasks::Entity::update_many()
            .col_expr(
                tasks::Column::CompletedAt,
                Expr::value(Option::<chrono::DateTime<chrono::Utc>>::None),
            )
            .filter(tasks::Column::StatusId.eq(id))
            .filter(tasks::Column::DeletedAt.is_null())
            .exec(&txn)
            .await?;
        // ロック順は「タスク行 → 担当者行」。タスクの更新より前に担当者行を触らない
        service::task_completion::reset_assignee_completions_in_status(&txn, id).await?;
    }
    if becomes_done && !was_done {
        tasks::Entity::update_many()
            .col_expr(
                tasks::Column::CompletedAt,
                Expr::expr(Func::coalesce([
                    Expr::col(tasks::Column::CompletedAt),
                    Expr::current_timestamp(),
                ])),
            )
            .filter(tasks::Column::StatusId.eq(id))
            .filter(tasks::Column::DeletedAt.is_null())
            .exec(&txn)
            .await?;
    }
    if let Some(v) = payload.name {
        active.name = Set(v);
    }
    if let Some(v) = payload.color {
        active.color = Set(v);
    }
    if let Some(v) = payload.position {
        active.position = Set(v);
    }
    if let Some(v) = payload.category {
        active.category = Set(v);
    }
    let updated = active.update(&txn).await?;
    save_default_pointers(&txn, &project).await?;

    txn.commit().await?;
    Ok(Json(ProjectStatusResponse::from_parts(updated, &project)))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/reorder",
    tag = "Statuses",
    summary = "ステータス並び順一括更新",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body = ReorderRequest,
    responses(
        (status = 200, description = "並び替え後のステータス一覧", body = [ProjectStatusResponse]),
        CrudErrors,
    )
)]
pub async fn reorder_statuses(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Json(payload): Json<ReorderRequest>,
) -> Result<Json<Vec<ProjectStatusResponse>>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    // 並べ替えは全件の並びを渡す。ステータスを 1 件も持たないプロジェクトでも空の入力は受けない
    // （0 件同士で件数の検査を通り、WHEN の無い CASE が構文エラーになって 500 だった）。
    if payload.ids.is_empty() {
        return Err(AppError::BadRequest);
    }

    let txn = state.db.begin().await?;
    // Same lock order as create_status / update_status: take the stable project
    // row first, then the whole status set, so concurrent status writes for this
    // project serialize instead of racing on an unlocked read.
    let project = projects::Entity::find_by_id(project_id)
        .lock(LockType::Update)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    let existing = project_statuses::Entity::find()
        .filter(project_statuses::Column::ProjectId.eq(project_id))
        .lock(LockType::Update)
        .all(&txn)
        .await?;
    if payload.ids.len() != existing.len() {
        return Err(AppError::BadRequest);
    }
    let existing_ids: HashSet<Uuid> = existing.iter().map(|s| s.id).collect();
    if payload.ids.len() != payload.ids.iter().collect::<HashSet<_>>().len()
        || payload.ids.iter().any(|id| !existing_ids.contains(id))
    {
        return Err(AppError::BadRequest);
    }

    // Reassign every position in a single UPDATE via a CASE expression instead of
    // the previous per-id find + update loop (N+1). The payload is a bijection
    // onto the locked status set, and (project_id, position) has no unique
    // constraint, so reassigning the whole set at once cannot transiently collide.
    // The final `finally` keeps any unmatched row's current position, guarding the
    // NOT NULL column even though the bijection means every row is matched.
    let mut position_case = CaseStatement::new();
    for (pos, sid) in payload.ids.iter().enumerate() {
        position_case = position_case.case(
            project_statuses::Column::Id.eq(*sid),
            Expr::value(pos as i16),
        );
    }
    project_statuses::Entity::update_many()
        .col_expr(
            project_statuses::Column::Position,
            position_case
                .finally(Expr::col(project_statuses::Column::Position))
                .into(),
        )
        .filter(project_statuses::Column::ProjectId.eq(project_id))
        .exec(&txn)
        .await?;

    let updated = project_statuses::Entity::find()
        .filter(project_statuses::Column::ProjectId.eq(project_id))
        .order_by_asc(project_statuses::Column::Position)
        .all(&txn)
        .await?;
    txn.commit().await?;
    Ok(Json(
        updated
            .into_iter()
            .map(|status| ProjectStatusResponse::from_parts(status, &project))
            .collect(),
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}",
    tag = "Statuses",
    summary = "カスタムステータス削除",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "ステータスID"),
        ("migrate_to_status_id" = Option<Uuid>, Query, description = "移行先ステータスID（タスクが存在する場合は必須）"),
    ),
    responses(
        (status = 204, description = "削除しました"),
        CrudErrors,
    )
)]
pub async fn delete_status(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, Uuid)>,
    axum::extract::Query(q): axum::extract::Query<DeleteStatusQuery>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;

    let txn = state.db.begin().await?;
    let mut project = projects::Entity::find_by_id(project_id)
        .lock(LockType::Update)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    let statuses = project_statuses::Entity::find()
        .filter(project_statuses::Column::ProjectId.eq(project_id))
        .lock(LockType::Update)
        .all(&txn)
        .await?;
    let status = statuses
        .iter()
        .find(|status| status.id == id)
        .cloned()
        .ok_or(AppError::NotFound)?;

    if project.default_status_id == Some(id) {
        return Err(AppError::BadRequest);
    }
    if status.is_done() {
        let Some(fallback_done) = next_done(&statuses, id) else {
            return Err(AppError::BadRequest);
        };
        // 既定の完了を消すときは、消す前に残りの完了の先頭へ付け替える（FK が DELETE を止める）
        if project.default_done_status_id == Some(id) {
            project.default_done_status_id = Some(fallback_done);
            save_default_pointers(&txn, &project).await?;
        }
    }

    let task_count = tasks::Entity::find()
        .filter(tasks::Column::StatusId.eq(id))
        .filter(tasks::Column::DeletedAt.is_null())
        .count(&txn)
        .await?;

    if task_count > 0 {
        let migrate_to = q.migrate_to_status_id.ok_or(AppError::BadRequest)?;
        if migrate_to == id {
            return Err(AppError::BadRequest);
        }
        // The locked snapshot also verifies that the target belongs to this project.
        let target_status = statuses
            .iter()
            .find(|status| status.id == migrate_to)
            .ok_or(AppError::NotFound)?;

        let mut update =
            tasks::Entity::update_many().col_expr(tasks::Column::StatusId, Expr::value(migrate_to));
        // 完了から未完了へ移すタスクは、担当者の完了も消す。ロック順は「タスク行 → 担当者行」
        // なので、先にタスク行を取ってから担当者行を更新する
        if status.is_done() && !target_status.is_done() {
            service::task_completion::lock_tasks_in_status(&txn, id).await?;
            service::task_completion::reset_assignee_completions_in_status(&txn, id).await?;
        }
        update = if target_status.is_done() {
            update.col_expr(
                tasks::Column::CompletedAt,
                Expr::expr(Func::coalesce([
                    Expr::col(tasks::Column::CompletedAt),
                    Expr::current_timestamp(),
                ])),
            )
        } else {
            update.col_expr(
                tasks::Column::CompletedAt,
                Expr::value(Option::<chrono::DateTime<chrono::Utc>>::None),
            )
        };
        update
            .filter(tasks::Column::StatusId.eq(id))
            .filter(tasks::Column::DeletedAt.is_null())
            .exec(&txn)
            .await?;
        project_statuses::Entity::delete_by_id(id)
            .exec(&txn)
            .await?;
    } else {
        project_statuses::Entity::delete_by_id(id)
            .exec(&txn)
            .await?;
    }
    txn.commit().await?;

    Ok(StatusCode::NO_CONTENT)
}
