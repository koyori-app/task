//! レビューラウンドと指摘の読み書きを、ハンドラーの 1 操作の単位でまとめる。
//!
//! 規則（遷移の可否・引き継ぎ・集計）は [`crate::reviews`] にある。ここに置くのは、
//! トランザクションの範囲と、応答に要る付帯の読み取り。要約ジョブの投入と認可は
//! ハンドラーに残す（service は `job` に依存しない）。

use crate::db_handle::DbConn;
use std::collections::HashMap;

use common::cursor::{decode_cursor, encode_cursor};
use common::error::AppError;
use common::forge_repo::{OwnerShape, split_repo};
use sea_orm::sea_query::LockType;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, TransactionSession, TransactionTrait, prelude::Uuid,
};

use crate::events::pull_request::{self, PullRequestEvent};
use crate::reviews::{CarriedRound, FindingEdit, RepoRef, RoundTarget};
use entity::review_findings::{FindingSeverity, FindingState};
use entity::{
    forge_pull_requests, review_finding_transitions, review_findings, reviews, tasks, users,
};
use payload::reviews::*;
use payload::users::UserSummary;

/// 起票したラウンド。コミット済みで、応答の組み立てと要約ジョブの投入に使う。
pub struct CreatedRound {
    pub review: reviews::Model,
    pub findings: Vec<review_findings::Model>,
    pub reviewer: users::Model,
    pub pull_request: forge_pull_requests::Model,
    pub repo: RepoRef,
    pub pr_number: i32,
}

/// 状態を進めた、または内容を直した指摘。コミット済み。
pub struct ChangedFinding {
    pub finding: review_findings::Model,
    pub review: reviews::Model,
    pub target: RoundTarget,
    /// 行を書き換えたか。今と同じ値だけの直しでは `false`
    pub changed: bool,
    /// 確定後に書き戻しのジョブを登録するタスク（繰り延べ先タスクの完了が変わったときだけ）
    pub pending_push: Option<Uuid>,
}

