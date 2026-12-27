//! PR とレビューの出来事と、その副作用の振り分け（docs/dev/design/domain-events.md）。
//!
//! タスクに結ばれない宛先を含むので、アクティビティは積まない。

use entity::review_findings::FindingState;
use entity::{review_findings, reviews};
use payload::task_notifications::NotificationEvent;
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QuerySelect, prelude::Uuid};

use super::notify::{
    notify_pull_request_merged, notify_review_finding_changed, notify_review_round_created,
    notify_review_round_created_to, review_finding_payload, review_round_payload,
};
use super::webhook::{emit, emit_many};
use crate::error::AppError;
use crate::webhooks;

/// PR に起きた出来事。変更した側はこれを作って `dispatch` に渡すだけで、
/// どの副作用を出すかは `dispatch` が決める。
#[derive(Clone)]
pub enum PullRequestEvent<'a> {
    /// `state` が初めて `merged` になった。リンクを揃えた後に渡す（宛先にリンク先の担当者が入る）
    Merged { pull_request_id: Uuid },
    /// ラウンドの起票と、引き継ぎで作った写し
    ReviewRoundCreated {
        review: &'a reviews::Model,
        findings: &'a [review_findings::Model],
        actor_id: Uuid,
    },
    /// `finding` は遷移後の行
    ReviewFindingChanged {
        review: &'a reviews::Model,
        finding: &'a review_findings::Model,
        from: FindingState,
        to: FindingState,
        actor_id: Uuid,
        note: Option<&'a str>,
    },
    /// 起票の後で PR の作者が分かった。通知済みなら何もしない
    ReviewAuthorResolved {
        review: &'a reviews::Model,
        findings: &'a [review_findings::Model],
        author_id: Uuid,
    },
}

/// 出来事の副作用を、変更と同じ接続の上で書く。
pub async fn dispatch<C: ConnectionTrait>(
    txn: &C,
    event: PullRequestEvent<'_>,
) -> Result<(), AppError> {
    match event {
        PullRequestEvent::Merged { pull_request_id } => {
            notify_pull_request_merged(txn, pull_request_id).await
        }
        PullRequestEvent::ReviewRoundCreated {
            review,
            findings,
            actor_id,
        } => {
            // 通知と Webhook は同じ payload
            let payload = review_round_payload(txn, review, findings).await?;
            let webhook_payload = NotificationEvent::ReviewRoundCreated(payload.clone())
                .into_row()
                .1;
            notify_review_round_created(txn, review, actor_id, payload).await?;
            lock_review_findings(txn, review.pull_request_id).await?;
            emit(
                txn,
                review.project_id,
                actor_id,
                webhooks::EVENT_REVIEW_ROUND_CREATED,
                webhook_payload,
            )
            .await
        }
        PullRequestEvent::ReviewFindingChanged {
            review,
            finding,
            from,
            to,
            actor_id,
            note,
        } => {
            let payload =
                review_finding_payload(txn, review, finding, from, to, actor_id, note).await?;
            let webhook_payload = NotificationEvent::ReviewFindingChanged(payload.clone())
                .into_row()
                .1;
            notify_review_finding_changed(txn, review, actor_id, payload).await?;
            lock_review_findings(txn, review.pull_request_id).await?;
            let mut candidates = Vec::with_capacity(2);
            // 未対応から抜けた遷移だけが、最後の 1 件になりうる
            if matches!(from, FindingState::Open | FindingState::Fixing)
                && matches!(
                    to,
                    FindingState::Fixed | FindingState::Deferred | FindingState::Rejected
                )
            {
                let fixed_count = ready_for_recheck_count(txn, review).await?;
                if fixed_count > 0 {
                    candidates.push((
                        webhooks::EVENT_REVIEW_READY_FOR_RECHECK,
                        serde_json::json!({
                            "review_id": webhook_payload["review_id"],
                            "repo": webhook_payload["repo"],
                            "pr_number": webhook_payload["pr_number"],
                            "round": webhook_payload["round"],
                            "fixed_count": fixed_count,
                        }),
                    ));
                }
            }
            candidates.push((webhooks::EVENT_REVIEW_FINDING_CHANGED, webhook_payload));
            emit_many(txn, review.project_id, actor_id, &candidates).await
        }
        PullRequestEvent::ReviewAuthorResolved {
            review,
            findings,
            author_id,
        } => notify_review_round_created_to(txn, review, findings, author_id).await,
    }
}

/// 同じ PR の指摘の追加と状態の遷移を、コミットまで直列にする。
///
/// 残り 2 件が同時に直ると、互いの未コミットの変更が見えず、どちらも「まだ残っている」と
/// 数えて再レビュー待ちを積み損ねる。購読の有無では省かない（省くと、後から数える側が
/// 待つ相手がいなくなる）。指摘・採番の行ロックを取った後に呼び、以後は指摘の行を待たない。
async fn lock_review_findings<C: ConnectionTrait>(
    txn: &C,
    pull_request_id: Uuid,
) -> Result<(), AppError> {
    common::db::execute_bound(
        txn,
        "SELECT pg_advisory_xact_lock(821, hashtext(?))",
        vec![pull_request_id.to_string().into()],
    )
    .await?;
    Ok(())
}

/// 同じ PR の全ラウンドに未対応（open / fixing）が無ければ、確認待ち（fixed）の件数。
/// 未対応が残っていれば 0。[`lock_review_findings`] を取った後の別の文で読む。
async fn ready_for_recheck_count<C: ConnectionTrait>(
    txn: &C,
    review: &reviews::Model,
) -> Result<u64, AppError> {
    let counts: Vec<(FindingState, i64)> = review_findings::Entity::find()
        .inner_join(reviews::Entity)
        .filter(reviews::Column::ProjectId.eq(review.project_id))
        .filter(reviews::Column::PullRequestId.eq(review.pull_request_id))
        .select_only()
        .column(review_findings::Column::State)
        .column_as(review_findings::Column::Id.count(), "count")
        .group_by(review_findings::Column::State)
        .into_tuple()
        .all(txn)
        .await?;
    if counts
        .iter()
        .any(|(state, _)| matches!(state, FindingState::Open | FindingState::Fixing))
    {
        return Ok(0);
    }
    Ok(counts
        .iter()
        .find(|(state, _)| *state == FindingState::Fixed)
        .map_or(0, |(_, count)| count.unsigned_abs()))
}
