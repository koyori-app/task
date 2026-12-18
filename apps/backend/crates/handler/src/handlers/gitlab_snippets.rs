//! GitLab の連携プロジェクトのコードの抜粋（`GET /v1/gitlab/snippet`）。

use axum::{
    extract::{Query, State},
    response::Response,
};

use super::github_snippets::{first_accessible, no_store, outcome_response};
use crate::AppState;
use crate::error::{AppError, ServerError};
use crate::extractors::AuthUser;
use crate::openapi::CrudErrors;
use payload::github::GithubSnippetResponse;
use payload::gitlab::GitlabSnippetQuery;
use service::gitlab::snippets::{find_integrations, parse_request, resolve_instance, snippet_for};

/// 本文に貼った GitLab のパーマリンクが指す行を、連携しているプロジェクトから返す。
// 見せる相手・PAT の拒否・`no-store` は `GET /v1/github/snippet` と同じ（理由はそちらのコメント）。
// `project_url` は許可の一覧のインスタンスで割り、当たらなければ外へ一切通信せず、未連携と区別せずに
// 404 にする（利用者が書いた URL を backend から叩かせない）。bot はインスタンスで共通なので、連携行の
// 無いプロジェクトは bot が読めても（公開でも）取りに行かない。行は連携行の `repo_id` で取る。
#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/snippet",
    tag = "GitLab",
    summary = "GitLab の連携プロジェクトのコードの抜粋",
    params(GitlabSnippetQuery),
    responses(
        (status = 200, description = "抜粋の行", body = GithubSnippetResponse),
        (status = 400, description = "クエリの形式が不正", body = ServerError),
        (status = 422, description = "行として表示できないファイル（バイナリ・大きすぎる）", body = ServerError),
        (status = 429, description = "取得回数の上限を超えた", body = ServerError),
        (status = 503, description = "GitLab から取得できない（レート制限・障害）。`Retry-After` の秒数の間は取りに行かない", body = ServerError),
        CrudErrors
    )
)]
pub async fn get_gitlab_snippet(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<GitlabSnippetQuery>,
) -> Response {
    no_store(snippet_response(&state, &auth, &query).await)
}

async fn snippet_response(
    state: &AppState,
    auth: &AuthUser,
    query: &GitlabSnippetQuery,
) -> Result<Response, AppError> {
    let gitlab = state.settings.require_gitlab()?;
    auth.require_session_or_device_token()?;
    let parsed = parse_request(query).ok_or(AppError::BadRequest)?;
    let (instance, request) = resolve_instance(gitlab, &parsed).ok_or(AppError::NotFound)?;

    let candidates = find_integrations(
        &state.db,
        auth.user_id,
        &instance.url,
        &request.owner,
        &request.repo,
    )
    .await?;
    let integration = first_accessible(state, auth, candidates, |row| row.project_id).await?;

    let outcome = snippet_for(
        &state.redis_client,
        gitlab,
        auth.user_id,
        &integration,
        &request,
    )
    .await
    .map_err(AppError::Internal)?;
    outcome_response(outcome, "gitlab-unavailable")
}
