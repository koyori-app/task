use std::{cmp::Reverse, collections::HashMap};

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use axum_valid::Valid;
use serde::Deserialize;
use utoipa::IntoParams;
use uuid::Uuid;
use validator::Validate;

use crate::AppState;
use crate::error::{AppError, ServerError};
use crate::extractors::{AuthUser, ReadCredentials};
use crate::openapi::{CrudErrors, InvalidInputError};
use entity::review_findings::{FindingSeverity, FindingState};
use entity::scopes::Scope;
use payload::reviews::*;
use service::access::{ProjectRead, ReadKind};

#[derive(Debug, Deserialize, Validate, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PrQuery {
    /// 対象 PR 番号（1 以上）
    #[validate(range(min = 1))]
    pub pr: i32,
    /// 見るリポジトリ（`owner/name`）。既定は現在の連携先
    ///
    /// 連携を差し替える前のラウンドや、連携を張る前に溜めたラウンド（空文字で指定）を
    /// 読むために使う。無いと「履歴として残る」と言いながら読む手段が無い（仕様 §5）。
    pub repo: Option<String>,
    /// 見るホスト（`github` / `forgejo` / `gitlab`）。`repo` と一緒に使う。省略すると現在の連携先、
    /// 無ければ過去のラウンドから 1 つに決まるホスト（複数なら 409）
    pub host: Option<String>,
    /// 見るホストの URL（`https://github.com` など）。`repo` と一緒に使う
    pub host_url: Option<String>,
}

/// ラウンド一覧の取得範囲（`PrQuery` に `cursor` を足したもの）。
#[derive(Debug, Deserialize, Validate, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListReviewsQuery {
    /// 対象 PR 番号（1 以上）
    #[validate(range(min = 1))]
    pub pr: i32,
    /// 見るリポジトリ（`owner/name`）。既定は現在の連携先
    ///
    /// 連携を差し替える前のラウンドや、連携を張る前に溜めたラウンド（空文字で指定）を
    /// 読むために使う。無いと「履歴として残る」と言いながら読む手段が無い（仕様 §5）。
    pub repo: Option<String>,
    /// 見るホスト（`github` / `forgejo` / `gitlab`）。`repo` と一緒に使う。省略すると現在の連携先、
    /// 無ければ過去のラウンドから 1 つに決まるホスト（複数なら 409）
    pub host: Option<String>,
    /// 見るホストの URL（`https://github.com` など）。`repo` と一緒に使う
    pub host_url: Option<String>,
    /// 前のページの `X-Next-Cursor`。先頭ページでは付けない。
    pub cursor: Option<String>,
}

#[derive(Debug, Deserialize, Validate, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct FindingListQuery {
    /// 対象 PR 番号（1 以上）
    #[validate(range(min = 1))]
    pub pr: i32,
    /// 見るリポジトリ（`owner/name`）。既定は現在の連携先（`PrQuery::repo` と同じ）
    pub repo: Option<String>,
    /// 見るホスト（`PrQuery::host` と同じ）
    pub host: Option<String>,
    /// 見るホストの URL（`PrQuery::host_url` と同じ）
    pub host_url: Option<String>,
    /// 状態での絞り込み（カンマ区切り。例: `open,fixed`）
    pub state: Option<String>,
    /// 重大度での絞り込み（カンマ区切り。例: `high,medium`）
    pub severity: Option<String>,
}

/// カンマ区切りのクエリを列挙値へ。未知の値が混ざっていたら 400 にする
/// （綴り違いを黙って無視すると、絞り込みが効いていないことに気づけない）。
///
/// 400 には対象のパラメーター名と受け取った値を入れる。素の `bad request` だけでは、
/// CLI から使うレビュワー（AI を含む）がどの値の綴り違いなのかを判断できない。
fn parse_csv<T: std::str::FromStr>(
    param: &str,
    raw: Option<&str>,
) -> Result<Option<Vec<T>>, AppError> {
    let Some(raw) = raw else { return Ok(None) };
    let mut values = Vec::new();
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        values.push(part.parse::<T>().map_err(|_| {
            AppError::BadRequestDetail(format!(
                "{param} に未知の値があります（受け取った値: {part}）"
            ))
        })?);
    }
    Ok((!values.is_empty()).then_some(values))
}

