//! Forgejo の Issue ↔ タスクの同期。反映と書き戻しの本体は `crate::github::sync` にあり、
//! ここには Forgejo の API の呼び方（ページの大きさ・恒久エラーの判定）だけを置く。

use common::settings::ForgejoSettings;
use forge_core::Repository;
use forge_forgejo::{EditIssue, ForgejoError, Issue};
use sea_orm::{DatabaseConnection, TransactionTrait};

use crate::forge::integration::{ForgejoIntegration, Integration, hold_generation};
use crate::github::sync::{
    Freshness, IssueUpdate, SyncedContent, apply_issue, apply_issue_in, lock_issue,
};

use super::client::bot_client;

/// 1 ページの件数。Forgejo の既定の上限（`MAX_RESPONSE_ITEMS`）
pub const PER_PAGE: u32 = 50;

fn repository(row: &ForgejoIntegration) -> Repository {
    Repository::new(&row.repo_owner, &row.repo_name)
}

/// 番号が i32 を越える Issue はリンク表に入らないので `None`
pub fn issue_update(issue: &Issue) -> Option<IssueUpdate> {
    Some(IssueUpdate {
        number: i32::try_from(issue.number).ok()?,
        content: SyncedContent {
            title: issue.title.clone(),
            body: issue.body.clone(),
            closed: issue.state == "closed",
        },
        updated_at: issue.updated_at,
    })
}

/// リポジトリの Issue を全件取り込む（`type=issues` なので PR は返らない）。
/// 取り込みの途中で解除・繋ぎ直しがあれば、それ以降の Issue は書かない（世代の確認）。
pub async fn import_project(
    db: &DatabaseConnection,
    settings: &ForgejoSettings,
    row: &ForgejoIntegration,
) -> Result<usize, anyhow::Error> {
    let client = bot_client(settings, &row.host_url)?;
    let repo = repository(row);
    let integration = Integration::Forgejo(row.clone());

    let mut imported = 0usize;
    let mut page = 1u32;
    loop {
        let batch = client.list_issues(&repo, page, PER_PAGE).await?;
        for issue in batch.items.iter().filter_map(issue_update) {
            apply_issue(db, &integration, &issue).await?;
            imported += 1;
        }
        if !batch.has_next || batch.items.is_empty() {
            break;
        }
        page += 1;
    }
    Ok(imported)
}

/// `issues` の配信を受けて、Bot で Issue を取り直して反映する。
///
/// 配信の本文は使わない。Forgejo の 1 回の `PATCH` は題・本文・状態を順に更新して更新ごとに
/// 配信を出すので、配信の本文は途中の状態で、`updated_at` も同じ秒になる。連携行の共有ロック →
/// Issue のロック（書き戻しと同じ鍵）の中で取り直すので、取った内容はそれまでに反映したどれより
/// 新しく、水位と比べずに採る。取り直しの `403` / `404` は再試行しても直らないので警告して終える
pub async fn refresh_issue(
    db: &DatabaseConnection,
    settings: &ForgejoSettings,
    row: &ForgejoIntegration,
    number: i32,
) -> Result<(), anyhow::Error> {
    let txn = db.begin().await?;
    if !hold_generation(&txn, Some(row.id)).await? {
        return Ok(());
    }
    lock_issue(&txn, row.id, number).await?;
    let client = bot_client(settings, &row.host_url)?;
    let issue = match client.issue(&repository(row), i64::from(number)).await {
        Ok(issue) => issue,
        Err(error) => match error.status() {
            Some(status @ (403 | 404)) => {
                tracing::warn!(
                    project_id = %row.project_id,
                    number,
                    status,
                    "forgejo refused to return the issue; skipping the event"
                );
                return Ok(());
            }
            _ => return Err(error.into()),
        },
    };
    let Some(issue) = issue_update(&issue) else {
        return Ok(());
    };
    apply_issue_in(
        &txn,
        &Integration::Forgejo(row.clone()),
        &issue,
        Freshness::Current,
    )
    .await?;
    txn.commit().await?;
    Ok(())
}

/// 書き戻しの結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pushed {
    /// 書き込めた。応答が読めなかったときは `None`（ウォーターマークを据え置く）
    At(Option<chrono::DateTime<chrono::Utc>>),
    /// `403` / `404`。Bot の権限が外された・Issue が消えた。再試行しても直らない
    Rejected(u16),
}

/// Bot のトークンで Issue のタイトル・本文・開閉状態を書き戻す。
/// 恒久エラーは [`Pushed::Rejected`]、`5xx` と通信の失敗は `Err`（ジョブが再試行する）。
pub async fn edit_issue(
    settings: &ForgejoSettings,
    row: &ForgejoIntegration,
    number: i32,
    content: &SyncedContent,
) -> Result<Pushed, anyhow::Error> {
    let client = bot_client(settings, &row.host_url)?;
    let edit = EditIssue {
        title: Some(content.title.clone()),
        body: Some(content.body.clone()),
        state: Some(sea_orm::ActiveEnum::to_value(&content.github_state())),
    };
    match client
        .edit_issue(&repository(row), i64::from(number), &edit)
        .await
    {
        Ok(issue) => Ok(Pushed::At(Some(issue.updated_at))),
        Err(error) => match error.status() {
            Some(status @ (403 | 404)) => Ok(Pushed::Rejected(status)),
            // 書き込みは済んでいる。エラーにすると同じ内容を送り続ける
            _ if matches!(error, ForgejoError::Decode(_)) => {
                tracing::warn!(
                    %error,
                    project_id = %row.project_id,
                    number,
                    "forgejo issue was updated but the response could not be read; leaving the watermark as is"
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

    #[test]
    fn issue_update_maps_state_and_drops_numbers_out_of_range() {
        let issue: Issue = serde_json::from_value(serde_json::json!({
            "number": 3, "title": "t", "body": "", "state": "closed",
            "html_url": "https://example.org/o/r/issues/3",
            "updated_at": "2026-12-01T00:00:00Z",
        }))
        .unwrap();
        let update = issue_update(&issue).unwrap();
        assert_eq!(update.number, 3);
        assert!(update.content.closed);

        let huge = Issue {
            number: i64::from(i32::MAX) + 1,
            ..issue
        };
        assert_eq!(issue_update(&huge), None);
    }
}
