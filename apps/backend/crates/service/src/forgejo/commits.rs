//! push で切り詰められたコミット・PR のコミット一覧・PR の現在の状態を Forgejo から取る。

use forge_core::Repository;
use forge_forgejo::{Commit, ForgejoClient, ForgejoError};

use crate::forge::events::{ForgeCommit, ForgeRepo};
use crate::forge::pull_request_commits::PullRequestCommitsPage;
use crate::forge::pull_requests::{HostUnavailable, PullRequestSnapshot};

/// 1 ページの件数（Forgejo の既定の上限）。
const PAGE_LIMIT: u32 = 50;

fn repository(repo: &ForgeRepo) -> Repository {
    Repository::new(&repo.repo_owner, &repo.repo_name)
}

fn forge_commit(commit: Commit) -> ForgeCommit {
    ForgeCommit {
        sha: commit.sha.to_ascii_lowercase(),
        message: commit.commit.message,
        author_handle: commit.author.map(|user| user.login).unwrap_or_default(),
        author_name: commit.commit.author.name,
        committed_at: commit.commit.author.date,
        html_url: commit.html_url,
    }
}

/// `429`・`5xx`・通信の失敗を [`HostUnavailable`] にする。
fn host_failure(e: ForgejoError) -> anyhow::Error {
    let temporary = matches!(e, ForgejoError::Transport(_))
        || e.status()
            .is_some_and(|status| status == 429 || status >= 500);
    if !temporary {
        return e.into();
    }
    // Forgejo のクライアントは応答のヘッダーを渡さないので、待つ時間は分からない
    HostUnavailable {
        reason: e.to_string(),
        retry_after: None,
    }
    .into()
}

/// 取り直しの 1 ページ分。
#[derive(Debug)]
pub struct PushCommitsPage {
    pub commits: Vec<ForgeCommit>,
    /// 続きがあるなら次に読むページ
    pub next_page: Option<u32>,
    /// Forgejo が比較の一覧を切り詰めていて、取りこぼしがある
    pub host_limit_reached: bool,
    /// 取りこぼした件数（`host_limit_reached` のとき）
    pub missing: i64,
}

/// 切り詰められた push の差分を取り直す。
///
/// `before` があれば `compare` を 1 回呼んで、返ったコミットを全部使う（ページングは無い）。
/// Forgejo が切り詰めたら `host_limit_reached` で返す（`after` の履歴を `before` まで辿る代替はしない。
/// マージを含む履歴では push 前のコミットが混ざる）。`before` が消えている（force push）と
/// `compare` は `404` で、取り直せないので `Ok(None)`。`before` が無い（ブランチを作った push）
/// ときは `after` から履歴の 1 ページ目（直近 `PAGE_LIMIT` 件）だけを読む。続きを辿ると、ブランチを
/// 作るたびに連携前の履歴まで根元まで読むことになるため。
pub async fn fetch_push_commits_page(
    client: &ForgejoClient,
    repo: &ForgeRepo,
    before: Option<&str>,
    after: &str,
    page: u32,
) -> Result<Option<PushCommitsPage>, anyhow::Error> {
    let target = repository(repo);
    match before {
        Some(before) => match client.compare(&target, before, after).await {
            Ok(comparison) => {
                let missing = comparison.total_commits - comparison.commits.len() as i64;
                Ok(Some(PushCommitsPage {
                    commits: comparison.commits.into_iter().map(forge_commit).collect(),
                    next_page: None,
                    host_limit_reached: missing > 0,
                    missing: missing.max(0),
                }))
            }
            Err(e) if e.status() == Some(404) => Ok(None),
            Err(e) => Err(e.into()),
        },
        None => {
            let fetched = client
                .list_commits(&target, after, page, PAGE_LIMIT)
                .await?;
            Ok(Some(PushCommitsPage {
                next_page: None,
                commits: fetched.items.into_iter().map(forge_commit).collect(),
                host_limit_reached: fetched.has_next,
                missing: 0,
            }))
        }
    }
}

/// PR のコミット一覧を 1 ページ取る。
pub async fn fetch_pull_request_commits_page(
    client: &ForgejoClient,
    repo: &ForgeRepo,
    number: i32,
    page: u32,
) -> Result<PullRequestCommitsPage, anyhow::Error> {
    let fetched = client
        .list_pull_request_commits(&repository(repo), i64::from(number), page, PAGE_LIMIT)
        .await
        .map_err(host_failure)?;
    Ok(PullRequestCommitsPage {
        next_page: (fetched.has_next && !fetched.items.is_empty()).then_some(page + 1),
        commits: fetched.items.into_iter().map(forge_commit).collect(),
        host_limit_reached: false,
    })
}

/// PR の現在の状態（同じ秒の更新で、どちらが後か決められないときに取り直す）。
pub async fn fetch_pull_request(
    client: &ForgejoClient,
    repo: &ForgeRepo,
    number: i32,
) -> Result<PullRequestSnapshot, anyhow::Error> {
    let pr = client
        .pull_request(&repository(repo), i64::from(number))
        .await
        .map_err(host_failure)?;
    Ok(super::webhook_events::snapshot(pr))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_failure_marks_only_the_temporary_ones() {
        for (status, temporary) in [
            (500, true),
            (503, true),
            (429, true),
            (401, false),
            (404, false),
        ] {
            let error = host_failure(ForgejoError::Status {
                status,
                body: String::new(),
            });
            assert_eq!(error.is::<HostUnavailable>(), temporary, "{status}");
        }
    }
}
