//! タスクに結ばれた PR / コミット / ブランチ（docs/dev/features/tasks/github-tasks/index.md の「API」）。

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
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
use service::forge::{
    events::ForgeRepo,
    pull_requests::{HostUnavailable, PullRequestSnapshot},
    task_forge,
};

/// 選択トークン・認可トークンをリクエストヘッダーから読む（クエリに載せるとアクセスログに残る）。
pub(crate) fn token_from_headers<'a>(
    headers: &'a HeaderMap,
    name: &str,
) -> Result<&'a str, AppError> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .ok_or(AppError::BadRequest)
}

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
    // GitLab は MR を取った時の連携先と作者の ID を権限の判定まで引き継ぐ（途中で連携先が
    // 切り替わっても、取った MR と同じ連携先・同じ作者で判定する）
    let mut gitlab_author = None;
    let fetched = if repo.host == service::forge::integration::FORGEJO_HOST {
        fetch_forgejo_pull_request(&state, &repo, body.number).await
    } else if repo.host == service::forge::integration::GITLAB_HOST {
        match fetch_gitlab_merge_request(&state, project_id, &repo, body.number).await {
            Ok((snapshot, author)) => {
                gitlab_author = Some(author);
                Ok(snapshot)
            }
            Err(e) => Err(e),
        }
    } else {
        fetch_github_pull_request(&state, project_id, &repo, body.number).await
    };
    match fetched {
        // webhook と同じ共通処理を通し、PR 行と title / body / branch 由来のリンクを同じ世代に揃える
        Ok(snapshot) => {
            let (state, repo) = (&state, &repo);
            let applied = service::forge::pull_requests::apply_pull_request(
                &state.db,
                project_id,
                repo,
                body.number,
                snapshot.clone(),
                false,
                None,
                || async { Ok(snapshot) },
                |login| async move {
                    author_can_write(
                        state,
                        project_id,
                        repo,
                        body.number,
                        &login,
                        gitlab_author.as_ref(),
                    )
                    .await
                },
            )
            .await;
            match applied {
                Ok(_) => {}
                // 権限を一時的に聞けないときは、PR を取れなかったときと同じく手動リンクだけを作る
                Err(e) if e.is::<HostUnavailable>() => tracing::warn!(
                    error = %e,
                    %project_id,
                    number = body.number,
                    "check pull request author permission for manual link failed"
                ),
                Err(e) => return Err(e.into()),
            }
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

/// 手動リンクで GitLab の MR を取った時に、権限の判定まで引き継ぐ値。
/// 取った後に同じ instance の別プロジェクトへ連携が切り替わっても、取った MR の連携先と作者で判定する。
struct GitlabAuthor {
    repo_id: i64,
    author_id: i64,
}

/// PR の作者がリポジトリへ write 以上かをホストに聞く。
async fn author_can_write(
    state: &AppState,
    project_id: Uuid,
    repo: &ForgeRepo,
    number: i32,
    login: &str,
    gitlab_author: Option<&GitlabAuthor>,
) -> Result<bool, anyhow::Error> {
    if repo.host == service::forge::integration::FORGEJO_HOST {
        let client = forgejo_client(state, repo)?;
        return Ok(service::forgejo::repositories::author_can_write(&client, repo, login).await?);
    }
    if repo.host == service::forge::integration::GITLAB_HOST {
        let gitlab = state
            .settings
            .require_gitlab()
            .map_err(|e| anyhow::anyhow!("gitlab settings are required: {e}"))?;
        // GitLab の MR を取れたときだけ apply_pull_request に届き、そのときは必ず作者を持つ
        let author = gitlab_author
            .ok_or_else(|| anyhow::anyhow!("gitlab merge request author is required"))?;
        return service::gitlab::projects::merge_request_author_id_can_write(
            gitlab,
            &repo.host_url,
            author.repo_id,
            author.author_id,
            i64::from(number),
        )
        .await;
    }
    service::github::client::author_can_write(
        &state.db,
        &state.http_client,
        github_settings(state)?,
        project_id,
        repo,
        login,
    )
    .await
}

fn github_settings(
    state: &AppState,
) -> Result<&common::settings::GithubAppSettings, anyhow::Error> {
    state
        .settings
        .require_github_app()
        .map_err(|e| anyhow::anyhow!("github app settings are required: {e}"))
}

fn forgejo_client(
    state: &AppState,
    repo: &ForgeRepo,
) -> Result<service::forgejo::client::ForgejoClient, anyhow::Error> {
    let forgejo = state
        .settings
        .require_forgejo()
        .map_err(|e| anyhow::anyhow!("forgejo settings are required: {e}"))?;
    service::forgejo::client::bot_client(forgejo, &repo.host_url)
}

async fn fetch_github_pull_request(
    state: &AppState,
    project_id: Uuid,
    repo: &ForgeRepo,
    number: i32,
) -> Result<PullRequestSnapshot, anyhow::Error> {
    service::github::client::fetch_pull_request(
        &state.db,
        &state.http_client,
        github_settings(state)?,
        project_id,
        repo,
        number,
    )
    .await
}

async fn fetch_forgejo_pull_request(
    state: &AppState,
    repo: &ForgeRepo,
    number: i32,
) -> Result<PullRequestSnapshot, anyhow::Error> {
    let client = forgejo_client(state, repo)?;
    service::forgejo::commits::fetch_pull_request(&client, repo, number).await
}

/// GitLab の MR を bot で取る。API の応答は head のリポジトリの path を持たないので、
/// フォークの名前は配信で控えた値があれば引き継ぐ（引き継がないと、取り直しで消える）。
async fn fetch_gitlab_merge_request(
    state: &AppState,
    project_id: Uuid,
    repo: &ForgeRepo,
    number: i32,
) -> Result<(PullRequestSnapshot, GitlabAuthor), anyhow::Error> {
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
    let fork = service::forge::pull_requests::stored_head_repo(&state.db, project_id, repo, number)
        .await?;
    let author = GitlabAuthor {
        repo_id: integration.repo_id,
        author_id: merge_request.author.id,
    };
    let snapshot = service::gitlab::webhook_events::snapshot(
        merge_request,
        repo,
        integration.repo_id,
        fork,
    )
    .ok_or_else(|| anyhow::anyhow!("gitlab merge request {number} has an unreadable shape"))?;
    Ok((snapshot, author))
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
