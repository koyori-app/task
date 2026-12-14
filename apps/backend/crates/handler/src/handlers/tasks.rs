use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use axum_valid::Valid;
use sea_orm::sea_query::LockType;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, IsolationLevel,
    QueryFilter, QueryOrder, QuerySelect, TransactionTrait, prelude::Uuid,
};
use std::collections::HashMap;

use crate::AppState;
use crate::auth_helpers::require_project_access;
use crate::error::AppError;
use crate::extractors::AuthUser;
use crate::openapi::CrudErrors;
use entity::{task_assignees, task_relations, tasks};
use payload::task_query::*;
use payload::tasks::*;
use service::db::is_postgres_unique_violation;
use service::notifications::notify_assigned;
use service::task_activities::record_activity;
use service::task_responses::{
    build_task_detail_response, build_task_detail_responses, build_task_response,
    build_task_responses,
};

// ─── Task lookup (UUID or KEY-N) ─────────────────────────────────────────

pub(crate) async fn resolve_task(
    state: &AppState,
    tenant_id: Uuid,
    project_id: Uuid,
    id_str: &str,
) -> Result<tasks::Model, AppError> {
    service::tasks::resolve_task(&state.db, tenant_id, project_id, id_str).await
}

// ─── Cycle detection ─────────────────────────────────────────────────────

/// `blocker → blocked` を足すと循環になるか（`blocked` から依存を辿って `blocker` に届くか）。
/// 同じプロジェクトの削除されていないタスクだけを辿る。再帰 CTE 1 本で判定し、
/// UNION の重複除去が id 単位なので、既存の循環や菱形があっても止まる（TASK-647）。
async fn would_create_cycle<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    blocker: Uuid,
    blocked: Uuid,
) -> Result<bool, AppError> {
    let row = db
        .query_one_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            r#"WITH RECURSIVE reachable(id) AS (
                SELECT t.id FROM tasks t
                WHERE t.id = $3 AND t.project_id = $1 AND t.deleted_at IS NULL
                UNION
                SELECT n.id FROM reachable r
                JOIN task_relations rel ON rel.blocker_task_id = r.id
                JOIN tasks n ON n.id = rel.blocked_task_id
                    AND n.project_id = $1 AND n.deleted_at IS NULL
            )
            SELECT EXISTS (SELECT 1 FROM reachable WHERE id = $2) AS cycle"#,
            [project_id.into(), blocker.into(), blocked.into()],
        ))
        .await?
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!("cycle check returned no row")))?;
    Ok(row.try_get("", "cycle")?)
}

