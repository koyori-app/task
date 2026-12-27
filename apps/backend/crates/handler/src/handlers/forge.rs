//! タスクに結ばれた PR / コミット / ブランチ（docs/dev/features/tasks/github-tasks/index.md の「API」）。

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use axum_valid::Valid;
use uuid::Uuid;

use crate::AppState;
use crate::error::{AppError, ServerError};
use crate::extractors::{AuthUser, ReadCredentials};
use crate::handlers::tasks::resolve_task;
use crate::openapi::{CrudErrors, InvalidInputError};
use payload::forge::{
    LinkTaskPullRequestRequest, SetTaskPullRequestRoleRequest, TaskForgePullRequest,
    TaskForgeResponse,
};
use service::access::ReadKind;
use service::forge::task_forge;

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{id}/forge",
    tag = "Tasks",
    summary = "タスクに結ばれた PR・コミット・ブランチ",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    responses(
        (status = 200, description = "PR・コミット・ブランチ", body = TaskForgeResponse),
        CrudErrors,
    )
)]
pub async fn get_task_forge(
    State(state): State<AppState>,
    credentials: ReadCredentials,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<Json<TaskForgeResponse>, AppError> {
    let read = credentials
        .authorize_read(
            &state,
            tenant_id,
            project_id,
            entity::scopes::Scope::ReadTask,
            ReadKind::Standard,
        )
        .await?;
    // PR 行のプロジェクトはタスクのプロジェクトと限らない（KEY-N はテナント内で解決する）。
    // 所属者にはこのタスクに結ばれたものを返し、公開読み取りではこのプロジェクトのリポジトリのものに絞る
    let task = service::tasks::resolve_read_task(&state.db, &read, &id).await?;

    let can_read_review = if read.is_public() {
        read.can_read_reviews()
            && match &credentials {
                ReadCredentials::Authenticated(auth) => auth
                    .require_scope(entity::scopes::Scope::ReadReview)
                    .is_ok(),
                _ => true,
            }
    } else {
        match &credentials {
            ReadCredentials::Authenticated(auth) => auth
                .require_scope(entity::scopes::Scope::ReadReview)
                .is_ok(),
            _ => false,
        }
    };
    Ok(Json(
        task_forge::get(
            &state.db,
            &task,
            project_id,
            can_read_review,
            read.is_public(),
        )
        .await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/forge/issue/push",
    tag = "Tasks",
    summary = "取り込み元 Issue への反映をもう一度要求",
    description = "直らない失敗でやめた書き戻し（`issue.push_failed_at`）を、タスクを変えずにもう一度要求する。\
                   結果は `GET .../forge` の `issue` に出る",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    responses(
        (status = 202, description = "書き戻しを要求しました"),
        (status = 409, description = "反映待ち（issue-push-pending）、または反映に失敗していない（issue-push-not-failed）", body = ServerError),
        CrudErrors,
    )
)]
pub async fn retry_task_issue_push(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;

    service::forge::issue_source::request_push_retry(&state.db, task.id).await?;
    job::github_issue_sync::enqueue_push_best_effort(
        &state.github_issue_sync_storage,
        &state.settings,
        task.id,
    )
    .await;
    Ok(StatusCode::ACCEPTED)
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/forge/pull-requests",
    tag = "Tasks",
    summary = "PR を手動でタスクにリンク",
    description = "リポジトリはプロジェクトの現在の連携先（GitHub / Forgejo / GitLab）で決まる。連携が無ければ 409。\
                   ホストから PR を取れなくても `state = unknown` で作ってリンクする",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    request_body = LinkTaskPullRequestRequest,
    responses(
        (status = 201, description = "リンクした PR", body = TaskForgePullRequest),
        (status = 409, description = "プロジェクトがどのホストとも連携していない（github-integration-missing）", body = ServerError),
        CrudErrors,
        InvalidInputError,
    )
)]
pub async fn link_task_pull_request(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
    Valid(Json(body)): Valid<Json<LinkTaskPullRequestRequest>>,
) -> Result<(StatusCode, Json<TaskForgePullRequest>), AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;

    let repo = service::forge::repository::current(&state.db, project_id)
        .await?
        .ok_or_else(|| AppError::ConflictDetail("github-integration-missing".into()))?;

    // 取れなくても（App 未設定・404・通信断）リンクは作る。中身は次の webhook で埋まる
    let fetched = if repo.host == service::forge::integration::FORGEJO_HOST {
        match state.settings.require_forgejo() {
            Ok(forgejo) => match service::forgejo::client::bot_client(forgejo, &repo.host_url) {
                Ok(client) => {
                    service::forgejo::commits::fetch_pull_request(&client, &repo, body.number).await
                }
                Err(e) => Err(e),
            },
            Err(e) => Err(anyhow::anyhow!("forgejo settings are required: {e}")),
        }
    } else if repo.host == service::forge::integration::GITLAB_HOST {
        fetch_gitlab_merge_request(&state, project_id, &repo, body.number).await
    } else {
        match state.settings.require_github_app() {
            Ok(github) => {
                service::github::client::fetch_pull_request(
                    &state.db,
                    &state.http_client,
                    github,
                    project_id,
                    &repo,
                    body.number,
                )
                .await
            }
            Err(e) => Err(anyhow::anyhow!("github app settings are required: {e}")),
        }
    };
    match fetched {
        // webhook と同じ共通処理を通し、PR 行と title / body / branch 由来のリンクを同じ世代に揃える
        Ok(snapshot) => {
            service::forge::pull_requests::apply_pull_request(
                &state.db,
                project_id,
                &repo,
                body.number,
                snapshot.clone(),
                false,
                None,
                || async { Ok(snapshot) },
            )
            .await?;
        }
        Err(e) => tracing::warn!(
            error = %e,
            %project_id,
            number = body.number,
            "fetch pull request for manual link failed"
        ),
    }

    let html_url = if repo.host == service::forge::integration::GITLAB_HOST {
        service::gitlab::webhook_events::merge_request_url(&repo, body.number)
    } else {
        // Forgejo の PR の URL は `/pulls/{number}`
        let pull_path = if repo.host == service::forge::integration::FORGEJO_HOST {
            "pulls"
        } else {
            "pull"
        };
        format!(
            "{}/{}/{}/{pull_path}/{}",
            repo.host_url, repo.repo_owner, repo.repo_name, body.number
        )
    };
    let pull_request_id = service::forge::pull_requests::link_manually(
        &state.db,
        project_id,
        &repo,
        body.number,
        &html_url,
        task.id,
        body.closes,
        auth.user_id,
    )
    .await?;
    let pull_request = task_forge::pull_requests(
        &state.db,
        &task,
        auth.require_scope(entity::scopes::Scope::ReadReview)
            .is_ok(),
        Some(pull_request_id),
    )
    .await?
    .pop()
    .ok_or_else(|| anyhow::anyhow!("linked pull request {pull_request_id} is missing"))?;
    Ok((StatusCode::CREATED, Json(pull_request)))
}