/// 読み取りの視界を決める。`repo` の指定があればそれ、無ければ現在の連携先。
///
/// 指定は `owner/name`（`host` が `gitlab` なら owner に入れ子の名前空間を許す）。
/// 空文字は「連携が無かった頃のラウンド」を指す。
/// 形式が違えば 400（黙って現在の連携先へ落とすと、読めていないことに気づけない）。
/// ホストは `host` / `host_url` で指定でき、省略すると
/// [`crate::reviews::resolve_historical_repo_scope`] の規則で決まる。
pub async fn resolve_repo_scope<C: DbConn>(
    db: &C,
    project_id: Uuid,
    pr_number: i32,
    repo: Option<&str>,
    host: Option<&str>,
    host_url: Option<&str>,
) -> Result<RepoRef, AppError> {
    let db = db.conn();
    let host_given = host.is_some_and(|v| !v.is_empty()) || host_url.is_some_and(|v| !v.is_empty());
    let Some(raw) = repo else {
        // ホストだけを指定されても、現在の連携先へ黙って落とさない
        if host_given {
            return Err(AppError::BadRequestDetail(
                "host / host_url は repo と一緒に指定してください".into(),
            ));
        }
        return Ok(crate::reviews::current_repo(db, project_id).await?);
    };
    if raw.is_empty() {
        return Ok(RepoRef::unlinked());
    }
    // owner の形はホストで決まる（GitLab だけ入れ子の名前空間）。最後の `/` で分ける
    let shape = OwnerShape::for_host(host);
    let Some((owner, name)) = split_repo(raw, shape) else {
        return Err(AppError::BadRequestDetail(format!(
            "repo は owner/name の形で指定してください（受け取った値: {raw}）"
        )));
    };
    Ok(crate::reviews::resolve_historical_repo_scope(
        db, project_id, pr_number, owner, name, host, host_url,
    )
    .await?)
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
        crate::reviews::round_targets(db, origins.values().map(|r| r.pull_request_id)).await?;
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

/// ラウンドを指摘ごと起票し、通知と webhook の行まで同じトランザクションで書く。
pub async fn create_round<C: DbConn<Conn: TransactionTrait>>(
    db: &C,
    project_id: Uuid,
    reviewer_id: Uuid,
    payload: CreateReviewRequest,
) -> Result<CreatedRound, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;

    // ラウンドは確定時に指摘ごと作る。確定後の追記は API として提供しない
    // （「どの head を見た時点の判断か」を濁さないため。仕様 §3）
    // どのリポジトリの PR を見たかを控える。連携先は差し替えられるので、
    // これが無いと別リポジトリの同番 PR が同じ PR として続く（仕様 §3）
    let repo = crate::reviews::current_repo(&txn, project_id).await?;
    let round = crate::reviews::next_round(&txn, project_id, &repo, payload.pr_number).await?;
    let pull_request_id =
        crate::reviews::ensure_pull_request_row(&txn, project_id, &repo, payload.pr_number).await?;
    let pr_number = payload.pr_number;
    let now = chrono::Utc::now();

    let review = reviews::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id),
        round: Set(round),
        head_sha: Set(payload.head_sha),
        reviewer_id: Set(reviewer_id),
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
        crate::reviews::record_transition(
            &txn,
            finding.id,
            reviewer_id,
            None,
            FindingState::Open,
            Some(format!("{} を見て指摘", review.head_sha)),
        )
        .await?;
        findings.push(finding);
    }

    // 通知も同じ txn で作る。起票が巻き戻ったのに通知だけ残る事態を避ける
    pull_request::dispatch(
        &txn,
        PullRequestEvent::ReviewRoundCreated {
            review: &review,
            findings: &findings,
            actor_id: reviewer_id,
        },
    )
    .await?;

    let reviewer = users::Entity::find_by_id(reviewer_id)
        .one(&txn)
        .await?
        .ok_or_else(|| anyhow::anyhow!("reviewer {} has no user row", reviewer_id))?;
    let pull_request = crate::reviews::round_target(&txn, &review)
        .await?
        .pull_request;

    txn.commit().await?;

    Ok(CreatedRound {
        review,
        findings,
        reviewer,
        pull_request,
        repo,
        pr_number,
    })
}

/// 起票したラウンドの応答。コミット後に、履歴と呼び手が行える操作を読む。
pub async fn created_round_detail<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    user_id: Uuid,
    created: CreatedRound,
) -> Result<ReviewDetailResponse, AppError> {
    let db = db.conn();
    let CreatedRound {
        review,
        findings,
        reviewer,
        pull_request,
        pr_number,
        ..
    } = created;
    let finding_ids: Vec<Uuid> = findings.iter().map(|f| f.id).collect();
    let mut transitions = load_transitions(db, &finding_ids).await?;
    let mut actions = crate::reviews::available_actions(
        db,
        tenant_id,
        std::slice::from_ref(&review),
        &findings,
        user_id,
    )
    .await?;
    let round = review.round;
    let count = findings.len() as u64;

    Ok(ReviewDetailResponse {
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
    })
}

/// 別の PR の未解決の指摘を現在の連携先の PR へ写し、通知と webhook の行まで同じ
/// トランザクションで書く。引き継ぎ先のリポジトリと、作った写しのラウンドを返す。
pub async fn carry_over_rounds<C: DbConn<Conn: TransactionTrait>>(
    db: &C,
    project_id: Uuid,
    user_id: Uuid,
    from_repo: &RepoRef,
    from_pr_number: i32,
    to_pr_number: i32,
) -> Result<(RepoRef, Vec<CarriedRound>), AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    // 引き継ぎ先は常に現在の連携先（起票と同じ）
    let to_repo = crate::reviews::current_repo(&txn, project_id).await?;
    let carried = crate::reviews::carry_over(
        &txn,
        project_id,
        from_repo,
        from_pr_number,
        &to_repo,
        to_pr_number,
        user_id,
    )
    .await?;

    // 通知も同じ txn で作る。引き継ぎが巻き戻ったのに通知だけ残る事態を避ける
    for CarriedRound { review, findings } in &carried {
        pull_request::dispatch(
            &txn,
            PullRequestEvent::ReviewRoundCreated {
                review,
                findings,
                actor_id: user_id,
            },
        )
        .await?;
    }
    txn.commit().await?;

    Ok((to_repo, carried))
}

