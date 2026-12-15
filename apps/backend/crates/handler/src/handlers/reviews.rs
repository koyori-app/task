use std::{cmp::Reverse, collections::HashMap};

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use axum_valid::Valid;
use common::forge_repo::{OwnerShape, split_repo};
use sea_orm::sea_query::LockType;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, TransactionTrait, prelude::Uuid,
};
use serde::Deserialize;
use utoipa::IntoParams;
use validator::Validate;

use crate::AppState;
use crate::error::{AppError, ServerError};
use crate::extractors::AuthUser;
use crate::openapi::CrudErrors;
use entity::review_findings::{FindingSeverity, FindingState};
use entity::{review_finding_transitions, review_findings, reviews, scopes::Scope, users};
use payload::reviews::*;
use payload::users::UserSummary;
use service::reviews::CarriedRound;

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

/// 読み取りの視界を決める。`repo` の指定があればそれ、無ければ現在の連携先。
///
/// 指定は `owner/name`（`host` が `gitlab` なら owner に入れ子の名前空間を許す）。
/// 空文字は「連携が無かった頃のラウンド」を指す。
/// 形式が違えば 400（黙って現在の連携先へ落とすと、読めていないことに気づけない）。
/// ホストは `host` / `host_url` で指定でき、省略すると
/// [`service::reviews::resolve_historical_repo_scope`] の規則で決まる。
async fn resolve_repo_scope(
    state: &AppState,
    project_id: Uuid,
    pr_number: i32,
    repo: Option<&str>,
    host: Option<&str>,
    host_url: Option<&str>,
) -> Result<service::reviews::RepoRef, AppError> {
    let host_given = host.is_some_and(|v| !v.is_empty()) || host_url.is_some_and(|v| !v.is_empty());
    let Some(raw) = repo else {
        // ホストだけを指定されても、現在の連携先へ黙って落とさない
        if host_given {
            return Err(AppError::BadRequestDetail(
                "host / host_url は repo と一緒に指定してください".into(),
            ));
        }
        return Ok(service::reviews::current_repo(&state.db, project_id).await?);
    };
    if raw.is_empty() {
        return Ok(service::reviews::RepoRef::unlinked());
    }
    // owner の形はホストで決まる（GitLab だけ入れ子の名前空間）。最後の `/` で分ける
    let shape = OwnerShape::for_host(host);
    let Some((owner, name)) = split_repo(raw, shape) else {
        return Err(AppError::BadRequestDetail(format!(
            "repo は owner/name の形で指定してください（受け取った値: {raw}）"
        )));
    };
    Ok(service::reviews::resolve_historical_repo_scope(
        &state.db, project_id, pr_number, owner, name, host, host_url,
    )
    .await?)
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
async fn ensure_read_access(
    state: &AppState,
    auth: &AuthUser,
    tenant_id: Uuid,
    project_id: Uuid,
) -> Result<(), AppError> {
    auth.require_scope(Scope::ReadReview)?;
    auth.ensure_tenant_access(state, tenant_id, Some(project_id))
        .await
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

/// 指摘に紐づく遷移履歴を、実行者つきでまとめて引く。
async fn load_transitions<C: ConnectionTrait>(
    db: &C,
    finding_ids: &[Uuid],
) -> Result<HashMap<Uuid, Vec<FindingTransitionResponse>>, AppError> {
    if finding_ids.is_empty() {
        return Ok(HashMap::new());
    }

    let rows = review_finding_transitions::Entity::find()
        .filter(review_finding_transitions::Column::FindingId.is_in(finding_ids.to_vec()))
        .order_by_asc(review_finding_transitions::Column::CreatedAt)
        .order_by_asc(review_finding_transitions::Column::Id)
        .all(db)
        .await?;

    let actor_ids: Vec<Uuid> = rows.iter().map(|row| row.actor_id).collect();
    let actors = load_users(db, &actor_ids).await?;

    let mut by_finding: HashMap<Uuid, Vec<FindingTransitionResponse>> = HashMap::new();
    for row in rows {
        let actor = actors
            .get(&row.actor_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("transition actor {} has no user row", row.actor_id))?;
        by_finding
            .entry(row.finding_id)
            .or_default()
            .push(FindingTransitionResponse::from_parts(row, actor));
    }
    Ok(by_finding)
}

/// 利用者行をまとめて引く。FK があるため全件そろう前提で、欠けたら握り潰さず 500 にする。
async fn load_users<C: ConnectionTrait>(
    db: &C,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, users::Model>, AppError> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = users::Entity::find()
        .filter(users::Column::Id.is_in(ids.to_vec()))
        .all(db)
        .await?;
    Ok(rows.into_iter().map(|user| (user.id, user)).collect())
}

/// 引き継ぎの写しの出どころ（元のラウンドと引き継いだ利用者）をまとめて引く。
///
/// 写しでないラウンドは含めない。元のラウンドが消えていれば `carried_from` は `None`
/// （`carried_from_review_id` は SET NULL）。
async fn load_carry_info<C: ConnectionTrait>(
    db: &C,
    rounds: &[reviews::Model],
) -> Result<HashMap<Uuid, (Option<CarriedFromRound>, Option<UserSummary>)>, AppError> {
    let copies: Vec<&reviews::Model> = rounds.iter().filter(|r| r.carried_by.is_some()).collect();
    if copies.is_empty() {
        return Ok(HashMap::new());
    }
    let origin_ids: Vec<Uuid> = copies
        .iter()
        .filter_map(|r| r.carried_from_review_id)
        .collect();
    let origins: HashMap<Uuid, reviews::Model> = if origin_ids.is_empty() {
        HashMap::new()
    } else {
        reviews::Entity::find()
            .filter(reviews::Column::Id.is_in(origin_ids))
            .all(db)
            .await?
            .into_iter()
            .map(|r| (r.id, r))
            .collect()
    };
    let origin_targets =
        service::reviews::round_targets(db, origins.values().map(|r| r.pull_request_id)).await?;
    let carrier_ids: Vec<Uuid> = copies.iter().filter_map(|r| r.carried_by).collect();
    let carriers = load_users(db, &carrier_ids).await?;

    Ok(copies
        .into_iter()
        .map(|copy| {
            let from = copy
                .carried_from_review_id
                .and_then(|id| origins.get(&id))
                .and_then(|origin| Some((origin, origin_targets.get(&origin.pull_request_id)?)))
                .map(|(origin, target)| CarriedFromRound {
                    review_id: origin.id,
                    pr_number: target.pull_request.number,
                    round: origin.round,
                    repository: Some(target.label()).filter(|label| !label.is_empty()),
                });
            let by = copy
                .carried_by
                .and_then(|id| carriers.get(&id))
                .cloned()
                .map(UserSummary::from);
            (copy.id, (from, by))
        })
        .collect())
}

async fn find_review<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    review_id: Uuid,
) -> Result<reviews::Model, AppError> {
    reviews::Entity::find_by_id(review_id)
        .filter(reviews::Column::ProjectId.eq(project_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)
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
    )
)]
pub async fn create_review(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<CreateReviewRequest>>,
) -> Result<(StatusCode, Json<ReviewDetailResponse>), AppError> {
    ensure_write_access(&state, &auth, tenant_id, project_id).await?;

    let txn = state.db.begin().await?;

    // ラウンドは確定時に指摘ごと作る。確定後の追記は API として提供しない
    // （「どの head を見た時点の判断か」を濁さないため。仕様 §3）
    // どのリポジトリの PR を見たかを控える。連携先は差し替えられるので、
    // これが無いと別リポジトリの同番 PR が同じ PR として続く（仕様 §3）
    let repo = service::reviews::current_repo(&txn, project_id).await?;
    let round = service::reviews::next_round(&txn, project_id, &repo, payload.pr_number).await?;
    let pull_request_id =
        service::reviews::ensure_pull_request_row(&txn, project_id, &repo, payload.pr_number)
            .await?;
    let pr_number = payload.pr_number;
    let now = chrono::Utc::now();

    let review = reviews::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id),
        round: Set(round),
        head_sha: Set(payload.head_sha),
        reviewer_id: Set(auth.user_id),
        summary: Set(payload.summary),
        // 要約ジョブが投稿時に埋める（コメントの控え）
        summary_comment_id: Set(None),
        carried_from_review_id: Set(None),
        carried_by: Set(None),
        created_at: Set(now.into()),
        pull_request_id: Set(pull_request_id),
        // PR の作者への通知の判定は要約ジョブが済ませる
        author_notified_at: Set(None),
    }
    .insert(&txn)
    .await?;

    let mut findings = Vec::with_capacity(payload.findings.len());
    for input in payload.findings {
        let finding = review_findings::ActiveModel {
            id: Set(Uuid::new_v4()),
            review_id: Set(review.id),
            severity: Set(input.severity),
            title: Set(input.title),
            body: Set(input.body),
            file: Set(input.file),
            line: Set(input.line),
            state: Set(FindingState::Open),
            deferred_task_id: Set(None),
            fixed_by: Set(None),
            carried_from_finding_id: Set(None),
            carried_root_finding_id: Set(None),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            edited_at: Set(None),
        }
        .insert(&txn)
        .await?;

        // 起票も履歴に残す（from が NULL の行）
        service::reviews::record_transition(
            &txn,
            finding.id,
            auth.user_id,
            None,
            FindingState::Open,
            Some(format!("{} を見て指摘", review.head_sha)),
        )
        .await?;
        findings.push(finding);
    }

    // 通知も同じ txn で作る。起票が巻き戻ったのに通知だけ残る事態を避ける
    service::notifications::notify_review_round_created(&txn, &review, &findings, auth.user_id)
        .await?;
    service::webhooks::emit(
        &txn,
        project_id,
        auth.user_id,
        service::webhooks::EVENT_REVIEW_ROUND_CREATED,
        service::notifications::review_round_payload(&txn, &review, &findings).await?,
    )
    .await?;

    let reviewer = users::Entity::find_by_id(auth.user_id)
        .one(&txn)
        .await?
        .ok_or_else(|| anyhow::anyhow!("reviewer {} has no user row", auth.user_id))?;
    let pull_request = service::reviews::round_target(&txn, &review)
        .await?
        .pull_request;

    txn.commit().await?;

    // 要約コメントの反映は非同期。投稿に失敗しても起票は巻き戻さない（仕様 §7）
    job::review_summary::enqueue_best_effort_with_peers(
        &state.review_summary_storage,
        &state.redis_client,
        &state.db,
        project_id,
        // 鍵の単位はラウンドが見たリポジトリ（連携を差し替えても混ざらない）。
        // ジョブも同じ値を持って走り、実行時に連携が差し替わっていたら降りる
        &repo.host,
        &repo.host_url,
        &repo.owner,
        &repo.name,
        pr_number,
    )
    .await;

    let finding_ids: Vec<Uuid> = findings.iter().map(|f| f.id).collect();
    let mut transitions = load_transitions(&state.db, &finding_ids).await?;
    let mut actions = service::reviews::available_actions(
        &state.db,
        tenant_id,
        std::slice::from_ref(&review),
        &findings,
        auth.user_id,
    )
    .await?;
    let round = review.round;
    let count = findings.len() as u64;

    let detail = ReviewDetailResponse {
        // 起票者はいまこのテナントで操作している本人なので、不在ではあり得ない
        review: ReviewResponse::from_parts(review, &pull_request, reviewer, false, count),
        findings: findings
            .into_iter()
            .map(|finding| {
                let history = transitions.remove(&finding.id).unwrap_or_default();
                let available = actions.remove(&finding.id).unwrap_or_default();
                FindingResponse::from_parts(finding, pr_number, round, history, available)
            })
            .collect(),
    };

    Ok((StatusCode::CREATED, Json(detail)))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/carry-over",
    operation_id = "carry_over_review",
    tag = "Reviews",
    summary = "別の PR の未解決の指摘を引き継ぐ",
    description = "出し直した PR へ、元の PR の未解決（open / fixing / fixed）の指摘を写す。元の PR の記録は変えない。未解決の指摘を持つ元ラウンド 1 本につき、写しのラウンドを 1 本作る（作成者と head は元のまま。引き継いだ人は権限を得ない）。写しのラウンドはレビューに数えない。引き継ぎ済みの指摘は飛ばす。",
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

    let from_repo = resolve_repo_scope(
        &state,
        project_id,
        payload.from_pr_number,
        payload.from_repo.as_deref(),
        payload.from_host.as_deref(),
        payload.from_host_url.as_deref(),
    )
    .await?;

    let txn = state.db.begin().await?;
    // 引き継ぎ先は常に現在の連携先（起票と同じ）
    let to_repo = service::reviews::current_repo(&txn, project_id).await?;
    let carried = service::reviews::carry_over(
        &txn,
        project_id,
        &from_repo,
        payload.from_pr_number,
        &to_repo,
        payload.to_pr_number,
        auth.user_id,
    )
    .await?;

    // 通知も同じ txn で作る。引き継ぎが巻き戻ったのに通知だけ残る事態を避ける
    for CarriedRound { review, findings } in &carried {
        service::notifications::notify_review_round_created(&txn, review, findings, auth.user_id)
            .await?;
        service::webhooks::emit(
            &txn,
            project_id,
            auth.user_id,
            service::webhooks::EVENT_REVIEW_ROUND_CREATED,
            service::notifications::review_round_payload(&txn, review, findings).await?,
        )
        .await?;
    }
    txn.commit().await?;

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

    let reviews_made: Vec<reviews::Model> = carried.iter().map(|c| c.review.clone()).collect();
    let findings_made: Vec<review_findings::Model> = carried
        .iter()
        .flat_map(|c| c.findings.iter().cloned())
        .collect();
    let finding_ids: Vec<Uuid> = findings_made.iter().map(|f| f.id).collect();
    let mut transitions = load_transitions(&state.db, &finding_ids).await?;
    let mut actions = service::reviews::available_actions(
        &state.db,
        tenant_id,
        &reviews_made,
        &findings_made,
        auth.user_id,
    )
    .await?;
    let reviewer_ids: Vec<Uuid> = reviews_made.iter().map(|r| r.reviewer_id).collect();
    let reviewers = load_users(&state.db, &reviewer_ids).await?;
    let left = service::reviews::users_left_tenant(&state.db, tenant_id, &reviewer_ids).await?;
    let mut carry = load_carry_info(&state.db, &reviews_made).await?;
    let targets =
        service::reviews::round_targets(&state.db, reviews_made.iter().map(|r| r.pull_request_id))
            .await?;

    let mut rounds = Vec::with_capacity(carried.len());
    for CarriedRound { review, findings } in carried {
        let reviewer = reviewers
            .get(&review.reviewer_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("reviewer {} has no user row", review.reviewer_id))?;
        let reviewer_left = left.contains(&review.reviewer_id);
        let (carried_from, carried_by) = carry.remove(&review.id).unwrap_or_default();
        let pull_request = &targets
            .get(&review.pull_request_id)
            .ok_or(AppError::NotFound)?
            .pull_request;
        let (pr_number, round, count) = (pull_request.number, review.round, findings.len() as u64);
        rounds.push(ReviewDetailResponse {
            review: ReviewResponse::from_parts(
                review,
                pull_request,
                reviewer,
                reviewer_left,
                count,
            )
            .with_carry(carried_from, carried_by),
            findings: findings
                .into_iter()
                .map(|finding| {
                    let history = transitions.remove(&finding.id).unwrap_or_default();
                    let available = actions.remove(&finding.id).unwrap_or_default();
                    FindingResponse::from_parts(finding, pr_number, round, history, available)
                })
                .collect(),
        });
    }

    Ok((
        StatusCode::CREATED,
        Json(CarryOverReviewResponse { rounds }),
    ))
}

