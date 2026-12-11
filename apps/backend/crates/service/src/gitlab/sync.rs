//! GitLab の Issue ↔ タスクの同期。反映と書き戻しの本体は `crate::github::sync` にあり、
//! ここには GitLab の API の呼び方と、GitLab だけの扱い（機密・work item）を置く。
//! 書き戻す字は [`super::quick_actions`] を通す。
//!
//! 扱うのは Issue（`issue_type = issue`）で、機密でないものだけ。機密かどうかは、取り込み・
//! 配信後の取り直し・書き戻しの直前の、どの経路でも API が返す今の値で確かめる。一度取り込んだ
//! Issue が機密になったら、結びは残して何も読み書きしない（機密を外せば同期が再開する）。

use common::settings::GitlabIntegrationSettings;
use forge_gitlab::{EditIssue, GitlabError, Issue, ProjectRef};
use sea_orm::{DatabaseConnection, TransactionTrait};

use crate::forge::integration::{GitlabIntegration, Integration, hold_generation};
use crate::github::sync::{
    Freshness, IssueUpdate, SyncedContent, apply_issue, apply_issue_in, lock_issue,
};

use super::client::bot_client;
use super::quick_actions::{escape_body, single_line, unescape_body};

/// 1 ページの件数（GitLab の上限）。
const PER_PAGE: u32 = 100;

/// 同期してよい Issue か。機密と、Task・Incident などの work item は扱わない。
fn is_syncable(issue: &Issue) -> bool {
    !issue.confidential && issue.issue_type.as_deref() == Some("issue")
}

/// 同期しない Issue と、番号が i32 を越える Issue は `None`。番号は `iid`。
pub fn issue_update(issue: &Issue) -> Option<IssueUpdate> {
    if !is_syncable(issue) {
        return None;
    }
    Some(IssueUpdate {
        number: i32::try_from(issue.iid).ok()?,
        content: SyncedContent {
            title: issue.title.clone(),
            body: unescape_body(issue.description.as_deref().unwrap_or_default()),
            closed: issue.state == "closed",
        },
        updated_at: issue.updated_at,
    })
}

/// プロジェクトの Issue を全件取り込む。取り込みの途中で解除・繋ぎ直しがあれば、
/// それ以降の Issue は書かない（世代の確認）。
pub async fn import_project(
    db: &DatabaseConnection,
    settings: &GitlabIntegrationSettings,
    row: &GitlabIntegration,
) -> Result<usize, anyhow::Error> {
    let client = bot_client(settings, &row.host_url)?;
    let project = ProjectRef::Id(row.repo_id);
    let integration = Integration::Gitlab(row.clone());

    let mut imported = 0usize;
    let mut page = 1u32;
    loop {
        let batch = client.list_issues(&project, page, PER_PAGE).await?;
        for issue in batch.items.iter().filter_map(issue_update) {
            apply_issue(db, &integration, &issue).await?;
            imported += 1;
        }
        match batch.next_page {
            Some(next) if next > page => page = next,
            _ => break,
        }
    }
    Ok(imported)
}

/// Issue の配信を受けて、Bot で Issue を取り直して反映する。配信の本文は使わない。
///
/// 連携行の共有ロック → Issue のロック（書き戻しと同じ鍵）の中で取り直すので、取った内容は
/// それまでに反映したどれより新しく、水位と比べずに採る。`403` / `404` は再試行しても直らないので
/// 警告して終え、`429` と `5xx` はジョブの再試行に任せる。
pub async fn refresh_issue(
    db: &DatabaseConnection,
    settings: &GitlabIntegrationSettings,
    row: &GitlabIntegration,
    number: i32,
) -> Result<(), anyhow::Error> {
    let txn = db.begin().await?;
    if !hold_generation(&txn, Some(row.id)).await? {
        return Ok(());
    }
    lock_issue(&txn, row.id, number).await?;
    let client = bot_client(settings, &row.host_url)?;
    let issue = match client
        .issue(&ProjectRef::Id(row.repo_id), i64::from(number))
        .await
    {
        Ok(issue) => issue,
        Err(error) => match error.status() {
            Some(status @ (403 | 404)) => {
                tracing::warn!(
                    project_id = %row.project_id,
                    number,
                    status,
                    "gitlab refused to return the issue; skipping the event"
                );
                return Ok(());
            }
            _ => return Err(error.into()),
        },
    };
    let Some(issue) = issue_update(&issue) else {
        tracing::info!(
            project_id = %row.project_id,
            number,
            "gitlab issue is confidential or not an issue; skipping the event"
        );
        return Ok(());
    };
    apply_issue_in(
        &txn,
        &Integration::Gitlab(row.clone()),
        &issue,
        Freshness::Current,
    )
    .await?;
    txn.commit().await?;
    Ok(())
}

