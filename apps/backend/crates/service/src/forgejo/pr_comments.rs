//! Forgejo の PR への要約コメントと、レビュワー本人の名義の承認・変更要求。
//!
//! 判定の規則は GitHub と同じ（[`crate::github::pr_comments`]）。Forgejo のレビューを
//! GitHub の語彙（`APPROVED` / `CHANGES_REQUESTED` / `DISMISSED`）に直して同じ判定に通し、
//! 違うのは API の呼び方だけにする。値の違い（仕様 `github-comment.md` の Forgejo の節）:
//! - 投稿の `event` は `APPROVED` / `REQUEST_CHANGES`（`forge_forgejo::ReviewEvent` が固定）。
//!   `APPROVE` は受理されるが保留のレビューになるので、応答の `state` を必ず確かめる
//! - 取り下げは `state` ではなく `dismissed: true` で表れる
//! - 要約コメントの持ち主は、Bot の数値のユーザー ID で見分ける（GitHub の `[bot]` の種別は無い）

use forge_core::Repository;
use forge_forgejo::{
    ForgejoClient, ForgejoError, NewPullReview, PullRequest, PullReview, ReviewEvent,
};

use crate::github::pr_comments::{
    self as github, ApproveOutcome, ApproveTarget, ChangeRequest, CommentUser, PullRequestReview,
    RequestChangesOutcome, RequestChangesTarget, ReviewScan, RevokedReviewer,
};

/// レビュー一覧の 1 ページの件数と、読むページの上限（50 件 × 10 ページ）。
/// GitHub と同じく、500 件を超えるレビューが付く PR は想定しない。
const PAGE_LIMIT: u32 = 50;
const MAX_REVIEW_PAGES: u32 = 10;

/// 投稿したレビューの `state` が送った値と違う（保留のレビューになった等）。
/// 承認したつもりで何も効いていないので、ジョブを失敗にして再試行する。
#[derive(Debug, thiserror::Error)]
#[error("forgejo recorded the review as {actual}, expected {expected}")]
pub struct ReviewStateMismatch {
    pub expected: &'static str,
    pub actual: String,
}

/// Forgejo のレビューを GitHub の語彙に直す。
fn normalize(review: &PullReview) -> PullRequestReview {
    let state = if review.dismissed {
        "DISMISSED"
    } else if review.state == "REQUEST_CHANGES" {
        "CHANGES_REQUESTED"
    } else {
        review.state.as_str()
    };
    PullRequestReview {
        user: review.user.as_ref().map(|u| CommentUser {
            id: Some(u.id),
            login: Some(u.login.clone()),
            kind: None,
        }),
        commit_id: Some(review.commit_id.clone()),
        state: Some(state.to_owned()),
        // shortcut: forge_forgejo::PullReview は本文を持たないので、task の目印付きの変更要求を
        // 人の変更要求と見分けられない（どれも人のものとして扱い、承認し直さない）。
        // auth-core の PullReview に body を足したら Some(review.body.clone()) にする
        body: None,
    }
}