// ─── Tasks ───────────────────────────────────────────────────────────────

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    tag = "Tasks",
    summary = "タスク一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ListTasksQuery,
    ),
    responses(
        (status = 200, description = "タスク一覧", body = TaskListResponse),
        (status = 400, description = "条件式が不正", body = TaskQueryErrorResponse),
        CrudErrors,
    )
)]
pub async fn list_tasks(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Query(q): Query<ListTasksQuery>,
) -> Result<Response, AppError> {
    auth.require_scope(entity::scopes::Scope::ReadTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;

    match service::task_list::list_tasks(&state.db, project_id, auth.user_id, q).await? {
        Ok(list) => Ok(Json(list).into_response()),
        Err(errors) => Ok((
            StatusCode::BAD_REQUEST,
            Json(TaskQueryErrorResponse {
                message: INVALID_TASK_QUERY.into(),
                errors,
            }),
        )
            .into_response()),
    }
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/",
    tag = "Tasks",
    summary = "タスク作成",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body = CreateTaskRequest,
    responses(
        (status = 201, description = "作成されたタスク", body = TaskDetailResponse),
        CrudErrors,
    )
)]
pub async fn create_task(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<CreateTaskRequest>>,
) -> Result<(StatusCode, Json<TaskDetailResponse>), AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;

    let ctx = service::tasks::CreateTaskContext {
        tenant_id,
        project_id,
        actor_id: auth.user_id,
    };
    let model = service::tasks::create_task(&state.db, &ctx, payload).await?;
    Ok((
        StatusCode::CREATED,
        Json(build_task_detail_response(&state.db, project_id, model, auth.user_id).await?),
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/bulk-create",
    tag = "Tasks",
    summary = "タスク一括作成",
    description = "1〜100 件を 1 トランザクションで作成する。1 件でも失敗したら全件ロールバックし、\
        400 で `tasks[i]: 理由` を返す。検証・通知・アクティビティ・Webhook は単体作成と同じで件数分出る。\
        同一リクエスト内のタスクは互いに参照できない。",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body = BulkCreateTasksRequest,
    responses(
        (status = 201, description = "作成されたタスク（入力と同じ順）", body = BulkCreateTasksResponse),
        CrudErrors,
    )
)]
pub async fn bulk_create_tasks(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<BulkCreateTasksRequest>>,
) -> Result<(StatusCode, Json<BulkCreateTasksResponse>), AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;

    let ctx = service::tasks::CreateTaskContext {
        tenant_id,
        project_id,
        actor_id: auth.user_id,
    };
    let models = service::tasks::bulk_create_tasks(&state.db, &ctx, payload).await?;

    let tasks = build_task_detail_responses(&state.db, project_id, models, auth.user_id).await?;
    Ok((StatusCode::CREATED, Json(BulkCreateTasksResponse { tasks })))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{id}",
    tag = "Tasks",
    summary = "タスク取得",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID（UUID または ENG-42 形式）"),
    ),
    responses(
        (status = 200, description = "タスク", body = TaskDetailResponse),
        CrudErrors,
    )
)]
pub async fn get_task(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<Json<TaskDetailResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::ReadTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    Ok(Json(
        build_task_detail_response(&state.db, project_id, task, auth.user_id).await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/{id}",
    tag = "Tasks",
    summary = "タスク更新",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    request_body = UpdateTaskRequest,
    responses(
        (status = 200, description = "更新後のタスク", body = TaskDetailResponse),
        CrudErrors,
    )
)]
pub async fn update_task(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
    Valid(Json(payload)): Valid<Json<UpdateTaskRequest>>,
) -> Result<Json<TaskDetailResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    let task_id = task.id;
    let (updated, linked) = service::task_update::update_task(
        &state.db,
        tenant_id,
        project_id,
        task_id,
        auth.user_id,
        &payload,
    )
    .await?;
    if linked {
        crate::handlers::github::enqueue_issue_push(&state, task_id).await;
    }
    Ok(Json(
        build_task_detail_response(&state.db, project_id, updated, auth.user_id).await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}",
    tag = "Tasks",
    summary = "タスク削除（ソフト）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    responses(
        (status = 204, description = "削除しました"),
        CrudErrors,
    )
)]
pub async fn delete_task(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    service::tasks::delete_task(&state.db, tenant_id, task, auth.user_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/archive",
    tag = "Tasks",
    summary = "タスクをアーカイブ",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    responses(
        (status = 200, description = "アーカイブ後のタスク", body = TaskResponse),
        CrudErrors,
    )
)]
pub async fn archive_task(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<Json<TaskResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    let updated = service::tasks::set_archived(&state.db, task, auth.user_id, true).await?;
    Ok(Json(build_task_response(&state.db, updated).await?))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/unarchive",
    tag = "Tasks",
    summary = "タスクのアーカイブ解除",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    responses(
        (status = 200, description = "アーカイブ解除後のタスク", body = TaskResponse),
        CrudErrors,
    )
)]
pub async fn unarchive_task(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<Json<TaskResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    let updated = service::tasks::set_archived(&state.db, task, auth.user_id, false).await?;
    Ok(Json(build_task_response(&state.db, updated).await?))
}

