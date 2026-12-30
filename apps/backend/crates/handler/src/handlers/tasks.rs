use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use axum_valid::Valid;
use uuid::Uuid;

use crate::AppState;
use crate::error::{AppError, ServerError};
use crate::extractors::{AuthUser, McpAudience, ReadCredentials};
use crate::openapi::{BadInputErrors, CrudErrors, InvalidInputError};
use entity::tasks;
use payload::task_query::*;
use payload::tasks::*;
use service::access::ReadKind;
use service::task_responses::{
    build_task_detail_response, build_task_detail_responses, build_task_response,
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
    credentials: ReadCredentials,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Query(q): Query<ListTasksQuery>,
) -> Result<Response, AppError> {
    let read = credentials
        .authorize_read(
            &state,
            tenant_id,
            project_id,
            entity::scopes::Scope::ReadTask,
            ReadKind::Standard,
        )
        .await?;

    match service::task_list::list_tasks(&state.db, project_id, &read, q).await? {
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
        (status = 409, description = "完了済みのスプリントを指定した、または担当者が全員完了していないのに完了のステータスを指定した", body = ServerError),
        CrudErrors,
        BadInputErrors,
    )
)]
pub async fn create_task(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    mcp: Option<Extension<McpAudience>>,
    Valid(Json(payload)): Valid<Json<CreateTaskRequest>>,
) -> Result<(StatusCode, Json<TaskDetailResponse>), AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;

    let ctx = service::tasks::CreateTaskContext {
        tenant_id,
        project_id,
        actor_id: auth.user_id,
        created_via: auth.task_created_via(mcp.is_some()),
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
        BadInputErrors,
    )
)]
pub async fn bulk_create_tasks(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    mcp: Option<Extension<McpAudience>>,
    Valid(Json(payload)): Valid<Json<BulkCreateTasksRequest>>,
) -> Result<(StatusCode, Json<BulkCreateTasksResponse>), AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;

    let ctx = service::tasks::CreateTaskContext {
        tenant_id,
        project_id,
        actor_id: auth.user_id,
        created_via: auth.task_created_via(mcp.is_some()),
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
    credentials: ReadCredentials,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<Json<TaskDetailResponse>, AppError> {
    let read = credentials
        .authorize_read(
            &state,
            tenant_id,
            project_id,
            entity::scopes::Scope::ReadTask,
            ReadKind::Standard,
        )
        .await?;
    let task = service::tasks::resolve_read_task(&state.db, &read, &id).await?;
    let mut response = service::task_responses::build_task_detail_response_read(
        &state.db,
        project_id,
        task.clone(),
        &read,
    )
    .await?;
    if let Some(user_id) = read.user_id() {
        response.can_manage_visibility = Some(
            service::tasks::can_manage_task_visibility(
                &state.db, tenant_id, project_id, &task, user_id,
            )
            .await?,
        );
    }
    Ok(Json(response))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/{id}/visibility",
    tag = "Tasks",
    summary = "タスクの表示制限を切り替える",
    description = "タスクの作成者かプロジェクトの Admin 以上が切り替えられる。メンバーのみにすると、公開読み取りのゲストには 404 になる。",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    request_body = Visibility,
    responses(
        (status = 200, description = "更新後の表示制限", body = Visibility),
        CrudErrors,
    )
)]
pub async fn set_task_visibility(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: axum::http::HeaderMap,
    client_ip: crate::client_ip::ClientIp,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
    Json(payload): Json<Visibility>,
) -> Result<Json<Visibility>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    Ok(Json(
        service::public_access::set_visibility(
            &state.db,
            auth.access_subject(),
            tenant_id,
            project_id,
            task.id,
            None,
            payload,
            crate::handlers::admin_audit::audit_origin(&headers, &client_ip),
        )
        .await?,
    ))
}

/// 表示用 ID（テナントの `display_id`・プロジェクトのキー）と、タスクの ID から一度でタスクを引く。
///
/// テナント一覧・プロジェクト一覧・タスク取得の三本を直列に撃つ代わりの口。見えるかは三本と同じに
/// なるよう、プロジェクトは一覧と同じ [`service::access::listable_projects`] から引き、所属の判定は
/// タスク取得と同じ `ensure_tenant_access` と `resolve_task` に任せる。
#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/by-display-id/{display_id}/projects/by-key/{project_key}/tasks/{id}",
    tag = "Tasks",
    summary = "表示用 ID でタスク取得",
    description = "テナントの表示用 ID・プロジェクトのキー・タスクの ID（UUID または ENG-42 形式）から、一度でタスクを返す。\
入れない・見えない・存在しないは、どれも 404 で返し、表示用 ID が存在するかを漏らさない。\
プロジェクト一覧に出ないプロジェクト（個人プロジェクト）は対象外で 404。\
scope はテナント一覧・プロジェクト一覧・タスク取得と同じく `read:tenant`・`read:project`・`read:task` を求める。",
    params(
        ("display_id" = String, Path, description = "テナントの表示用 ID"),
        ("project_key" = String, Path, description = "プロジェクトのキー"),
        ("id" = String, Path, description = "タスクID（UUID または ENG-42 形式）"),
    ),
    responses(
        (status = 200, description = "タスクと、解決したテナントの ID", body = TaskByDisplayIdsResponse),
        CrudErrors,
    )
)]
pub async fn get_task_by_display_ids(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((display_id, project_key, id)): Path<(String, String, String)>,
) -> Result<Json<TaskByDisplayIdsResponse>, AppError> {
    // 三本（テナント一覧・プロジェクト一覧・タスク取得）が求める scope をすべて求める。
    // scope は表示用 ID を引く前に見るので、403 から存在は分からない
    auth.require_scope(entity::scopes::Scope::ReadTenant)?;
    auth.require_scope(entity::scopes::Scope::ReadProject)?;
    auth.require_scope(entity::scopes::Scope::ReadTask)?;
    let (tenant_id, project_id, task) =
        find_task_by_display_ids(&state, &auth, &display_id, &project_key, &id)
            .await
            .map_err(hide_existence)?;
    let mut detail =
        build_task_detail_response(&state.db, project_id, task.clone(), auth.user_id).await?;
    detail.can_manage_visibility = Some(
        service::tasks::can_manage_task_visibility(
            &state.db,
            tenant_id,
            project_id,
            &task,
            auth.user_id,
        )
        .await?,
    );
    Ok(Json(TaskByDisplayIdsResponse {
        tenant_id,
        task: detail,
    }))
}