/// 引き継ぎで作った写しのラウンドの応答。コミット後に付帯の情報を読む。
pub async fn carried_rounds_detail<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    user_id: Uuid,
    carried: Vec<CarriedRound>,
) -> Result<Vec<ReviewDetailResponse>, AppError> {
    let db = db.conn();
    let reviews_made: Vec<reviews::Model> = carried.iter().map(|c| c.review.clone()).collect();
    let findings_made: Vec<review_findings::Model> = carried
        .iter()
        .flat_map(|c| c.findings.iter().cloned())
        .collect();
    let finding_ids: Vec<Uuid> = findings_made.iter().map(|f| f.id).collect();
    let mut transitions = load_transitions(db, &finding_ids).await?;
    let mut actions =
        crate::reviews::available_actions(db, tenant_id, &reviews_made, &findings_made, user_id)
            .await?;
    let reviewer_ids: Vec<Uuid> = reviews_made.iter().map(|r| r.reviewer_id).collect();
    let reviewers = load_users(db, &reviewer_ids).await?;
    let left = crate::reviews::users_left_tenant(db, tenant_id, &reviewer_ids).await?;
    let mut carry = load_carry_info(db, &reviews_made).await?;
    let targets =
        crate::reviews::round_targets(db, reviews_made.iter().map(|r| r.pull_request_id)).await?;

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
    Ok(rounds)
}

/// PR のラウンド一覧（新しい順）。
#[derive(serde::Serialize, serde::Deserialize)]
struct RoundCursor {
    round: i32,
    id: Uuid,
}

const ROUNDS_PAGE_SIZE: usize = 100;

/// ラウンド一覧。`(round, id)` の降順で 100 件ずつ返し、続きがあるときだけカーソルを返す。
pub async fn list_rounds<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    project_id: Uuid,
    repo: &RepoRef,
    pr_number: i32,
    cursor: Option<&str>,
) -> Result<(Vec<ReviewResponse>, Option<String>), AppError> {
    let db = db.conn();
    let mut query = reviews::Entity::find().filter(repo.condition(project_id, Some(pr_number)));
    if let Some(raw) = cursor {
        let c: RoundCursor = decode_cursor(raw)?;
        query = query.filter(
            sea_orm::Condition::any()
                .add(reviews::Column::Round.lt(c.round))
                .add(
                    sea_orm::Condition::all()
                        .add(reviews::Column::Round.eq(c.round))
                        .add(reviews::Column::Id.lt(c.id)),
                ),
        );
    }
    let mut rounds = query
        .order_by_desc(reviews::Column::Round)
        .order_by_desc(reviews::Column::Id)
        .limit(ROUNDS_PAGE_SIZE as u64 + 1)
        .all(db)
        .await?;
    let has_more = rounds.len() > ROUNDS_PAGE_SIZE;
    rounds.truncate(ROUNDS_PAGE_SIZE);
    let next_cursor = if has_more {
        rounds.last().map(|row| {
            encode_cursor(&RoundCursor {
                round: row.round,
                id: row.id,
            })
        })
    } else {
        None
    };

    let reviewer_ids: Vec<Uuid> = rounds.iter().map(|r| r.reviewer_id).collect();
    let reviewers = load_users(db, &reviewer_ids).await?;
    // 作成者が居なくなったラウンドは、オーナーとテナント `Admin` が取り下げを代行できる（仕様 §3）。
    // 画面が代行ボタンを出す判定に使うので、ラウンドごとに不在を返す
    let left = crate::reviews::users_left_tenant(db, tenant_id, &reviewer_ids).await?;
    let mut carry = load_carry_info(db, &rounds).await?;
    let counts = finding_counts(db, &rounds).await?;
    let targets =
        crate::reviews::round_targets(db, rounds.iter().map(|r| r.pull_request_id)).await?;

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
    Ok((out, next_cursor))
}

