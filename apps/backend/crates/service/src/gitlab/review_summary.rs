//! GitLab の MR への要約の note と、Bot の変更の要求。
//!
//! 承認はしない。Bot の承認は必須の承認の数に数えられうるので、空のラウンドで承認の条件まで
//! 満たせてしまう。承認はレビュワー本人の名義に限るが、書き込める本人の token をまだ持たない。
//!
//! 変更の要求は、GitHub と同じ条件で Bot の名義で付け、片付けば外す（[`decide_bot_review`]）。
//! 本人の名義では出さない（TASK-752 で見送り）。Bot には本文の無い下書き 0 件の
//! `bulk_publish` で状態だけを付ける。

use forge_gitlab::{GitlabClient, GitlabError, Note, ProjectRef, ReviewerState};

use super::quick_actions::escape_note;

/// note の一覧の 1 ページの件数と、目印を探して読むページの上限（GitHub と同じ 500 件）。
const PER_PAGE: u32 = 100;
const MAX_NOTE_PAGES: u32 = 5;

/// 要約の note の投稿先と本文。
pub struct SummaryNote<'a> {
    pub repo_id: i64,
    /// MR の iid
    pub number: i32,
    /// 自分の note を見分ける印
    pub marker: &'a str,
    /// Bot の利用者 id。印は誰でも書けるので、作成者もこれで確かめる
    pub bot_user_id: i64,
    /// 前回投稿した note の控え。あれば探索を飛ばす
    pub known_note_id: Option<i64>,
    pub body: &'a str,
}

async fn find_note(
    client: &GitlabClient,
    project: &ProjectRef,
    target: &SummaryNote<'_>,
) -> Result<Option<i64>, GitlabError> {
    let mut page = 1;
    for _ in 0..MAX_NOTE_PAGES {
        let notes = client
            .list_merge_request_notes(project, i64::from(target.number), page, PER_PAGE)
            .await?;
        let own = |note: &&Note| {
            !note.system
                && note.author.id == target.bot_user_id
                && note.body.contains(target.marker)
        };
        if let Some(note) = notes.items.iter().find(own) {
            return Ok(Some(note.id));
        }
        match notes.next_page {
            Some(next) if next > page => page = next,
            _ => break,
        }
    }
    Ok(None)
}

/// 要約の note を作るか、既にあれば同じ note を編集する。戻り値は使った note の id。
///
/// 本文はここで [`escape_note`] を通す（GitLab は note の quick action も実行し、`@` は通知になる）。
/// 控えの note の編集が `404` のときだけ作り直す。
pub async fn upsert_summary_note(
    client: &GitlabClient,
    target: &SummaryNote<'_>,
) -> Result<i64, GitlabError> {
    let project = ProjectRef::Id(target.repo_id);
    let number = i64::from(target.number);
    let body = escape_note(target.body);
    let existing = match target.known_note_id {
        Some(id) => Some(id),
        None => find_note(client, &project, target).await?,
    };
    if let Some(note_id) = existing {
        match client
            .edit_merge_request_note(&project, number, note_id, &body)
            .await
        {
            Ok(_) => return Ok(note_id),
            Err(e) if e.status() == Some(404) => {
                tracing::info!(
                    note_id,
                    mr = number,
                    "summary note is gone; creating a new one"
                );
            }
            Err(e) => return Err(e),
        }
    }
    Ok(client
        .create_merge_request_note(&project, number, &body)
        .await?
        .id)
}

/// 要約の結果に合わせて、Bot の review の状態をどうするか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotReview {
    /// 変更の要求を付ける
    RequestChanges,
    /// Bot が付けた変更の要求を外す
    ClearRequest,
    /// 何もしない
    Leave,
}

/// MR が open で、マージ可なら外し、head が新しく High / Medium の未解決があれば付ける。
///
/// GitHub の変更の要求の条件（要約のジョブの `snapshot.blocking > 0` と head の鮮度）と同じ。
/// head が古いときや、PR が閉じているときは何もしない。
pub fn decide_bot_review(
    open: bool,
    merge_ready: bool,
    blocking: u64,
    head_is_fresh: Option<bool>,
) -> BotReview {
    if !open {
        BotReview::Leave
    } else if merge_ready {
        BotReview::ClearRequest
    } else if blocking > 0 && head_is_fresh == Some(true) {
        BotReview::RequestChanges
    } else {
        BotReview::Leave
    }
}

