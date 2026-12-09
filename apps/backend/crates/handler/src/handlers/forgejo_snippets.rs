//! Forgejo の連携リポジトリのコードの抜粋（`GET /v1/forgejo/snippet`）。

use axum::{
    extract::{Query, State},
    response::Response,
};

use super::github_snippets::{first_accessible, no_store, outcome_response};
use crate::AppState;
use crate::error::{AppError, ServerError};
use crate::extractors::AuthUser;
use crate::openapi::CrudErrors;
use payload::forgejo::ForgejoSnippetQuery;
use payload::github::GithubSnippetResponse;
use service::forgejo::snippets::{find_integrations, parse_request, snippet_for};

/// 本文に貼った Forgejo のパーマリンクが指す行を、連携リポジトリから返す。
// 見せる相手・PAT の拒否・`no-store` は `GET /v1/github/snippet` と同じ（理由はそちらのコメント）。
// `host_url` は許可の一覧と照合し、一覧に無ければ外へ一切通信せず、未連携と区別せずに 404 にする
// （利用者が書いた URL を backend から叩かせない）。行は Bot のトークンで取る。
#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/snippet",
    tag = "Forgejo",
    summary = "Forgejo の連携リポジトリのコードの抜粋",
    params(ForgejoSnippetQuery),
    responses(
        (status = 200, description = "抜粋の行", body = GithubSnippetResponse),
        (status = 400, description = "クエリの形式が不正", body = ServerError),
        (status = 422, description = "行として表示できないファイル（バイナリ・大きすぎる）", body = ServerError),
        (status = 429, description = "取得回数の上限を超えた", body = ServerError),
        (status = 503, description = "Forgejo から取得できない（レート制限・障害）。`Retry-After` の秒数の間は取りに行かない", body = ServerError),
        CrudErrors
    )
)]
pub async fn get_forgejo_snippet(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<ForgejoSnippetQuery>,
) -> Response {
    no_store(snippet_response(&state, &auth, &query).await)
}

async fn snippet_response(
    state: &AppState,
    auth: &AuthUser,
    query: &ForgejoSnippetQuery,
) -> Result<Response, AppError> {
    let forgejo = state.settings.require_forgejo()?;
    auth.require_session_or_device_token()?;
    let request = parse_request(query).ok_or(AppError::BadRequest)?;
    let instance = forgejo
        .instance(&query.host_url)
        .ok_or(AppError::NotFound)?;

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
        forgejo,
        auth.user_id,
        &integration,
        &request,
    )
    .await
    .map_err(AppError::Internal)?;
    outcome_response(outcome, "forgejo-unavailable")
}