// ─── Assignees ───────────────────────────────────────────────────────────

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{id}/assignees",
    tag = "Tasks",
    summary = "担当者一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    responses(
        (status = 200, description = "担当者一覧", body = [TaskAssigneeResponse]),
        CrudErrors,
    )
)]
pub async fn list_assignees(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<Json<Vec<TaskAssigneeResponse>>, AppError> {
    auth.require_scope(entity::scopes::Scope::ReadTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    let assignees = task_assignees::Entity::find()
        .filter(task_assignees::Column::TaskId.eq(task.id))
        .all(&state.db)
        .await?;
    Ok(Json(assignees.into_iter().map(Into::into).collect()))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/assignees",
    tag = "Tasks",
    summary = "担当者追加",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    request_body = AddAssigneeRequest,
    responses(
        (status = 201, description = "追加された担当者", body = TaskAssigneeResponse),
        CrudErrors,
    )
)]
pub async fn add_assignee(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
    Valid(Json(payload)): Valid<Json<AddAssigneeRequest>>,
) -> Result<(StatusCode, Json<TaskAssigneeResponse>), AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    require_project_access(&state.db, tenant_id, project_id, payload.user_id).await?;
    let role = payload.role.clone();
    let txn = state.db.begin().await?;
    // 「自分の分の完了」と重なっても判定がずれないよう、先にタスク行をロックする
    service::task_completion::lock_task(&txn, project_id, task.id).await?;
    let duplicate = task_assignees::Entity::find()
        .filter(task_assignees::Column::TaskId.eq(task.id))
        .filter(task_assignees::Column::UserId.eq(payload.user_id))
        .one(&txn)
        .await?;
    if duplicate.is_some() {
        return Err(AppError::Conflict);
    }
    let assignee = task_assignees::ActiveModel {
        id: Set(Uuid::new_v4()),
        task_id: Set(task.id),
        user_id: Set(payload.user_id),
        role: Set(role.clone()),
        assigned_at: Set(chrono::Utc::now().into()),
        completed_at: Set(None),
    }
    .insert(&txn)
    .await?;
    record_activity(
        &txn,
        task.id,
        Some(auth.user_id),
        "assignee_added",
        serde_json::json!({
            "user_id": payload.user_id,
            "role": role,
        }),
    )
    .await?;
    notify_assigned(
        &txn,
        project_id,
        task.id,
        payload.user_id,
        auth.user_id,
        &role,
    )
    .await?;
    txn.commit().await?;
    Ok((StatusCode::CREATED, Json(assignee.into())))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/{id}/assignees/{user_id}",
    tag = "Tasks",
    summary = "担当者ロール変更",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
        ("user_id" = Uuid, Path, description = "ユーザーID"),
    ),
    request_body = UpdateAssigneeRequest,
    responses(
        (status = 200, description = "更新後の担当者", body = TaskAssigneeResponse),
        CrudErrors,
    )
)]
pub async fn update_assignee(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id, user_id)): Path<(Uuid, Uuid, String, Uuid)>,
    Valid(Json(payload)): Valid<Json<UpdateAssigneeRequest>>,
) -> Result<Json<TaskAssigneeResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    let txn = state.db.begin().await?;
    service::task_completion::lock_task(&txn, project_id, task.id).await?;
    let assignee = task_assignees::Entity::find()
        .filter(task_assignees::Column::TaskId.eq(task.id))
        .filter(task_assignees::Column::UserId.eq(user_id))
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    let mut active: task_assignees::ActiveModel = assignee.into();
    active.role = Set(payload.role);
    let updated = active.update(&txn).await?;
    txn.commit().await?;
    Ok(Json(updated.into()))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}/assignees/{user_id}",
    tag = "Tasks",
    summary = "担当者削除",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
        ("user_id" = Uuid, Path, description = "ユーザーID"),
    ),
    responses(
        (status = 204, description = "削除しました"),
        CrudErrors,
    )
)]
pub async fn remove_assignee(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id, user_id)): Path<(Uuid, Uuid, String, Uuid)>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    let txn = state.db.begin().await?;
    // 完了処理と同じ順（タスク行 → 担当者行）でロックする
    service::task_completion::lock_task(&txn, project_id, task.id).await?;
    let assignee = task_assignees::Entity::find()
        .filter(task_assignees::Column::TaskId.eq(task.id))
        .filter(task_assignees::Column::UserId.eq(user_id))
        .lock(LockType::Update)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    task_assignees::Entity::delete_by_id(assignee.id)
        .exec(&txn)
        .await?;
    record_activity(
        &txn,
        task.id,
        Some(auth.user_id),
        "assignee_removed",
        serde_json::json!({ "user_id": user_id }),
    )
    .await?;
    txn.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/assignees/{user_id}/complete",
    tag = "Tasks",
    summary = "自分の担当分を完了にする",
    description = "`require_all_assignees_done` が on のタスクで、本人だけが自分の分を完了にできる。\
        最後の 1 人が完了にすると、タスクを既定の完了ステータスへ移す。off のタスクは 409 `completion-not-required`",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
        ("user_id" = Uuid, Path, description = "ユーザーID（本人のみ）"),
    ),
    responses(
        (status = 200, description = "更新後のタスク", body = TaskDetailResponse),
        CrudErrors,
    )
)]
pub async fn complete_assignee(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id, user_id)): Path<(Uuid, Uuid, String, Uuid)>,
) -> Result<Json<TaskDetailResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    if user_id != auth.user_id {
        return Err(AppError::Forbidden);
    }
    let txn = state.db.begin().await?;
    let outcome =
        service::task_completion::complete_assignee(&txn, project_id, task.id, user_id).await?;
    txn.commit().await?;
    if outcome.pending_push {
        crate::handlers::github::enqueue_issue_push(&state, task.id).await;
    }
    Ok(Json(
        build_task_detail_response(&state.db, project_id, outcome.task, auth.user_id).await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/assignees/{user_id}/reopen",
    tag = "Tasks",
    summary = "自分の担当分の完了を取り消す",
    description = "本人だけが取り消せる。タスクが完了済みの間は 409 `task-already-done`（先にステータスを戻す）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
        ("user_id" = Uuid, Path, description = "ユーザーID（本人のみ）"),
    ),
    responses(
        (status = 200, description = "更新後のタスク", body = TaskDetailResponse),
        CrudErrors,
    )
)]
pub async fn reopen_assignee(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id, user_id)): Path<(Uuid, Uuid, String, Uuid)>,
) -> Result<Json<TaskDetailResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    if user_id != auth.user_id {
        return Err(AppError::Forbidden);
    }
    let txn = state.db.begin().await?;
    let task =
        service::task_completion::reopen_assignee(&txn, project_id, task.id, user_id).await?;
    txn.commit().await?;
    Ok(Json(
        build_task_detail_response(&state.db, project_id, task, auth.user_id).await?,
    ))
}

