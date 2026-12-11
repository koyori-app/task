//! 切り詰められた push のコミットと、MR のコミット一覧を GitLab から取る。

use forge_gitlab::{Commit, GitlabClient, GitlabError, ProjectRef};

use crate::forge::events::ForgeCommit;
use crate::forge::pull_request_commits::PullRequestCommitsPage;

/// 取り直しで使うコミットの上限（超えれば新しい方を残す）。GitHub の push の上限と同じ。
const MAX_PUSH_COMMITS: usize = 2048;
/// 比較の応答の本文の上限。応答は差分も含むので、コミットが少なくても超えうる。
const MAX_COMPARE_BYTES: usize = 16 * 1024 * 1024;
/// MR のコミット一覧の 1 ページの件数（GitLab の上限）。
const PER_PAGE: u32 = 100;

fn forge_commit(commit: Commit) -> ForgeCommit {
    ForgeCommit {
        sha: commit.id.to_ascii_lowercase(),
        message: commit.message,
        // 応答に GitLab の利用者は無い
        author_handle: String::new(),
        author_name: commit.author_name,
        committed_at: commit.authored_date,
        html_url: commit.web_url,
    }
}

/// 取り直しの結果。
#[derive(Debug)]
pub enum PushCommits {
    /// 取れた（古い順）。`missing` は上限で落とした古いコミットの数
    Fetched {
        commits: Vec<ForgeCommit>,
        missing: i64,
    },
    /// 取り直せない。撃ち直しても直らないので、配信に載っていた分で終える
    Unavailable(&'static str),
}

/// 切り詰められた push の差分を 1 回の比較で取り直す。
///
/// `before` が無い（ブランチを作った push）ときは、既定のブランチとの比較で、そのブランチだけの
/// コミットを取る。比較の起点が無いか、応答が上限を超えるときは [`PushCommits::Unavailable`]。
pub async fn fetch_push_commits(
    client: &GitlabClient,
    repo_id: i64,
    branch: &str,
    before: Option<&str>,
    after: &str,
) -> Result<PushCommits, GitlabError> {
    let project = ProjectRef::Id(repo_id);
    let default_branch;
    let from = match before {
        Some(before) => before,
        None => {
            default_branch = client.project(&project).await?.default_branch;
            match default_branch.as_deref() {
                Some(default) if default != branch => default,
                _ => return Ok(PushCommits::Unavailable("no base to compare a new branch")),
            }
        }
    };
    match client
        .compare(
            &project,
            from,
            after,
            false,
            MAX_PUSH_COMMITS,
            MAX_COMPARE_BYTES,
        )
        .await
    {
        Ok(comparison) => Ok(PushCommits::Fetched {
            missing: comparison.total_commits - comparison.commits.len() as i64,
            commits: comparison.commits.into_iter().map(forge_commit).collect(),
        }),
        // force push で `before` が消えている
        Err(error) if error.status() == Some(404) => {
            Ok(PushCommits::Unavailable("the compare base is gone"))
        }
        Err(GitlabError::TooLarge { .. }) => Ok(PushCommits::Unavailable(
            "the compare response is too large",
        )),
        Err(error) => Err(error),
    }
}

/// MR のコミット一覧を 1 ページ取る（新しい順）。
pub async fn fetch_merge_request_commits_page(
    client: &GitlabClient,
    repo_id: i64,
    number: i32,
    page: u32,
) -> Result<PullRequestCommitsPage, GitlabError> {
    let fetched = client
        .list_merge_request_commits(&ProjectRef::Id(repo_id), i64::from(number), page, PER_PAGE)
        .await?;
    Ok(PullRequestCommitsPage {
        next_page: fetched.next_page,
        commits: fetched.items.into_iter().map(forge_commit).collect(),
        host_limit_reached: false,
    })
}