/// テナント配下のプロジェクトであることを確かめたうえで、レビューを読む権限を見る。
/// 公開で読むときは `public_reviews` が有効であることを確かめる。
async fn ensure_read_access(
    state: &AppState,
    credentials: &ReadCredentials,
    tenant_id: Uuid,
    project_id: Uuid,
) -> Result<ProjectRead, AppError> {
    credentials
        .authorize_read(
            state,
            tenant_id,
            project_id,
            Scope::ReadReview,
            ReadKind::Reviews,
        )
        .await
}

fn can_write_review(credentials: &ReadCredentials, read: &ProjectRead) -> bool {
    match credentials {
        ReadCredentials::Authenticated(auth) if read.user_id().is_some() => {
            auth.require_scope(Scope::WriteReview).is_ok()
        }
        _ => false,
    }
}

async fn ensure_write_access(
    state: &AppState,
    auth: &AuthUser,
    tenant_id: Uuid,
    project_id: Uuid,
) -> Result<(), AppError> {
    auth.require_scope(Scope::WriteReview)?;
    auth.ensure_tenant_access(state, tenant_id, Some(project_id))
        .await
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/",
    operation_id = "create_review",
    tag = "Reviews",
    summary = "レビューラウンドを起票（指摘の一括作成）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body = CreateReviewRequest,
    responses(
        (status = 201, description = "作成されたラウンドと指摘", body = ReviewDetailResponse),
        (status = 409, description = "同時起票でラウンド番号が衝突しました", body = ServerError),
        CrudErrors,
        InvalidInputError,
    )
)]
pub async fn create_review(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<CreateReviewRequest>>,
) -> Result<(StatusCode, Json<ReviewDetailResponse>), AppError> {
    ensure_write_access(&state, &auth, tenant_id, project_id).await?;

    let created =
        service::review_rounds::create_round(&state.db, project_id, auth.user_id, payload).await?;

    // 要約コメントの反映は非同期。投稿に失敗しても起票は巻き戻さない（仕様 §7）
    job::review_summary::enqueue_best_effort_with_peers(
        &state.review_summary_storage,
        &state.redis_client,
        &state.db,
        project_id,
        // 鍵の単位はラウンドが見たリポジトリ（連携を差し替えても混ざらない）。
        // ジョブも同じ値を持って走り、実行時に連携が差し替わっていたら降りる
        &created.repo.host,
        &created.repo.host_url,
        &created.repo.owner,
        &created.repo.name,
        created.pr_number,
    )
    .await;

    let detail =
        service::review_rounds::created_round_detail(&state.db, tenant_id, auth.user_id, created)
            .await?;

    Ok((StatusCode::CREATED, Json(detail)))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/carry-over",
    operation_id = "carry_over_review",
    tag = "Reviews",
    summary = "別の PR の未解決の指摘を引き継ぐ",
    description = "出し直した PR へ、元の PR の未解決（open / fixing / help_wanted / fixed）の指摘を写す。元の PR の記録は変えない。未解決の指摘を持つ元ラウンド 1 本につき、写しのラウンドを 1 本作る（作成者と head は元のまま。引き継いだ人は権限を得ない）。写しのラウンドはレビューに数えない。引き継ぎ済みの指摘は飛ばす。",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body = CarryOverReviewRequest,
    responses(
        (status = 201, description = "作った写しのラウンドと指摘", body = CarryOverReviewResponse),
        (status = 400, description = "引き継ぎ元と先が同じ PR、または入力の形式違い", body = ServerError),
        (status = 409, description = "元の PR にラウンドが無い、または引き継げる指摘が無い", body = ServerError),
        CrudErrors,
    )
)]
pub async fn carry_over_review(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<CarryOverReviewRequest>>,
) -> Result<(StatusCode, Json<CarryOverReviewResponse>), AppError> {
    ensure_write_access(&state, &auth, tenant_id, project_id).await?;

    let from_repo = service::review_rounds::resolve_repo_scope(
        &state.db,
        project_id,
        payload.from_pr_number,
        payload.from_repo.as_deref(),
        payload.from_host.as_deref(),
        payload.from_host_url.as_deref(),
    )
    .await?;

    let (to_repo, carried) = service::review_rounds::carry_over_rounds(
        &state.db,
        project_id,
        auth.user_id,
        &from_repo,
        payload.from_pr_number,
        payload.to_pr_number,
    )
    .await?;

    // 要約コメントの反映は非同期。投稿に失敗しても引き継ぎは巻き戻さない
    job::review_summary::enqueue_best_effort_with_peers(
        &state.review_summary_storage,
        &state.redis_client,
        &state.db,
        project_id,
        &to_repo.host,
        &to_repo.host_url,
        &to_repo.owner,
        &to_repo.name,
        payload.to_pr_number,
    )
    .await;

    let rounds =
        service::review_rounds::carried_rounds_detail(&state.db, tenant_id, auth.user_id, carried)
            .await?;

    Ok((
        StatusCode::CREATED,
        Json(CarryOverReviewResponse { rounds }),
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    operation_id = "list_reviews",
    tag = "Reviews",
    summary = "PR のレビューラウンド一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ListReviewsQuery,
    ),
    responses(
        (
            status = 200,
            description = "ラウンド一覧（新しい順）。続きがあれば X-Next-Cursor",
            body = [ReviewResponse],
            headers(("X-Next-Cursor" = String, description = "次のページの `cursor`。最後のページでは付かない"))
        ),
        (status = 400, description = "クエリが不正です（pr が 1 未満、repo が owner/name の形でない、repo 無しで host / host_url を指定したなど）", body = ServerError),
        (status = 409, description = "repo に合うホストが複数あり決められない（`ambiguous-pull-request-host`）", body = ServerError),
        CrudErrors,
    )
)]
pub async fn list_reviews(
    State(state): State<AppState>,
    credentials: ReadCredentials,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Valid(Query(query)): Valid<Query<ListReviewsQuery>>,
) -> Result<Response, AppError> {
    ensure_read_access(&state, &credentials, tenant_id, project_id).await?;

    // 一覧が見るのは既定で現在の連携先のラウンドだけ。連携を差し替えた後に旧リポジトリの
    // 同番 PR のラウンドが混ざらないようにする（仕様 §3。`repo` で明示もできる）
    let repo = service::review_rounds::resolve_repo_scope(
        &state.db,
        project_id,
        query.pr,
        query.repo.as_deref(),
        query.host.as_deref(),
        query.host_url.as_deref(),
    )
    .await?;
    let (rounds, next_cursor) = service::review_rounds::list_rounds(
        &state.db,
        tenant_id,
        project_id,
        &repo,
        query.pr,
        query.cursor.as_deref(),
    )
    .await?;
    let mut response = Json(rounds).into_response();
    if let Some(cursor) = next_cursor {
        response.headers_mut().insert(
            "x-next-cursor",
            cursor
                .parse()
                .map_err(|_| AppError::Internal(anyhow::anyhow!("invalid cursor")))?,
        );
    }
    Ok(response)
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/summary",
    operation_id = "get_review_summary",
    tag = "Reviews",
    summary = "PR 単位の集計（マージ可否）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        PrQuery,
    ),
    responses(
        (status = 200, description = "重大度 × 状態の件数とマージ可否", body = ReviewSummaryResponse),
        (status = 400, description = "クエリが不正です（pr が 1 未満、repo が owner/name の形でない、repo 無しで host / host_url を指定したなど）", body = ServerError),
        (status = 409, description = "repo に合うホストが複数あり決められない（`ambiguous-pull-request-host`）", body = ServerError),
        CrudErrors,
    )
)]
pub async fn get_review_summary(
    State(state): State<AppState>,
    credentials: ReadCredentials,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Valid(Query(query)): Valid<Query<PrQuery>>,
) -> Result<Json<ReviewSummaryResponse>, AppError> {
    ensure_read_access(&state, &credentials, tenant_id, project_id).await?;

    let repo = service::review_rounds::resolve_repo_scope(
        &state.db,
        project_id,
        query.pr,
        query.repo.as_deref(),
        query.host.as_deref(),
        query.host_url.as_deref(),
    )
    .await?;
    let counts =
        service::reviews::severity_state_counts(&state.db, project_id, &repo, query.pr).await?;
    let blocking = service::reviews::blocking_count(&counts);
    let rounds = service::reviews::round_count(&state.db, project_id, &repo, query.pr).await?;
    let latest_head_sha =
        service::reviews::latest_head_sha(&state.db, project_id, &repo, query.pr).await?;
    let owner_override_rejections =
        service::reviews::owner_override_rejection_count(&state.db, project_id, &repo, query.pr)
            .await?;
    let (cached_pr_head_sha, pr_head_checked_at) =
        service::reviews::cached_pr_head(&state.db, project_id, &repo, query.pr).await?;
    let gate = service::reviews::review_gate(
        repo.is_linked(),
        rounds,
        blocking,
        cached_pr_head_sha.as_deref(),
        latest_head_sha.as_deref(),
    );

    Ok(Json(ReviewSummaryResponse {
        pr_number: query.pr,
        rounds,
        counts: counts
            .into_iter()
            .map(|(severity, state, count)| SeverityStateCount {
                severity: severity.into(),
                state: state.into(),
                count,
            })
            .collect(),
        blocking,
        latest_head_sha,
        cached_pr_head_sha,
        pr_head_checked_at,
        owner_override_rejections,
        repository: repo
            .is_linked()
            .then(|| format!("{}/{}", repo.owner, repo.name)),
        // レビューが 1 件も無い PR を「可」にしない。件数だけで見ると未レビューの PR が
        // 0 件として通り、マージ前ゲートとして最も危ない誤りになる（仕様 §5）
        mergeable: rounds > 0 && blocking == 0,
        gate: gate.into(),
    }))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/pull-requests",
    operation_id = "list_reviewed_pull_requests",
    tag = "Reviews",
    summary = "レビューのある PR の一覧（集計つき）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    responses(
        (status = 200, description = "PR 一覧（最後にレビューされた順）", body = [ReviewedPullRequest]),
        CrudErrors,
    )
)]
pub async fn list_reviewed_pull_requests(
    State(state): State<AppState>,
    credentials: ReadCredentials,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Vec<ReviewedPullRequest>>, AppError> {
    ensure_read_access(&state, &credentials, tenant_id, project_id).await?;
    Ok(Json(
        service::reviews::reviewed_pull_requests(
            &state.db,
            &service::reviews::current_repo(&state.db, project_id).await?,
            project_id,
        )
        .await?,
    ))
}

#[utoipa::path(
    get,
    path = "/me/reviews/pull-requests",
    operation_id = "list_cross_tenant_reviewed_pull_requests",
    tag = "Reviews",
    params(ListCrossTenantReviewedPullRequestsQuery),
    responses(
        (status = 200, description = "アクセスできるプロジェクトのレビュー済み PR 一覧", body = CrossTenantReviewedPullRequestsResponse),
        (status = 400, description = "クエリの指定が無効です", body = ServerError),
        (status = 401, description = "ログインまたはセッションが必要です", body = ServerError),
        (status = 403, description = "この操作は許可されていません", body = ServerError),
        (status = 500, description = "サーバー側で問題が発生しました", body = ServerError),
    )
)]
pub async fn list_cross_tenant_reviewed_pull_requests(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<ListCrossTenantReviewedPullRequestsQuery>,
) -> Result<Json<CrossTenantReviewedPullRequestsResponse>, AppError> {
    auth.require_scope(Scope::ReadReview)?;
    let states = parse_csv::<ReviewedPrState>("state", query.state.as_deref())?;
    let author = query
        .author
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let (projects, tenants) =
        crate::auth_helpers::accessible_projects_across_tenants(&state.db, auth.user_id).await?;
    let projects: HashMap<_, _> = projects
        .into_iter()
        .filter(|project| {
            query.tenant_id.is_none_or(|id| id == project.tenant_id)
                && query.project_id.is_none_or(|id| id == project.id)
                && auth
                    .ensure_token_binding(project.tenant_id, Some(project.id))
                    .is_ok()
        })
        .map(|project| (project.id, project))
        .collect();
    let ids: Vec<_> = projects.keys().copied().collect();
    let mut items: Vec<_> = service::reviews::reviewed_pull_requests_for_projects(&state.db, &ids)
        .await?
        .into_iter()
        .filter(|row| {
            let pr = &row.pull_request;
            states.as_ref().is_none_or(|states| {
                let pr_state = pr.state.to_string();
                states.iter().any(|state| state.as_str() == pr_state)
            }) && query
                .unresolved
                .is_none_or(|unresolved| unresolved == (pr.unresolved > 0))
                && author.is_none_or(|author| {
                    pr.pr_author
                        .as_deref()
                        .is_some_and(|actual| actual.eq_ignore_ascii_case(author))
                })
        })
        .map(|row| {
            let project = &projects[&row.project_id];
            let tenant = &tenants[&project.tenant_id];
            CrossTenantReviewedPullRequest {
                tenant: ReviewTenantSummary {
                    id: tenant.id,
                    display_id: tenant.display_id.clone(),
                    name: tenant.name.clone(),
                },
                project: ReviewProjectSummary {
                    id: project.id,
                    key: project.key.clone(),
                    name: project.name.clone(),
                },
                latest_head_sha: row.latest_head_sha,
                pull_request: row.pull_request,
            }
        })
        .collect();
    items.sort_unstable_by(|a, b| {
        let a_key = (
            Reverse(a.pull_request.last_reviewed_at),
            &a.tenant.display_id,
            &a.project.key,
            Reverse(a.pull_request.pr_number),
        );
        let b_key = (
            Reverse(b.pull_request.last_reviewed_at),
            &b.tenant.display_id,
            &b.project.key,
            Reverse(b.pull_request.pr_number),
        );
        a_key.cmp(&b_key)
    });
    let total = items.len() as u64;
    let pull_requests = items
        .into_iter()
        .skip(usize::try_from(query.offset).unwrap_or(usize::MAX))
        .take(query.limit.clamp(1, 200) as usize)
        .collect();
    Ok(Json(CrossTenantReviewedPullRequestsResponse {
        pull_requests,
        total,
    }))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{id}",
    operation_id = "get_review",
    tag = "Reviews",
    summary = "レビューラウンドの詳細（指摘つき）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "ラウンドID"),
    ),
    responses(
        (status = 200, description = "ラウンドと指摘", body = ReviewDetailResponse),
        CrudErrors,
    )
)]
pub async fn get_review(
    State(state): State<AppState>,
    credentials: ReadCredentials,
    Path((tenant_id, project_id, review_id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<Json<ReviewDetailResponse>, AppError> {
    let read = ensure_read_access(&state, &credentials, tenant_id, project_id).await?;
    let can_write = can_write_review(&credentials, &read);

    Ok(Json(
        service::review_rounds::round_detail(
            &state.db,
            tenant_id,
            project_id,
            review_id,
            read.user_id(),
            can_write,
        )
        .await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    operation_id = "list_review_findings",
    tag = "Reviews",
    summary = "PR の指摘一覧（状態・重大度で絞り込み）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        FindingListQuery,
    ),
    responses(
        (status = 200, description = "指摘一覧（ラウンド順）", body = [FindingResponse]),
        (status = 400, description = "クエリが不正です（pr が 1 未満、state / severity に未知の値がある、repo が owner/name の形でない、repo 無しで host / host_url を指定したなど）", body = ServerError),
        (status = 409, description = "repo に合うホストが複数あり決められない（`ambiguous-pull-request-host`）", body = ServerError),
        CrudErrors,
    )
)]
pub async fn list_review_findings(
    State(state): State<AppState>,
    credentials: ReadCredentials,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Valid(Query(query)): Valid<Query<FindingListQuery>>,
) -> Result<Json<Vec<FindingResponse>>, AppError> {
    let read = ensure_read_access(&state, &credentials, tenant_id, project_id).await?;
    let can_write = can_write_review(&credentials, &read);

    let states = parse_csv::<FindingState>("state", query.state.as_deref())?;
    let severities = parse_csv::<FindingSeverity>("severity", query.severity.as_deref())?;

    let repo = service::review_rounds::resolve_repo_scope(
        &state.db,
        project_id,
        query.pr,
        query.repo.as_deref(),
        query.host.as_deref(),
        query.host_url.as_deref(),
    )
    .await?;

    Ok(Json(
        service::review_rounds::list_findings(
            &state.db,
            tenant_id,
            project_id,
            &repo,
            query.pr,
            states,
            severities,
            read.user_id(),
            can_write,
        )
        .await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    patch,
    path = "/{id}",
    operation_id = "update_review_finding_state",
    tag = "Reviews",
    summary = "指摘の状態を進める",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "指摘ID"),
    ),
    request_body = UpdateFindingStateRequest,
    responses(
        (status = 200, description = "更新後の指摘", body = FindingResponse),
        (status = 403, description = "レビュー側限定の遷移、または自分の修正の確認", body = ServerError),
        (status = 409, description = "現在の状態からは行えない遷移、または High / Medium の繰り延べ", body = ServerError),
        CrudErrors,
        InvalidInputError,
    )
)]
pub async fn update_review_finding_state(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, finding_id)): Path<(Uuid, Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<UpdateFindingStateRequest>>,
) -> Result<Json<FindingResponse>, AppError> {
    ensure_write_access(&state, &auth, tenant_id, project_id).await?;

    let changed = service::review_rounds::transition_finding(
        &state.db,
        project_id,
        finding_id,
        auth.user_id,
        payload.state,
        payload.note,
    )
    .await?;

    if let Some(task_id) = changed.pending_push {
        job::github_issue_sync::enqueue_push_best_effort(
            &state.github_issue_sync_storage,
            &state.settings,
            task_id,
        )
        .await;
    }

    let target = &changed.target;
    job::review_summary::enqueue_best_effort_with_peers(
        &state.review_summary_storage,
        &state.redis_client,
        &state.db,
        project_id,
        // 鍵の単位はラウンドが見たリポジトリ（連携を差し替えても混ざらない）。
        // ジョブも同じ値を持って走り、実行時に連携が差し替わっていたら降りる
        &target.repo.host,
        &target.repo.host_url,
        &target.repo.owner,
        &target.repo.name,
        target.pull_request.number,
    )
    .await;

    Ok(Json(
        service::review_rounds::finding_response(&state.db, tenant_id, auth.user_id, changed)
            .await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    patch,
    path = "/{id}/content",
    operation_id = "update_review_finding_content",
    tag = "Reviews",
    summary = "指摘の内容を直す",
    description = "題・本文・位置（file / line）を直す。省略した欄は変えず、`file` / `line` は `null` で消す。重大度は直せず、`severity` を送ると 400 を返す（重さを変えたいときは、指摘を取り下げて出し直す）。\n\n直せるのはその指摘を含むラウンドの作成者だけで、状態が `open` の間だけ。変わった欄は前後の値つきで履歴に残し、応答の `edited_at` に直した時刻を入れる。今と同じ値だけを渡した場合は何も書かずに 200 を返す。マージ可否の集計は重大度で数えるので、直しでは変わらない。",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = Uuid, Path, description = "指摘ID"),
    ),
    request_body = UpdateFindingContentRequest,
    responses(
        (status = 200, description = "直した後の指摘", body = FindingResponse),
        (status = 403, description = "その指摘を含むラウンドの作成者でない", body = ServerError),
        (status = 409, description = "状態が open でない", body = ServerError),
        CrudErrors,
        InvalidInputError,
    )
)]
pub async fn update_review_finding_content(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, finding_id)): Path<(Uuid, Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<UpdateFindingContentRequest>>,
) -> Result<Json<FindingResponse>, AppError> {
    ensure_write_access(&state, &auth, tenant_id, project_id).await?;

    let changed = service::review_rounds::edit_finding(
        &state.db,
        project_id,
        finding_id,
        auth.user_id,
        payload.into(),
    )
    .await?;

    // 要約コメントは指摘の題を載せるので、直したら更新する
    if changed.changed {
        let target = &changed.target;
        job::review_summary::enqueue_best_effort_with_peers(
            &state.review_summary_storage,
            &state.redis_client,
            &state.db,
            project_id,
            &target.repo.host,
            &target.repo.host_url,
            &target.repo.owner,
            &target.repo.name,
            target.pull_request.number,
        )
        .await;
    }

    Ok(Json(
        service::review_rounds::finding_response(&state.db, tenant_id, auth.user_id, changed)
            .await?,
    ))
}