/// Bot の review の状態を変える MR と、Bot の利用者 id。
pub struct ReviewTarget {
    pub repo_id: i64,
    /// MR の iid
    pub number: i32,
    pub bot_user_id: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewStateOutcome {
    /// 付いた
    Requested,
    /// Bot の変更の要求が既にあるので、重ねなかった
    AlreadyRequested,
    /// 人の reviewer が居る。Bot は加われず状態も付かないので撃たなかった
    HumanReviewer,
    /// 撃ったが、GitLab が状態を変えなかった（古い版・席が埋まった・権限）
    NotRecorded,
    /// 外れた
    Cleared,
    /// 外す変更の要求が無かった
    NothingToClear,
}

const REQUESTED_CHANGES: &str = "requested_changes";

async fn bot_state(
    client: &GitlabClient,
    project: &ProjectRef,
    target: &ReviewTarget,
) -> Result<(Option<String>, bool), GitlabError> {
    let reviewers = client
        .list_merge_request_reviewers(project, i64::from(target.number))
        .await?;
    let bot = reviewers
        .iter()
        .find(|reviewer| reviewer.user.id == target.bot_user_id)
        .map(|reviewer| reviewer.state.clone());
    Ok((bot, reviewers.is_empty()))
}

/// Bot の名義で変更の要求を付ける。承認はしない。本文は送らない。
///
/// 下書き 0 件の `bulk_publish`（`reviewer_state=requested_changes`）で状態だけを付ける。
/// reviewer の一覧を先に読み、次のときは撃たない。
/// - Bot の変更の要求が既にある（重ねると system note が増える）
/// - 人の reviewer が居て Bot が居ない（実機では状態が付かず、system note だけが残った）
///
/// 撃った後にもう一度読み、付いたかを返す。
pub async fn request_changes(
    client: &GitlabClient,
    target: &ReviewTarget,
) -> Result<ReviewStateOutcome, GitlabError> {
    let project = ProjectRef::Id(target.repo_id);
    let (bot, no_reviewers) = bot_state(client, &project, target).await?;
    match bot.as_deref() {
        Some(REQUESTED_CHANGES) => return Ok(ReviewStateOutcome::AlreadyRequested),
        None if !no_reviewers => return Ok(ReviewStateOutcome::HumanReviewer),
        _ => {}
    }
    client
        .bulk_publish_draft_notes(
            &project,
            i64::from(target.number),
            Some(ReviewerState::RequestedChanges),
        )
        .await?;
    let (after, _) = bot_state(client, &project, target).await?;
    Ok(if after.as_deref() == Some(REQUESTED_CHANGES) {
        ReviewStateOutcome::Requested
    } else {
        ReviewStateOutcome::NotRecorded
    })
}

/// Bot が付けた変更の要求を外す（`reviewer_state=reviewed` で状態を戻す）。
///
/// Bot が変更の要求を付けているときだけ撃つ。Bot は reviewer のまま残す。
pub async fn clear_request(
    client: &GitlabClient,
    target: &ReviewTarget,
) -> Result<ReviewStateOutcome, GitlabError> {
    let project = ProjectRef::Id(target.repo_id);
    let (bot, _) = bot_state(client, &project, target).await?;
    if bot.as_deref() != Some(REQUESTED_CHANGES) {
        return Ok(ReviewStateOutcome::NothingToClear);
    }
    client
        .bulk_publish_draft_notes(
            &project,
            i64::from(target.number),
            Some(ReviewerState::Reviewed),
        )
        .await?;
    let (after, _) = bot_state(client, &project, target).await?;
    Ok(if after.as_deref() == Some(REQUESTED_CHANGES) {
        ReviewStateOutcome::NotRecorded
    } else {
        ReviewStateOutcome::Cleared
    })
}

/// 撃ち直せば直りうる失敗（`429`・`5xx`・通信）。
pub fn is_transient(error: &GitlabError) -> bool {
    match error.status() {
        Some(status) => status == 429 || status >= 500,
        None => matches!(error, GitlabError::Transport(_)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_only_for_an_open_fresh_mr_with_blocking_findings() {
        use BotReview::{ClearRequest, Leave, RequestChanges};
        // open, merge_ready, blocking, fresh
        assert_eq!(
            decide_bot_review(true, false, 1, Some(true)),
            RequestChanges
        );
        assert_eq!(decide_bot_review(true, true, 0, Some(true)), ClearRequest);
        // 閉じた MR・古い head・確かめられぬ head では動かさない
        assert_eq!(decide_bot_review(false, false, 1, Some(true)), Leave);
        assert_eq!(decide_bot_review(false, true, 0, Some(true)), Leave);
        assert_eq!(decide_bot_review(true, false, 1, Some(false)), Leave);
        assert_eq!(decide_bot_review(true, false, 1, None), Leave);
        // 指摘が無いが、マージ可でもない（再レビュー待ち・head が古い）ときは触らない
        assert_eq!(decide_bot_review(true, false, 0, Some(true)), Leave);
        assert_eq!(decide_bot_review(true, false, 0, Some(false)), Leave);
    }
}