// ─── Relations ───────────────────────────────────────────────────────────

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{id}/relations",
    tag = "Tasks",
    summary = "依存関係一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    responses(
        (status = 200, description = "依存関係", body = TaskRelationsResponse),
        CrudErrors,
    )
)]
pub async fn list_relations(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<Json<TaskRelationsResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::ReadTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;

    let parent = if let Some(parent_id) = task.parent_task_id {
        tasks::Entity::find_by_id(parent_id)
            .filter(tasks::Column::ProjectId.eq(project_id))
            .filter(tasks::Column::DeletedAt.is_null())
            .one(&state.db)
            .await?
    } else {
        None
    };

    let subtasks = tasks::Entity::find()
        .filter(tasks::Column::ParentTaskId.eq(task.id))
        .filter(tasks::Column::DeletedAt.is_null())
        .order_by_asc(tasks::Column::CreatedAt)
        .order_by_asc(tasks::Column::Id)
        .all(&state.db)
        .await?;

    let blocks_rels = task_relations::Entity::find()
        .filter(task_relations::Column::BlockerTaskId.eq(task.id))
        .all(&state.db)
        .await?;
    let blocked_ids: Vec<Uuid> = blocks_rels.iter().map(|r| r.blocked_task_id).collect();
    let blocked_models = if blocked_ids.is_empty() {
        vec![]
    } else {
        tasks::Entity::find()
            .filter(tasks::Column::Id.is_in(blocked_ids))
            .filter(tasks::Column::ProjectId.eq(project_id))
            .filter(tasks::Column::DeletedAt.is_null())
            .all(&state.db)
            .await?
    };
    let blocked_tasks: HashMap<Uuid, TaskResponse> =
        build_task_responses(&state.db, blocked_models)
            .await?
            .into_iter()
            .map(|t| (t.id, t))
            .collect();
    let mut blocks: Vec<RelationEntry> = blocks_rels
        .into_iter()
        .filter_map(|rel| {
            blocked_tasks
                .get(&rel.blocked_task_id)
                .map(|t| RelationEntry {
                    relation_id: rel.id,
                    task: t.clone(),
                })
        })
        .collect();

    let blocked_rels = task_relations::Entity::find()
        .filter(task_relations::Column::BlockedTaskId.eq(task.id))
        .all(&state.db)
        .await?;
    let blocker_ids: Vec<Uuid> = blocked_rels.iter().map(|r| r.blocker_task_id).collect();
    let blocker_models = if blocker_ids.is_empty() {
        vec![]
    } else {
        tasks::Entity::find()
            .filter(tasks::Column::Id.is_in(blocker_ids))
            .filter(tasks::Column::ProjectId.eq(project_id))
            .filter(tasks::Column::DeletedAt.is_null())
            .all(&state.db)
            .await?
    };
    let blocker_tasks: HashMap<Uuid, TaskResponse> =
        build_task_responses(&state.db, blocker_models)
            .await?
            .into_iter()
            .map(|t| (t.id, t))
            .collect();
    let mut blocked_by: Vec<RelationEntry> = blocked_rels
        .into_iter()
        .filter_map(|rel| {
            blocker_tasks
                .get(&rel.blocker_task_id)
                .map(|t| RelationEntry {
                    relation_id: rel.id,
                    task: t.clone(),
                })
        })
        .collect();

    // 一覧の行の blockers（seq_id 昇順）とホバーカードの並びを揃える
    for entries in [&mut blocks, &mut blocked_by] {
        entries.sort_by(|a, b| {
            a.task
                .seq_id
                .cmp(&b.task.seq_id)
                .then(a.relation_id.cmp(&b.relation_id))
        });
    }

    Ok(Json(TaskRelationsResponse {
        parent: match parent {
            Some(parent) => Some(build_task_response(&state.db, parent).await?),
            None => None,
        },
        subtasks: build_task_responses(&state.db, subtasks).await?,
        blocks,
        blocked_by,
    }))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/relations",
    tag = "Tasks",
    summary = "依存関係追加（循環検出あり）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    request_body = AddRelationRequest,
    responses(
        (status = 201, description = "追加された依存関係", body = TaskRelationResponse),
        CrudErrors,
    )
)]
pub async fn add_relation(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
    Json(payload): Json<AddRelationRequest>,
) -> Result<(StatusCode, Json<TaskRelationResponse>), AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    resolve_task(
        &state,
        tenant_id,
        project_id,
        &payload.target_task_id.to_string(),
    )
    .await?;

    let (blocker, blocked) = match payload.relation_type.as_str() {
        "blocks" => (task.id, payload.target_task_id),
        "blocked_by" => (payload.target_task_id, task.id),
        _ => return Err(AppError::BadRequest),
    };

    // SERIALIZABLE: prevent concurrent inverse relations from bypassing cycle detection
    // (READ COMMITTED allows both T1/T2 to pass would_create_cycle before either commits).
    let txn = state
        .db
        .begin_with_config(Some(IsolationLevel::Serializable), None)
        .await?;
    if would_create_cycle(&txn, project_id, blocker, blocked).await? {
        return Err(AppError::Conflict);
    }

    let rel = match (task_relations::ActiveModel {
        id: Set(Uuid::new_v4()),
        blocker_task_id: Set(blocker),
        blocked_task_id: Set(blocked),
        created_at: Set(chrono::Utc::now().into()),
    }
    .insert(&txn)
    .await)
    {
        Ok(rel) => rel,
        Err(e) if is_postgres_unique_violation(&e) => return Err(AppError::Conflict),
        Err(e) => return Err(e.into()),
    };
    let target_task = tasks::Entity::find_by_id(payload.target_task_id)
        .filter(tasks::Column::ProjectId.eq(project_id))
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    let relation_type = if payload.relation_type == "blocked_by" {
        "blocks"
    } else {
        payload.relation_type.as_str()
    };
    record_activity(
        &txn,
        task.id,
        Some(auth.user_id),
        "relation_added",
        serde_json::json!({
            "type": relation_type,
            "target_seq_id": target_task.seq_id,
        }),
    )
    .await?;
    txn.commit().await?;

    Ok((StatusCode::CREATED, Json(rel.into())))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}/relations/{relation_id}",
    tag = "Tasks",
    summary = "依存関係削除",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
        ("relation_id" = Uuid, Path, description = "依存関係ID"),
    ),
    responses(
        (status = 204, description = "削除しました"),
        CrudErrors,
    )
)]
pub async fn remove_relation(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id, relation_id)): Path<(Uuid, Uuid, String, Uuid)>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    let rel = task_relations::Entity::find_by_id(relation_id)
        .one(&state.db)
        .await?
        .ok_or(AppError::NotFound)?;
    if rel.blocker_task_id != task.id && rel.blocked_task_id != task.id {
        return Err(AppError::NotFound);
    }
    let other_task_id = if rel.blocker_task_id == task.id {
        rel.blocked_task_id
    } else {
        rel.blocker_task_id
    };
    let other_task = tasks::Entity::find_by_id(other_task_id)
        .filter(tasks::Column::ProjectId.eq(project_id))
        .one(&state.db)
        .await?
        .ok_or(AppError::NotFound)?;
    let relation_type = if rel.blocker_task_id == task.id {
        "blocks"
    } else {
        "blocked_by"
    };
    let txn = state.db.begin().await?;
    task_relations::Entity::delete_by_id(relation_id)
        .exec(&txn)
        .await?;
    record_activity(
        &txn,
        task.id,
        Some(auth.user_id),
        "relation_removed",
        serde_json::json!({
            "type": relation_type,
            "target_seq_id": other_task.seq_id,
        }),
    )
    .await?;
    txn.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