/// ラウンドごとの指摘の件数を、渡したラウンドの ID に絞った 1 本の集計で取る。
/// 指摘が無いラウンドは結果に含まれない（呼び手が 0 と読む）。
async fn finding_counts<C: ConnectionTrait>(
    db: &C,
    rounds: &[reviews::Model],
) -> Result<HashMap<Uuid, u64>, sea_orm::DbErr> {
    if rounds.is_empty() {
        return Ok(HashMap::new());
    }
    let ids: Vec<Uuid> = rounds.iter().map(|r| r.id).collect();
    let rows: Vec<(Uuid, i64)> = review_findings::Entity::find()
        .filter(review_findings::Column::ReviewId.is_in(ids))
        .select_only()
        .column(review_findings::Column::ReviewId)
        .column_as(review_findings::Column::Id.count(), "count")
        .group_by(review_findings::Column::ReviewId)
        .into_tuple()
        .all(db)
        .await?;
    Ok(rows
        .into_iter()
        .map(|(id, count)| (id, count.max(0) as u64))
        .collect())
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
        PrQuery,
    ),
    responses(
        (status = 200, description = "ラウンド一覧（新しい順）", body = [ReviewResponse]),
        CrudErrors,
    )
)]
pub async fn list_reviews(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Valid(Query(query)): Valid<Query<PrQuery>>,
) -> Result<Json<Vec<ReviewResponse>>, AppError> {
    ensure_read_access(&state, &auth, tenant_id, project_id).await?;

    // 一覧が見るのは既定で現在の連携先のラウンドだけ。連携を差し替えた後に旧リポジトリの
    // 同番 PR のラウンドが混ざらないようにする（仕様 §3。`repo` で明示もできる）
    let repo = resolve_repo_scope(
        &state,
        project_id,
        query.pr,
        query.repo.as_deref(),
        query.host.as_deref(),
        query.host_url.as_deref(),
    )
    .await?;
    let rounds = reviews::Entity::find()
        .filter(repo.condition(project_id, Some(query.pr)))
        .order_by_desc(reviews::Column::Round)
        .all(&state.db)
        .await?;

    let reviewer_ids: Vec<Uuid> = rounds.iter().map(|r| r.reviewer_id).collect();
    let reviewers = load_users(&state.db, &reviewer_ids).await?;
    // 作成者が居なくなったラウンドは、オーナーが取り下げを代行できる（仕様 §3）。
    // 画面が代行ボタンを出す判定に使うので、ラウンドごとに不在を返す
    let left = service::reviews::users_left_tenant(&state.db, tenant_id, &reviewer_ids).await?;
    let mut carry = load_carry_info(&state.db, &rounds).await?;
    let counts = finding_counts(&state.db, &rounds).await?;
    let targets =
        service::reviews::round_targets(&state.db, rounds.iter().map(|r| r.pull_request_id))
            .await?;

    let mut out = Vec::with_capacity(rounds.len());
    for round in rounds {
        let (carried_from, carried_by) = carry.remove(&round.id).unwrap_or_default();
        // 指摘の無いラウンドは集計に出ないので 0
        let count = counts.get(&round.id).copied().unwrap_or(0);
        let reviewer = reviewers
            .get(&round.reviewer_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("reviewer {} has no user row", round.reviewer_id))?;
        let reviewer_left = left.contains(&round.reviewer_id);
        let pull_request = &targets
            .get(&round.pull_request_id)
            .ok_or(AppError::NotFound)?
            .pull_request;
        out.push(
            ReviewResponse::from_parts(round, pull_request, reviewer, reviewer_left, count)
                .with_carry(carried_from, carried_by),
        );
    }
    Ok(Json(out))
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
        CrudErrors,
    )
)]
pub async fn get_review_summary(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Valid(Query(query)): Valid<Query<PrQuery>>,
) -> Result<Json<ReviewSummaryResponse>, AppError> {
    ensure_read_access(&state, &auth, tenant_id, project_id).await?;

    let repo = resolve_repo_scope(
        &state,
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
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Vec<ReviewedPullRequest>>, AppError> {
    ensure_read_access(&state, &auth, tenant_id, project_id).await?;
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
    auth: AuthUser,
    Path((tenant_id, project_id, review_id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<Json<ReviewDetailResponse>, AppError> {
    ensure_read_access(&state, &auth, tenant_id, project_id).await?;

    let review = find_review(&state.db, project_id, review_id).await?;
    let findings = review_findings::Entity::find()
        .filter(review_findings::Column::ReviewId.eq(review.id))
        .order_by_asc(review_findings::Column::CreatedAt)
        .order_by_asc(review_findings::Column::Id)
        .all(&state.db)
        .await?;

    let reviewer = users::Entity::find_by_id(review.reviewer_id)
        .one(&state.db)
        .await?
        .ok_or_else(|| anyhow::anyhow!("reviewer {} has no user row", review.reviewer_id))?;

    let finding_ids: Vec<Uuid> = findings.iter().map(|f| f.id).collect();
    let mut transitions = load_transitions(&state.db, &finding_ids).await?;
    let mut actions = if auth.require_scope(Scope::WriteReview).is_ok() {
        service::reviews::available_actions(
            &state.db,
            tenant_id,
            std::slice::from_ref(&review),
            &findings,
            auth.user_id,
        )
        .await?
    } else {
        HashMap::new()
    };
    let pull_request = service::reviews::round_target(&state.db, &review)
        .await?
        .pull_request;
    let pr_number = pull_request.number;
    let round = review.round;
    let count = findings.len() as u64;
    let reviewer_left =
        service::reviews::users_left_tenant(&state.db, tenant_id, &[review.reviewer_id])
            .await?
            .contains(&review.reviewer_id);

    let (carried_from, carried_by) = load_carry_info(&state.db, std::slice::from_ref(&review))
        .await?
        .remove(&review.id)
        .unwrap_or_default();

    Ok(Json(ReviewDetailResponse {
        review: ReviewResponse::from_parts(review, &pull_request, reviewer, reviewer_left, count)
            .with_carry(carried_from, carried_by),
        findings: findings
            .into_iter()
            .map(|finding| {
                let history = transitions.remove(&finding.id).unwrap_or_default();
                let available = actions.remove(&finding.id).unwrap_or_default();
                FindingResponse::from_parts(finding, pr_number, round, history, available)
            })
            .collect(),
    }))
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
        CrudErrors,
    )
)]
pub async fn list_review_findings(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Valid(Query(query)): Valid<Query<FindingListQuery>>,
) -> Result<Json<Vec<FindingResponse>>, AppError> {
    ensure_read_access(&state, &auth, tenant_id, project_id).await?;

    let states = parse_csv::<FindingState>("state", query.state.as_deref())?;
    let severities = parse_csv::<FindingSeverity>("severity", query.severity.as_deref())?;

    let repo = resolve_repo_scope(
        &state,
        project_id,
        query.pr,
        query.repo.as_deref(),
        query.host.as_deref(),
        query.host_url.as_deref(),
    )
    .await?;
    let rounds = reviews::Entity::find()
        .filter(repo.condition(project_id, Some(query.pr)))
        .order_by_asc(reviews::Column::Round)
        .all(&state.db)
        .await?;
    let round_by_id: HashMap<Uuid, (i32, i32)> =
        rounds.iter().map(|r| (r.id, (query.pr, r.round))).collect();
    if round_by_id.is_empty() {
        return Ok(Json(Vec::new()));
    }

    let mut find = review_findings::Entity::find().filter(
        review_findings::Column::ReviewId.is_in(round_by_id.keys().copied().collect::<Vec<_>>()),
    );
    if let Some(states) = states {
        find = find.filter(review_findings::Column::State.is_in(states));
    }
    if let Some(severities) = severities {
        find = find.filter(review_findings::Column::Severity.is_in(severities));
    }
    let findings = find
        .order_by_asc(review_findings::Column::CreatedAt)
        .order_by_asc(review_findings::Column::Id)
        .all(&state.db)
        .await?;

    let finding_ids: Vec<Uuid> = findings.iter().map(|f| f.id).collect();
    let mut transitions = load_transitions(&state.db, &finding_ids).await?;
    let mut actions = if auth.require_scope(Scope::WriteReview).is_ok() {
        service::reviews::available_actions(&state.db, tenant_id, &rounds, &findings, auth.user_id)
            .await?
    } else {
        HashMap::new()
    };

    Ok(Json(
        findings
            .into_iter()
            .map(|finding| {
                let (pr_number, round) = round_by_id
                    .get(&finding.review_id)
                    .copied()
                    .unwrap_or((query.pr, 0));
                let history = transitions.remove(&finding.id).unwrap_or_default();
                let available = actions.remove(&finding.id).unwrap_or_default();
                FindingResponse::from_parts(finding, pr_number, round, history, available)
            })
            .collect(),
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
    )
)]
pub async fn update_review_finding_state(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, finding_id)): Path<(Uuid, Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<UpdateFindingStateRequest>>,
) -> Result<Json<FindingResponse>, AppError> {
    ensure_write_access(&state, &auth, tenant_id, project_id).await?;

    let txn = state.db.begin().await?;

    // 指摘の行を掴んでから状態を読む。掴まないと、同じ open の指摘へ deferred が
    // 同時に届いたとき双方が繰り延べ先タスクを起票し、後勝ちのリンクだけが残って
    // もう 1 件が参照されない孤児になる（仕様 §3）
    let finding = review_findings::Entity::find_by_id(finding_id)
        .lock(LockType::Update)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    // 他プロジェクトの指摘 ID を渡されても存在を漏らさない
    let review = find_review(&txn, project_id, finding.review_id).await?;

    // 遷移の前後を通知に載せるので、apply_transition へ渡す前に控える
    let from = finding.state;
    let note = payload.note.clone();

    let updated = service::reviews::apply_transition(
        &txn,
        finding,
        &review,
        payload.state,
        auth.user_id,
        payload.note,
    )
    .await?;

    service::notifications::notify_review_finding_changed(
        &txn,
        &review,
        &updated,
        from,
        payload.state,
        auth.user_id,
        note.as_deref(),
    )
    .await?;
    service::webhooks::emit(
        &txn,
        project_id,
        auth.user_id,
        service::webhooks::EVENT_REVIEW_FINDING_CHANGED,
        service::notifications::review_finding_payload(
            &txn,
            &review,
            &updated,
            from,
            payload.state,
            auth.user_id,
            note.as_deref(),
        )
        .await?,
    )
    .await?;
    let target = service::reviews::round_target(&txn, &review).await?;

    txn.commit().await?;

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

    let transitions = load_transitions(&state.db, &[updated.id])
        .await?
        .remove(&updated.id)
        .unwrap_or_default();
    let available = service::reviews::available_actions(
        &state.db,
        tenant_id,
        std::slice::from_ref(&review),
        std::slice::from_ref(&updated),
        auth.user_id,
    )
    .await?
    .remove(&updated.id)
    .unwrap_or_default();

    Ok(Json(FindingResponse::from_parts(
        updated,
        target.pull_request.number,
        review.round,
        transitions,
        available,
    )))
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
    )
)]
pub async fn update_review_finding_content(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, finding_id)): Path<(Uuid, Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<UpdateFindingContentRequest>>,
) -> Result<Json<FindingResponse>, AppError> {
    ensure_write_access(&state, &auth, tenant_id, project_id).await?;

    let txn = state.db.begin().await?;

    // 状態の遷移と同じく指摘の行を掴んでから状態を読む。掴まないと、直しと遷移
    // （open → fixed など）が重なったとき、修正の宣言の後の指摘を直せてしまう
    let finding = review_findings::Entity::find_by_id(finding_id)
        .lock(LockType::Update)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    // 他プロジェクトの指摘 ID を渡されても存在を漏らさない
    let review = find_review(&txn, project_id, finding.review_id).await?;

    let (updated, changed) =
        service::reviews::apply_edit(&txn, finding, &review, payload.into(), auth.user_id).await?;
    let target = service::reviews::round_target(&txn, &review).await?;

    txn.commit().await?;

    // 要約コメントは指摘の題を載せるので、直したら更新する
    if changed {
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

    let transitions = load_transitions(&state.db, &[updated.id])
        .await?
        .remove(&updated.id)
        .unwrap_or_default();
    let available = service::reviews::available_actions(
        &state.db,
        tenant_id,
        std::slice::from_ref(&review),
        std::slice::from_ref(&updated),
        auth.user_id,
    )
    .await?
    .remove(&updated.id)
    .unwrap_or_default();

    Ok(Json(FindingResponse::from_parts(
        updated,
        target.pull_request.number,
        review.round,
        transitions,
        available,
    )))
}