/// 公開読み取りでは、制限付き・削除済み・他プロジェクトのタスクを指す `deferred_task_id` を
/// 隠す。同じプロジェクトの未削除かつ可視のタスクだけを残す。
async fn mask_deferred_tasks<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    mut findings: Vec<review_findings::Model>,
) -> Result<Vec<review_findings::Model>, AppError> {
    let ids: Vec<Uuid> = findings.iter().filter_map(|f| f.deferred_task_id).collect();
    if ids.is_empty() {
        return Ok(findings);
    }
    let visible: std::collections::HashSet<Uuid> = tasks::Entity::find()
        .filter(tasks::Column::Id.is_in(ids))
        .filter(tasks::Column::ProjectId.eq(project_id))
        .filter(tasks::Column::DeletedAt.is_null())
        .filter(tasks::Column::MembersOnly.eq(false))
        .all(db)
        .await?
        .into_iter()
        .map(|t| t.id)
        .collect();
    for finding in &mut findings {
        if finding
            .deferred_task_id
            .is_some_and(|id| !visible.contains(&id))
        {
            finding.deferred_task_id = None;
        }
    }
    Ok(findings)
}

/// ラウンドの詳細（指摘つき）。`can_write` が偽なら、行える操作は読まずに空で返す。
pub async fn round_detail<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    project_id: Uuid,
    review_id: Uuid,
    user_id: Option<Uuid>,
    can_write: bool,
) -> Result<ReviewDetailResponse, AppError> {
    let db = db.conn();
    let review = find_review(db, project_id, review_id).await?;
    let findings = review_findings::Entity::find()
        .filter(review_findings::Column::ReviewId.eq(review.id))
        .order_by_asc(review_findings::Column::CreatedAt)
        .order_by_asc(review_findings::Column::Id)
        .all(db)
        .await?;
    let findings = if user_id.is_none() {
        mask_deferred_tasks(db, project_id, findings).await?
    } else {
        findings
    };

    let reviewer = users::Entity::find_by_id(review.reviewer_id)
        .one(db)
        .await?
        .ok_or_else(|| anyhow::anyhow!("reviewer {} has no user row", review.reviewer_id))?;

    let finding_ids: Vec<Uuid> = findings.iter().map(|f| f.id).collect();
    let mut transitions = load_transitions(db, &finding_ids).await?;
    let mut actions = match (can_write, user_id) {
        (true, Some(user_id)) => {
            crate::reviews::available_actions(
                db,
                tenant_id,
                std::slice::from_ref(&review),
                &findings,
                user_id,
            )
            .await?
        }
        _ => HashMap::new(),
    };
    let pull_request = crate::reviews::round_target(db, &review)
        .await?
        .pull_request;
    let pr_number = pull_request.number;
    let round = review.round;
    let count = findings.len() as u64;
    let reviewer_left = crate::reviews::users_left_tenant(db, tenant_id, &[review.reviewer_id])
        .await?
        .contains(&review.reviewer_id);

    let (carried_from, carried_by) = load_carry_info(db, std::slice::from_ref(&review))
        .await?
        .remove(&review.id)
        .unwrap_or_default();

    Ok(ReviewDetailResponse {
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
    })
}