/// PR のレビュー一覧を上限まで辿り、1 ページずつ `absorb` に渡す。上限で打ち切ったら `true`。
async fn for_each_review_page(
    client: &ForgejoClient,
    repo: &Repository,
    number: i64,
    mut absorb: impl FnMut(&[PullRequestReview]),
) -> Result<bool, ForgejoError> {
    for page in 1..=MAX_REVIEW_PAGES {
        let reviews = client
            .list_pull_reviews(repo, number, page, PAGE_LIMIT)
            .await?;
        let normalized: Vec<PullRequestReview> = reviews.items.iter().map(normalize).collect();
        absorb(&normalized);
        if !reviews.has_next || reviews.items.is_empty() {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn scan_reviews(
    client: &ForgejoClient,
    repo: &Repository,
    number: i64,
    commit_sha: &str,
    approver_id: i64,
    marker: &str,
) -> Result<ReviewScan, ForgejoError> {
    let mut scan = ReviewScan::default();
    scan.truncated = for_each_review_page(client, repo, number, |reviews| {
        scan.absorb(reviews, commit_sha, approver_id, marker);
    })
    .await?;
    Ok(scan)
}

/// 最後の決定が task の取り消しのまま残っている人（[`github::revoked_reviewers`] と同じ）。
/// 読むだけなので Bot のトークンでよい。上限で打ち切ったら `None`。
pub async fn revoked_reviewers(
    client: &ForgejoClient,
    owner: &str,
    name: &str,
    number: i32,
    revoke_marker: &str,
) -> Result<Option<Vec<RevokedReviewer>>, ForgejoError> {
    let repo = Repository::new(owner, name);
    let mut last = std::collections::HashMap::new();
    let truncated = for_each_review_page(client, &repo, i64::from(number), |reviews| {
        github::absorb_last_decisions(&mut last, reviews, revoke_marker);
    })
    .await?;
    Ok((!truncated).then(|| github::revoked_from(last)))
}

/// 要約コメントの投稿先と本文。
pub struct SummaryCommentTarget<'a> {
    pub owner: &'a str,
    pub repo: &'a str,
    pub number: i32,
    /// 自分のコメントを見分ける印（[`github::summary_marker`]）
    pub marker: &'a str,
    /// Bot のユーザー ID。マーカーは誰でも書けるので、作成者もこれで確かめる
    pub bot_user_id: i64,
    /// 前回投稿したコメントの控え。あれば探索を飛ばす
    pub known_comment_id: Option<i64>,
    pub body: &'a str,
}

/// Bot のトークンで要約コメントを作るか、既にあれば同じコメントを編集する。
///
/// 控えのコメントの編集が `404` のときだけ作り直す（一時障害で作り直すとコメントが増える）。
/// 戻り値は使ったコメント ID。
pub async fn upsert_summary_comment(
    client: &ForgejoClient,
    target: &SummaryCommentTarget<'_>,
) -> Result<i64, ForgejoError> {
    let SummaryCommentTarget {
        owner,
        repo,
        number,
        marker,
        bot_user_id,
        known_comment_id,
        body,
    } = *target;
    let repo = &Repository::new(owner, repo);
    let number = i64::from(number);

    let existing = match known_comment_id {
        Some(id) => Some(id),
        // この API はページングを受けず全件を返す
        None => client
            .list_issue_comments(repo, number)
            .await?
            .into_iter()
            .find(|c| c.user.id == bot_user_id && c.body.contains(marker))
            .map(|c| c.id),
    };

    if let Some(comment_id) = existing {
        match client.edit_issue_comment(repo, comment_id, body).await {
            Ok(_) => return Ok(comment_id),
            Err(e) if e.status() == Some(404) => {
                tracing::info!(
                    comment_id,
                    pr = number,
                    "summary comment is gone; creating a new one"
                );
            }
            Err(e) => return Err(e),
        }
    }
    Ok(client.create_issue_comment(repo, number, body).await?.id)
}

/// PR のタイトル・作者・現在の head・開閉状態を取る。
pub async fn fetch_pull_request(
    client: &ForgejoClient,
    owner: &str,
    name: &str,
    number: i32,
) -> Result<PullRequest, ForgejoError> {
    client
        .pull_request(&Repository::new(owner, name), i64::from(number))
        .await
}

/// 本人のトークンでレビューを投稿し、記録された `state` が送った値か確かめる。
/// `422`（PR 作者本人の承認・変更要求など）は `Ok(Err(本文))` で返す。
async fn submit_review(
    client: &ForgejoClient,
    repo: &Repository,
    number: i64,
    review: NewPullReview,
    expected: &'static str,
) -> Result<Result<(), String>, anyhow::Error> {
    match client.create_pull_review(repo, number, &review).await {
        Ok(posted) if posted.state == expected => Ok(Ok(())),
        Ok(posted) => Err(ReviewStateMismatch {
            expected,
            actual: posted.state,
        }
        .into()),
        Err(ForgejoError::Status { status: 422, body }) => Ok(Err(body)),
        Err(e) => Err(e.into()),
    }
}

/// レビュワー本人のトークンで、PR を `commit_sha` に対して承認する
/// （判定は [`github::approve_pull_request`] と同じ）。`commit_id` は必ず送る。省くと、
/// 判定と投稿の間の push で、見ていない commit を承認する。
pub async fn approve_pull_request(
    client: &ForgejoClient,
    target: &ApproveTarget<'_>,
) -> Result<ApproveOutcome, anyhow::Error> {
    let repo = Repository::new(target.owner, target.repo);
    let number = i64::from(target.number);
    let scan = scan_reviews(
        client,
        &repo,
        number,
        target.commit_sha,
        target.approver_id,
        target.revoke_marker,
    )
    .await?;
    if !scan.revoked_by_task() && (scan.any_approved_or_dismissed || target.only_after_revoke) {
        return Ok(ApproveOutcome::AlreadyApproved);
    }

    let review = NewPullReview {
        event: ReviewEvent::Approved,
        body: String::new(),
        commit_id: Some(target.commit_sha.to_owned()),
    };
    Ok(
        match submit_review(client, &repo, number, review, "APPROVED").await? {
            Ok(()) => ApproveOutcome::Approved,
            Err(body) => ApproveOutcome::Unprocessable(body),
        },
    )
}

/// 本人のトークンで変更要求を出す（判定は [`github::request_changes`] と同じ）。
pub async fn request_changes(
    client: &ForgejoClient,
    target: &RequestChangesTarget<'_>,
) -> Result<RequestChangesOutcome, anyhow::Error> {
    let repo = Repository::new(target.owner, target.repo);
    let number = i64::from(target.number);
    let scan = scan_reviews(
        client,
        &repo,
        number,
        target.commit_sha,
        target.reviewer_id,
        target.revoke_marker,
    )
    .await?;
    if scan.truncated {
        return Ok(RequestChangesOutcome::Truncated);
    }
    let Some(kind) = scan.change_request(target.own_blocking) else {
        return Ok(RequestChangesOutcome::NotNeeded);
    };

    let review = NewPullReview {
        event: ReviewEvent::RequestChanges,
        body: github::change_request_body(kind, target.revoke_marker, target.findings_url),
        commit_id: Some(target.commit_sha.to_owned()),
    };
    Ok(
        match submit_review(client, &repo, number, review, "REQUEST_CHANGES").await? {
            Ok(()) => match kind {
                ChangeRequest::Revoke => RequestChangesOutcome::Revoked,
                ChangeRequest::New => RequestChangesOutcome::Requested,
            },
            Err(body) => RequestChangesOutcome::Unprocessable(body),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn review(state: &str, dismissed: bool) -> PullReview {
        serde_json::from_value(serde_json::json!({
            "id": 1,
            "state": state,
            "dismissed": dismissed,
            "user": { "id": 7, "login": "alice" },
            "commit_id": "abc",
        }))
        .expect("review json")
    }

    /// Forgejo の値を GitHub の語彙に直す。取り下げは `state` ではなく `dismissed` で表れる
    #[test]
    fn forgejo_review_states_are_normalized() {
        let state = |r: PullReview| normalize(&r).state;
        assert_eq!(
            state(review("APPROVED", false)).as_deref(),
            Some("APPROVED")
        );
        assert_eq!(
            state(review("REQUEST_CHANGES", false)).as_deref(),
            Some("CHANGES_REQUESTED")
        );
        assert_eq!(
            state(review("APPROVED", true)).as_deref(),
            Some("DISMISSED")
        );
        assert_eq!(state(review("COMMENT", false)).as_deref(), Some("COMMENT"));
        let n = normalize(&review("APPROVED", false));
        assert_eq!(n.user.and_then(|u| u.id), Some(7));
        assert_eq!(n.commit_id.as_deref(), Some("abc"));
    }
}