/// タスクの内容を、書き戻した後に GitLab から読み戻る形にする。
///
/// GitLab は題の前後の空白を落とし（`StripAttribute`）、説明の `\r` を消して末尾の空白を落とす
/// （`Gitlab::QuickActions::Extractor`）。題は 1 行にし、本文の改行と制御文字は
/// [`escape_body`] と同じく整える。
pub fn as_stored(content: &SyncedContent) -> SyncedContent {
    SyncedContent {
        title: single_line(&content.title).trim_matches(' ').to_owned(),
        body: unescape_body(&escape_body(&content.body))
            .trim_end_matches([' ', '\t', '\n'])
            .to_owned(),
        closed: content.closed,
    }
}

/// 書き戻しの結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pushed {
    /// 書き込めた。応答が読めなかったときは `None`（ウォーターマークを据え置く）
    At(Option<chrono::DateTime<chrono::Utc>>),
    /// `403` / `404`。Bot の権限が外された・Issue が消えた。再試行しても直らない
    Rejected(u16),
    /// 機密になった（か work item に変わった）ので書かない
    Withheld,
}

/// Bot のトークンで Issue の題・本文・開閉を書き戻す。書く直前に Issue を取り直し、
/// 同期しない Issue には書かない。恒久エラーは [`Pushed::Rejected`]、`429`・`5xx`・通信の
/// 失敗は `Err`（ジョブが再試行する）。
pub async fn edit_issue(
    settings: &GitlabIntegrationSettings,
    row: &GitlabIntegration,
    number: i32,
    content: &SyncedContent,
) -> Result<Pushed, anyhow::Error> {
    let client = bot_client(settings, &row.host_url)?;
    let project = ProjectRef::Id(row.repo_id);
    match client.issue(&project, i64::from(number)).await {
        Ok(issue) if !is_syncable(&issue) => return Ok(Pushed::Withheld),
        Ok(_) => {}
        Err(error) => {
            return match error.status() {
                Some(status @ (403 | 404)) => Ok(Pushed::Rejected(status)),
                _ => Err(error.into()),
            };
        }
    }
    let edit = EditIssue {
        title: Some(single_line(&content.title)),
        description: Some(escape_body(&content.body)),
        state_event: Some(if content.closed { "close" } else { "reopen" }.to_owned()),
        labels: None,
    };
    match client.edit_issue(&project, i64::from(number), &edit).await {
        Ok(issue) => Ok(Pushed::At(Some(issue.updated_at))),
        Err(error) => match error.status() {
            Some(status @ (403 | 404)) => Ok(Pushed::Rejected(status)),
            // 書き込みは済んでいる。エラーにすると同じ内容を送り続ける
            _ if matches!(error, GitlabError::Decode(_)) => {
                tracing::warn!(
                    %error,
                    project_id = %row.project_id,
                    number,
                    "gitlab issue was updated but the response could not be read; leaving the watermark as is"
                );
                Ok(Pushed::At(None))
            }
            _ => Err(error.into()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn issue(extra: serde_json::Value) -> Issue {
        let mut value = json!({
            "id": 9001, "iid": 12, "project_id": 7, "title": "t", "description": null,
            "state": "closed", "labels": ["a::b"], "confidential": false, "issue_type": "issue",
            "web_url": "https://gitlab.example.com/g/p/-/issues/12",
            "updated_at": "2026-12-01T00:00:00Z",
        });
        for (key, v) in extra.as_object().unwrap() {
            value[key] = v.clone();
        }
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn as_stored_is_what_gitlab_reads_back() {
        let content = SyncedContent {
            title: " 題\r\n/close \n".into(),
            body: "  一行目\r\n/close \r\n\\/reopen\r\n\u{0}\r\n \t\n".into(),
            closed: true,
        };
        let stored = as_stored(&content);
        assert_eq!(stored.title, "題  /close");
        assert_eq!(stored.body, "  一行目\n/close \n\\/reopen");
        assert!(stored.closed);
        assert_eq!(as_stored(&stored), stored);
        // 送る字（逃がした本文）を読み戻すと同じになる
        assert_eq!(unescape_body(&escape_body(&stored.body)), stored.body);
    }

    #[test]
    fn issue_update_uses_iid_and_skips_confidential_and_work_items() {
        let update = issue_update(&issue(json!({}))).unwrap();
        assert_eq!(update.number, 12);
        assert_eq!(update.content.body, "");
        assert!(update.content.closed);

        for skipped in [
            json!({ "confidential": true }),
            json!({ "issue_type": "task" }),
            json!({ "issue_type": "incident" }),
            json!({ "issue_type": "test_case" }),
            json!({ "issue_type": null }),
            json!({ "iid": i64::from(i32::MAX) + 1 }),
        ] {
            assert_eq!(issue_update(&issue(skipped.clone())), None, "{skipped}");
        }
    }
}
