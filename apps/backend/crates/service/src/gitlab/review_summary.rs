//! GitLab の MR への要約の note と、Bot の変更の要求。
//!
//! 承認はしない。Bot の承認は必須の承認の数に数えられうるので、空のラウンドで承認の条件まで
//! 満たせてしまう。承認はレビュワー本人の名義に限るが、書き込める本人の token をまだ持たない。
//!
//! 変更の要求は、GitHub と同じ条件で Bot の名義で付け、片付けば外す（[`decide_bot_review`]）。
//! 本人の名義では出さない（TASK-752 で見送り）。Bot には本文の無い下書き 0 件の
//! `bulk_publish` で状態だけを付ける。

use common::cache::redis::RedisConnection;
use common::forge_repo::GITLAB_HOST;
use entity::forge_integrations;
use forge_gitlab::{GitlabClient, GitlabError, Note, ProjectRef, ReviewerState};
use sea_orm::{ColumnTrait, ConnectionTrait, DbErr, EntityTrait, QueryFilter, QuerySelect};
use uuid::Uuid;

use super::quick_actions::escape_note;

/// note の一覧の 1 ページの件数と、目印を探して読むページの上限（GitHub と同じ 500 件）。
const PER_PAGE: u32 = 100;
const MAX_NOTE_PAGES: u32 = 5;
/// reviewer の一覧を読むページの上限（1 ページ 100 件で、note と同じ 500 件）。
const MAX_REVIEWER_PAGES: u32 = 5;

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

/// 同じ GitLab の同じ MR を連携している**他の** task のプロジェクトが、この head に未解決の
/// High / Medium を持つか。返すのは有無だけで、他のプロジェクトの指摘は読み出さない。
///
/// Bot は GitLab のインスタンスで一人なので、変更の要求は MR にただ一つしか付かない。
/// 一方、要約は task のプロジェクトごとに判じる。プロジェクト A が付けた変更の要求を、指摘の
/// 無いプロジェクト B の要約が外さないよう、外す前にこれを確かめる。
///
/// 数えるのは、同じ `host_url`・`repo_id` の連携を持つ別のプロジェクトのうち、最新のラウンドが
/// この `head_sha` に出ているもの（そのプロジェクトの要約が付けるのも、この head のときだけ）。
/// 別のリポジトリ・別のホスト・別の head の指摘は数えない。件数の定義は
/// [`crate::reviews::blocking_count`] に任せ、SQL には書き写さない。
pub async fn other_project_blocks_at_head<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    host_url: &str,
    repo_id: i64,
    pr_number: i32,
    head_sha: &str,
) -> Result<bool, DbErr> {
    let others: Vec<(Uuid, String, String, String)> = forge_integrations::Entity::find()
        .filter(forge_integrations::Column::Host.eq(GITLAB_HOST))
        .filter(forge_integrations::Column::HostUrl.eq(host_url))
        .filter(forge_integrations::Column::RepoId.eq(repo_id))
        .filter(forge_integrations::Column::ProjectId.ne(project_id))
        .select_only()
        .column(forge_integrations::Column::ProjectId)
        .column(forge_integrations::Column::HostUrl)
        .column(forge_integrations::Column::RepoOwner)
        .column(forge_integrations::Column::RepoName)
        .into_tuple()
        .all(db)
        .await?;
    for (other, other_host_url, owner, name) in others {
        let repo = crate::reviews::RepoRef {
            integration_id: None,
            host: GITLAB_HOST.to_owned(),
            host_url: other_host_url,
            owner,
            name,
        };
        let latest = crate::reviews::latest_head_sha(db, other, &repo, pr_number).await?;
        if latest.as_deref() != Some(head_sha) {
            continue;
        }
        let counts = crate::reviews::severity_state_counts(db, other, &repo, pr_number).await?;
        if crate::reviews::blocking_count(&counts) > 0 {
            return Ok(true);
        }
    }
    Ok(false)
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
    /// reviewer が多く、上限のページまで読んでも Bot の状態が分からなかった。撃たない
    Unreadable,
}

const REQUESTED_CHANGES: &str = "requested_changes";

/// Bot の review の状態と、reviewer が一人も居ないか。GitLab は reviewer をページに分けて返すので、
/// Bot が見つかるか最後のページに届くまで読む。上限のページまでに決まらなければ `None`（読み切れぬ）。
async fn bot_state(
    client: &GitlabClient,
    project: &ProjectRef,
    target: &ReviewTarget,
) -> Result<Option<(Option<String>, bool)>, GitlabError> {
    let mut page = 1;
    let mut any = false;
    for _ in 0..MAX_REVIEWER_PAGES {
        let reviewers = client
            .list_merge_request_reviewers(project, i64::from(target.number), page, PER_PAGE)
            .await?;
        if let Some(bot) = reviewers
            .items
            .iter()
            .find(|reviewer| reviewer.user.id == target.bot_user_id)
        {
            return Ok(Some((Some(bot.state.clone()), false)));
        }
        any |= !reviewers.items.is_empty();
        match reviewers.next_page {
            Some(next) if next > page => page = next,
            _ => return Ok(Some((None, !any))),
        }
    }
    Ok(None)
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
    let Some((bot, no_reviewers)) = bot_state(client, &project, target).await? else {
        return Ok(ReviewStateOutcome::Unreadable);
    };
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
    let Some((after, _)) = bot_state(client, &project, target).await? else {
        return Ok(ReviewStateOutcome::Unreadable);
    };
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
    let Some((bot, _)) = bot_state(client, &project, target).await? else {
        return Ok(ReviewStateOutcome::Unreadable);
    };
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
    let Some((after, _)) = bot_state(client, &project, target).await? else {
        return Ok(ReviewStateOutcome::Unreadable);
    };
    Ok(if after.as_deref() == Some(REQUESTED_CHANGES) {
        ReviewStateOutcome::NotRecorded
    } else {
        ReviewStateOutcome::Cleared
    })
}

