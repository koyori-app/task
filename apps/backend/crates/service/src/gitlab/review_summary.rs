//! GitLab の MR への要約の note。
//!
//! GitLab へ出すのは要約の note だけで、承認も取り消しもしない。Bot の承認は必須の承認の数に
//! 数えられうるので、空のラウンドで承認の条件まで満たせてしまう。承認はレビュワー本人の名義に
//! 限るが、書き込める本人の token をまだ持たない。

use forge_gitlab::{GitlabClient, GitlabError, Note, ProjectRef};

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

/// 撃ち直せば直りうる失敗（`429`・`5xx`・通信）。
pub fn is_transient(error: &GitlabError) -> bool {
    match error.status() {
        Some(status) => status == 429 || status >= 500,
        None => matches!(error, GitlabError::Transport(_)),
    }
}