/// PR の指摘一覧（ラウンド順）。状態と重大度で絞り込める。
#[allow(clippy::too_many_arguments)]
pub async fn list_findings<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    project_id: Uuid,
    repo: &RepoRef,
    pr_number: i32,
    states: Option<Vec<FindingState>>,
    severities: Option<Vec<FindingSeverity>>,
    user_id: Option<Uuid>,
    can_write: bool,
) -> Result<Vec<FindingResponse>, AppError> {
    let db = db.conn();
    let rounds = reviews::Entity::find()
        .filter(repo.condition(project_id, Some(pr_number)))
        .order_by_asc(reviews::Column::Round)
        .all(db)
        .await?;
    let round_by_id: HashMap<Uuid, (i32, i32)> = rounds
        .iter()
        .map(|r| (r.id, (pr_number, r.round)))
        .collect();
    if round_by_id.is_empty() {
        return Ok(Vec::new());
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
        .all(db)
        .await?;
    let findings = if user_id.is_none() {
        mask_deferred_tasks(db, project_id, findings).await?
    } else {
        findings
    };

    let finding_ids: Vec<Uuid> = findings.iter().map(|f| f.id).collect();
    let mut transitions = load_transitions(db, &finding_ids).await?;
    let mut actions = match (can_write, user_id) {
        (true, Some(user_id)) => {
            crate::reviews::available_actions(db, tenant_id, &rounds, &findings, user_id).await?
        }
        _ => HashMap::new(),
    };

    Ok(findings
        .into_iter()
        .map(|finding| {
            let (pr_number, round) = round_by_id
                .get(&finding.review_id)
                .copied()
                .unwrap_or((pr_number, 0));
            let history = transitions.remove(&finding.id).unwrap_or_default();
            let available = actions.remove(&finding.id).unwrap_or_default();
            FindingResponse::from_parts(finding, pr_number, round, history, available)
        })
        .collect())
}

/// 指摘の状態を進め、通知と webhook の行まで同じトランザクションで書く。
pub async fn transition_finding<C: DbConn<Conn: TransactionTrait>>(
    db: &C,
    project_id: Uuid,
    finding_id: Uuid,
    actor_id: Uuid,
    to: FindingState,
    note: Option<String>,
) -> Result<ChangedFinding, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    // 操作者の行は指摘・タスクの行より先に取る（強制削除の「利用者の行 → タスク行」と同じ向き。
    // 繰り延べ先タスクを開き直す・畳む経路が、タスク行の後に操作者を指す活動を記録するため）
    crate::user_guard::ensure_active_actor(&txn, actor_id).await?;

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

    let (updated, pending_push) =
        crate::reviews::apply_transition(&txn, finding, &review, to, actor_id, note.clone())
            .await?;

    pull_request::dispatch(
        &txn,
        PullRequestEvent::ReviewFindingChanged {
            review: &review,
            finding: &updated,
            from,
            to,
            actor_id,
            note: note.as_deref(),
        },
    )
    .await?;
    let target = crate::reviews::round_target(&txn, &review).await?;

    txn.commit().await?;

    Ok(ChangedFinding {
        finding: updated,
        review,
        target,
        changed: true,
        pending_push,
    })
}

/// 指摘の内容（題・本文・位置）を直す。
pub async fn edit_finding<C: DbConn<Conn: TransactionTrait>>(
    db: &C,
    project_id: Uuid,
    finding_id: Uuid,
    actor_id: Uuid,
    edit: FindingEdit,
) -> Result<ChangedFinding, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;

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
        crate::reviews::apply_edit(&txn, finding, &review, edit, actor_id).await?;
    let target = crate::reviews::round_target(&txn, &review).await?;

    txn.commit().await?;

    Ok(ChangedFinding {
        finding: updated,
        review,
        target,
        changed,
        pending_push: None,
    })
}

/// 状態を進めた・直した後の指摘の応答。コミット後に、履歴と呼び手が行える操作を読む。
pub async fn finding_response<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    user_id: Uuid,
    changed: ChangedFinding,
) -> Result<FindingResponse, AppError> {
    let db = db.conn();
    let ChangedFinding {
        finding: updated,
        review,
        target,
        ..
    } = changed;
    let transitions = load_transitions(db, &[updated.id])
        .await?
        .remove(&updated.id)
        .unwrap_or_default();
    let available = crate::reviews::available_actions(
        db,
        tenant_id,
        std::slice::from_ref(&review),
        std::slice::from_ref(&updated),
        user_id,
    )
    .await?
    .remove(&updated.id)
    .unwrap_or_default();

    Ok(FindingResponse::from_parts(
        updated,
        target.pull_request.number,
        review.round,
        transitions,
        available,
    ))
}