/// 入れない（403）も 404 に揃え、表示用 ID が存在するかを漏らさない。
fn hide_existence(error: AppError) -> AppError {
    match error {
        AppError::Forbidden | AppError::ForbiddenDetail(_) => AppError::NotFound,
        other => other,
    }
}

async fn find_task_by_display_ids(
    state: &AppState,
    auth: &AuthUser,
    display_id: &str,
    project_key: &str,
    id: &str,
) -> Result<(Uuid, Uuid, tasks::Model), AppError> {
    let (tenant_id, project_id) =
        service::tasks::find_project_by_display_ids(&state.db, display_id, project_key).await?;
    // タスク取得（`get_task`）と同じ判定を、同じ引数で
    auth.ensure_tenant_access(state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(state, tenant_id, project_id, id).await?;
    Ok((tenant_id, project_id, task))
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
        (status = 409, description = "完了済みのスプリントを指定した、親が自分自身か子孫になる、担当者が全員完了していないのに完了のステータスへ移そうとした、または親の変更がほかの更新と重なり、やり直しても確定できなかった", body = ServerError),
        CrudErrors,
        BadInputErrors,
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
        job::github_issue_sync::enqueue_push_best_effort(
            &state.github_issue_sync_storage,
            &state.settings,
            task_id,
        )
        .await;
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
    credentials: ReadCredentials,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<Json<Vec<TaskAssigneeResponse>>, AppError> {
    let read = credentials
        .authorize_read(
            &state,
            tenant_id,
            project_id,
            entity::scopes::Scope::ReadTask,
            ReadKind::Standard,
        )
        .await?;
    let task = service::tasks::resolve_read_task(&state.db, &read, &id).await?;
    let assignees = service::task_assignees::list(&state.db, task.id).await?;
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
        (status = 409, description = "すでに担当者として登録済み", body = ServerError),
        CrudErrors,
        InvalidInputError,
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
    let assignee = service::task_assignees::add(
        &state.db,
        tenant_id,
        project_id,
        task.id,
        auth.user_id,
        &payload,
    )
    .await?;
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
        InvalidInputError,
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
    let updated =
        service::task_assignees::update_role(&state.db, project_id, task.id, user_id, payload.role)
            .await?;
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
    service::task_assignees::remove(&state.db, project_id, task.id, user_id, auth.user_id).await?;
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
        (status = 409, description = "`require_all_assignees_done` が off（`completion-not-required`）、または最後の 1 人の完了でタスクを移す既定の完了ステータスが無いか完了の区分でない", body = ServerError),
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
    let outcome =
        service::task_assignees::complete(&state.db, project_id, task.id, user_id).await?;
    if outcome.pending_push {
        job::github_issue_sync::enqueue_push_best_effort(
            &state.github_issue_sync_storage,
            &state.settings,
            task.id,
        )
        .await;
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
        (status = 409, description = "`require_all_assignees_done` が off（`completion-not-required`）、またはタスクが完了済み（`task-already-done`）", body = ServerError),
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
    let task = service::task_assignees::reopen(&state.db, project_id, task.id, user_id).await?;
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
    credentials: ReadCredentials,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<Json<TaskRelationsResponse>, AppError> {
    let read = credentials
        .authorize_read(
            &state,
            tenant_id,
            project_id,
            entity::scopes::Scope::ReadTask,
            ReadKind::Standard,
        )
        .await?;
    let task = service::tasks::resolve_read_task(&state.db, &read, &id).await?;
    Ok(Json(
        service::task_relations::list(&state.db, project_id, &task, &read).await?,
    ))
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
        (status = 409, description = "依存関係が循環する、すでに登録済み、またはほかの更新と重なり、やり直しても確定できなかった", body = ServerError),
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
    let rel = service::task_relations::add(
        &state.db,
        tenant_id,
        project_id,
        &task,
        auth.user_id,
        &payload,
    )
    .await?;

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
    service::task_relations::remove(&state.db, project_id, &task, relation_id, auth.user_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