/// 撃ったのに GitLab が Bot の状態を変えなかった MR の head を覚えておく期間。
///
/// 切れても、次の要約で 1 度だけ撃ち直すだけで済む（記録が 1 件増える）。
pub const GAVE_UP_TTL_SECS: u64 = 7 * 24 * 60 * 60;

const KEY_GAVE_UP: &str = "gitlab:review_summary:gave_up:";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GiveUpKind {
    /// 変更の要求を付けに行った
    Request,
    /// 変更の要求を外しに行った
    Clear,
}

impl GiveUpKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Request => "request",
            Self::Clear => "clear",
        }
    }
}

/// 覚える単位。MR と、その時の head。head が進めば別の単位で、また 1 度だけ試す。
pub struct ReviewAttempt<'a> {
    pub project_id: Uuid,
    /// 連携先のリポジトリの鍵（ホストを含む。要約のジョブの印と同じもの）
    pub repo: &'a str,
    pub pr_number: i32,
    pub head_sha: &'a str,
}

fn gave_up_key(kind: GiveUpKind, attempt: &ReviewAttempt<'_>) -> String {
    format!(
        "{KEY_GAVE_UP}{}:{}:{}:{}:{}",
        kind.as_str(),
        attempt.project_id,
        attempt.repo,
        attempt.pr_number,
        attempt.head_sha
    )
}

/// この MR のこの head では、既に撃って付かなかった（諦めた）か。
pub async fn has_given_up(
    redis: &RedisConnection,
    kind: GiveUpKind,
    attempt: &ReviewAttempt<'_>,
) -> Result<bool, anyhow::Error> {
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire: {e}"))?;
    let found: i64 = redis::cmd("EXISTS")
        .arg(gave_up_key(kind, attempt))
        .query_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis EXISTS gitlab review state gave up: {e}"))?;
    Ok(found > 0)
}

/// この MR のこの head では諦めた、と覚える（[`GAVE_UP_TTL_SECS`] の間）。
pub async fn give_up(
    redis: &RedisConnection,
    kind: GiveUpKind,
    attempt: &ReviewAttempt<'_>,
) -> Result<(), anyhow::Error> {
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire: {e}"))?;
    redis::cmd("SET")
        .arg(gave_up_key(kind, attempt))
        .arg("1")
        .arg("EX")
        .arg(GAVE_UP_TTL_SECS)
        .query_async::<()>(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis SET gitlab review state gave up: {e}"))?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotReviewResult {
    /// 何もしなかった
    NoAction,
    /// 前に撃って付かなかった head なので、撃たなかった
    GaveUpEarlier,
    /// 覚えを読めなかったので、撃たなかった（撃たぬ側に倒す）
    MemoryUnavailable,
    Done(ReviewStateOutcome),
}

/// 決めた通りに Bot の review の状態を変える。同じ MR の同じ head では、撃って付かなかったら
/// 二度と撃たない。
///
/// GitLab は、Bot に MR を承認する権限が無いと `requested_changes` を `reviewed` に落とし
/// （GitLab v19.6.0-ee の `update_reviewer_state_service.rb`）、撃つたびに MR へ記録を積む。
/// 付かないままでは次の要約のたびに撃ち直してしまうので、付かなかった head を Redis に覚える。
/// 覚えを読めない時は撃たない。
pub async fn apply_bot_review(
    client: &GitlabClient,
    redis: &RedisConnection,
    attempt: &ReviewAttempt<'_>,
    target: &ReviewTarget,
    decision: BotReview,
) -> Result<BotReviewResult, GitlabError> {
    let kind = match decision {
        BotReview::Leave => return Ok(BotReviewResult::NoAction),
        BotReview::RequestChanges => GiveUpKind::Request,
        BotReview::ClearRequest => GiveUpKind::Clear,
    };
    match has_given_up(redis, kind, attempt).await {
        Ok(true) => return Ok(BotReviewResult::GaveUpEarlier),
        Ok(false) => {}
        Err(_) => return Ok(BotReviewResult::MemoryUnavailable),
    }
    let outcome = match kind {
        GiveUpKind::Request => request_changes(client, target).await?,
        GiveUpKind::Clear => clear_request(client, target).await?,
    };
    if outcome == ReviewStateOutcome::NotRecorded && give_up(redis, kind, attempt).await.is_err() {
        tracing::warn!(
            project_id = %attempt.project_id,
            pr = attempt.pr_number,
            "could not remember that gitlab did not change the bot's review state"
        );
    }
    Ok(BotReviewResult::Done(outcome))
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