/// GitLab の MR を bot で取る。API の応答は head のリポジトリの path を持たないので、
/// 配信で控えた値があれば引き継ぐ（引き継がないと、取り直しで消える）。
async fn fetch_gitlab_merge_request(
    state: &AppState,
    project_id: Uuid,
    repo: &service::forge::events::ForgeRepo,
    number: i32,
) -> Result<service::forge::pull_requests::PullRequestSnapshot, anyhow::Error> {
    let gitlab = state
        .settings
        .require_gitlab()
        .map_err(|e| anyhow::anyhow!("gitlab settings are required: {e}"))?;
    let integration = service::forge::integration::find_gitlab_for_project(&state.db, project_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("project {project_id} has no gitlab integration"))?;
    let client = service::gitlab::client::bot_client(gitlab, &repo.host_url)?;
    let merge_request = client
        .merge_request(
            &service::gitlab::client::ProjectRef::Id(integration.repo_id),
            i64::from(number),
        )
        .await?;
    let head_repo =
        service::forge::pull_requests::stored_head_repo(&state.db, project_id, repo, number)
            .await?;
    service::gitlab::webhook_events::snapshot(merge_request, head_repo)
        .ok_or_else(|| anyhow::anyhow!("gitlab merge request {number} has an unreadable shape"))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}/forge/pull-requests/{pull_request_id}",
    tag = "Tasks",
    summary = "PR のリンクを外す",
    description = "その PR とタスクのリンクを参照元によらずすべて外す。PR 自体は残る。\
                   タイトル・本文に KEY-N が残っていれば、次の PR イベントで自動リンクが戻る",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
        ("pull_request_id" = Uuid, Path, description = "PR の ID"),
    ),
    responses(
        (status = 204, description = "外した"),
        CrudErrors,
    )
)]
pub async fn unlink_task_pull_request(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id, pull_request_id)): Path<(Uuid, Uuid, String, Uuid)>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;

    if !service::forge::pull_requests::unlink(
        &state.db,
        project_id,
        task.id,
        pull_request_id,
        auth.user_id,
    )
    .await?
    {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/{id}/forge/pull-requests/{pull_request_id}/role",
    tag = "Tasks",
    summary = "PR の役割（実装 / 言及）を手で決める",
    description = "題やリンクから決まる役割を上書きする。上書きは PR イベントでは戻らず、\
                   リンクを外すと一緒に消える。マージ時の自動完了（`closes`）は変えない。\
                   その PR がこのタスクにリンクされていなければ 404",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
        ("pull_request_id" = Uuid, Path, description = "PR の ID"),
    ),
    request_body = SetTaskPullRequestRoleRequest,
    responses(
        (status = 200, description = "役割を変えた PR", body = TaskForgePullRequest),
        CrudErrors,
    )
)]
pub async fn set_task_pull_request_role(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id, pull_request_id)): Path<(Uuid, Uuid, String, Uuid)>,
    Json(body): Json<SetTaskPullRequestRoleRequest>,
) -> Result<Json<TaskForgePullRequest>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;

    let role = body.role;
    if !service::forge::pull_requests::set_role(
        &state.db,
        task.id,
        pull_request_id,
        role,
        auth.user_id,
    )
    .await?
    {
        return Err(AppError::NotFound);
    }
    // 直後に外されていれば行が無い。そのときは外した側が勝ったので 404
    let pull_request = task_forge::pull_requests(
        &state.db,
        &task,
        auth.require_scope(entity::scopes::Scope::ReadReview)
            .is_ok(),
        Some(pull_request_id),
    )
    .await?
    .pop()
    .ok_or(AppError::NotFound)?;
    Ok(Json(pull_request))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}/forge/branches/{link_id}",
    tag = "Tasks",
    summary = "ブランチのリンクを外す",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
        ("link_id" = Uuid, Path, description = "ブランチのリンクID"),
    ),
    responses(
        (status = 204, description = "外しました"),
        CrudErrors,
    )
)]
pub async fn delete_task_forge_branch(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id, link_id)): Path<(Uuid, Uuid, String, Uuid)>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    // 他タスクの link_id は存在を明かさず 404
    if !task_forge::delete_branch_link(&state.db, task.id, link_id).await? {
        return Err(AppError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}
