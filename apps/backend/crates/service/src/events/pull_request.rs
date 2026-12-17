//! PR とレビューの出来事と、その副作用の振り分け（docs/dev/design/domain-events.md）。
//!
//! タスクに結ばれない宛先を含むので、アクティビティは積まない。

use entity::review_findings::FindingState;
use entity::{review_findings, reviews};
use payload::task_notifications::NotificationEvent;
use sea_orm::{ConnectionTrait, prelude::Uuid};

use super::notify::{
    notify_pull_request_merged, notify_review_finding_changed, notify_review_round_created,
    notify_review_round_created_to, review_finding_payload, review_round_payload,
};
use super::webhook::emit;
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
            emit(
                txn,
                review.project_id,
                actor_id,
                webhooks::EVENT_REVIEW_FINDING_CHANGED,
                webhook_payload,
            )
            .await
        }
        PullRequestEvent::ReviewAuthorResolved {
            review,
            findings,
            author_id,
        } => notify_review_round_created_to(txn, review, findings, author_id).await,
    }
}
