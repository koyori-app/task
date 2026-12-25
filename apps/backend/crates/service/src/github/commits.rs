//! 切り詰められた push のコミットと、PR のコミット一覧を REST で取る。
//!
//! `forge-github` は GitHub App のインストール周りを扱うクレートで、コミット API は
//! 持たない。push のリンクというこのアプリ固有の用途にしか使わないため、`issues.rs` と
//! 同じくこちら側に置いている。
//!
//! 取り直しは 1 回につき 1 ページだけ行う。1 回で全部読もうとすると、極端に大きな push で
//! ページ上限に当たり続け、ジョブを何度再試行しても同じ場所で失敗して進まない。

use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use reqwest::{Client, Method, StatusCode, header::HeaderMap};
use sea_orm::{DatabaseConnection, prelude::Uuid};
use serde::Deserialize;

use common::settings::GithubAppSettings;

use super::client::{api_base, installation_token_for_host_call, is_rate_limited, retry_after};
use super::sync::installation_token;
use crate::forge::events::{ForgeCommit, ForgeRepo};
use crate::forge::pull_request_commits::PullRequestCommitsPage;
use crate::forge::pull_requests::HostUnavailable;

const USER_AGENT: &str = "task-backend";
const API_VERSION: &str = "2022-11-28";

/// 1 ページあたりの取得件数（GitHub の上限）。
pub const PER_PAGE: u32 = 100;

#[derive(Debug, Deserialize)]
struct CommitItem {
    sha: String,
    html_url: String,
    commit: CommitBody,
    /// git の author が GitHub アカウントに結び付いているときだけ入る
    #[serde(default)]
    author: Option<CommitUser>,
}

#[derive(Debug, Deserialize)]
struct CommitBody {
    message: String,
    author: CommitBodyAuthor,
}

#[derive(Debug, Deserialize)]
struct CommitBodyAuthor {
    name: String,
    date: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
struct CommitUser {
    login: String,
}

/// `GET /repos/{owner}/{repo}/compare/{before}...{after}` の応答（使う分だけ）。
#[derive(Debug, Deserialize)]
struct CompareResponse {
    /// 比較に含まれるコミットの総数。ページングの終端判定に使う
    total_commits: u32,
    commits: Vec<CommitItem>,
}

impl From<CommitItem> for ForgeCommit {
    fn from(item: CommitItem) -> Self {
        ForgeCommit {
            sha: item.sha.to_ascii_lowercase(),
            message: item.commit.message,
            author_handle: item.author.map(|user| user.login).unwrap_or_default(),
            author_name: item.commit.author.name,
            committed_at: item.commit.author.date,
            html_url: item.html_url,
        }
    }
}

/// 取り直しの 1 ページ分。
#[derive(Debug)]
pub struct BackfillPage {
    pub commits: Vec<ForgeCommit>,
    /// 続きがあるなら次に読むページ
    pub next_page: Option<u32>,
}

/// 取り直す範囲（正規化イベントとジョブの続きから決まる）。
#[derive(Debug, Clone, Copy)]
pub struct PushRange<'a> {
    pub repo: &'a ForgeRepo,
    /// 比較の起点。ブランチを作った push では `None`
    pub before: Option<&'a str>,
    pub after: &'a str,
    pub page: u32,
}

pub(super) fn request(
    http: &Client,
    method: Method,
    url: &str,
    token: &str,
) -> reqwest::RequestBuilder {
    http.request(method, url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", API_VERSION)
        .header("User-Agent", USER_AGENT)
}

/// 失敗の表示の文言（`{context} failed: {status}: ...`）は、`user_installations` が状態コードを読む。
pub(super) async fn get_json<T: serde::de::DeserializeOwned>(
    http: &Client,
    token: &str,
    url: &str,
    context: &str,
) -> Result<T, anyhow::Error> {
    let unreachable = |e: reqwest::Error| HostUnavailable {
        reason: e.to_string(),
        retry_after: None,
    };
    let res = request(http, Method::GET, url, token)
        .send()
        .await
        .map_err(unreachable)?;
    let status = res.status();
    if !status.is_success() {
        let headers = res.headers().clone();
        let body = res.text().await;
        let now_unix = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        return Err(status_failure(
            context,
            status,
            &headers,
            body.as_deref().ok(),
            now_unix,
        ));
    }
    // 途中で切れた本文（通信の失敗）と、型に合わない本文（直らない失敗）を分けるために先に読み切る
    let body = res.bytes().await.map_err(unreachable)?;
    Ok(serde_json::from_slice(&body)?)
}

/// 成功でない応答のエラー。`429`・`5xx`・レート制限の `403` は [`HostUnavailable`] にする。
///
/// `body` は読めなかったら `None`。本文を読めなかった `403` は、レート制限かもしれないので
/// 直らない失敗と決めない。
fn status_failure(
    context: &str,
    status: StatusCode,
    headers: &HeaderMap,
    body: Option<&str>,
    now_unix: u64,
) -> anyhow::Error {
    let reason = format!("{context} failed: {status}: {}", body.unwrap_or_default());
    let temporary = match status.as_u16() {
        403 => body.is_none_or(|body| is_rate_limited(headers, body)),
        code => code == 429 || code >= 500,
    };
    if !temporary {
        return anyhow::anyhow!(reason);
    }
    HostUnavailable {
        reason,
        retry_after: retry_after(status, headers, now_unix),
    }
    .into()
}

/// `before...after` の差分を 1 ページ取る。
///
/// push で増えたコミットはこの比較そのもの。`after` からの履歴を辿ると、マージを含む
/// 履歴では別の親から辿れる push 前のコミットまで混ざる（日付順に並ぶため、受信済みの
/// 最新コミットより先に出てくることがある）。
async fn compare_page(
    http: &Client,
    token: &str,
    owner: &str,
    repo: &str,
    before: &str,
    after: &str,
    page: u32,
) -> Result<BackfillPage, anyhow::Error> {
    let url = format!(
        "{}/repos/{owner}/{repo}/compare/{before}...{after}?per_page={PER_PAGE}&page={page}",
        api_base()
    );
    let body: CompareResponse = get_json(http, token, &url, "compare commits").await?;

    let fetched = body.commits.len() as u32;
    let next_page = (fetched > 0 && page * PER_PAGE < body.total_commits).then_some(page + 1);
    Ok(BackfillPage {
        commits: body.commits.into_iter().map(ForgeCommit::from).collect(),
        next_page,
    })
}

/// `after` から履歴を 1 ページ辿る（新しい順）。
///
/// ブランチを作った push には比較の起点が無いので、こちらで辿る。
///
/// ponytail: 走査はルートまで行く。1 回 1 ページなので詰まらないが、ジョブ数は履歴の
/// 長さに比例する。既定ブランチとの比較で打ち切るなら、その分だけ実装を足す。
async fn history_page(
    http: &Client,
    token: &str,
    owner: &str,
    repo: &str,
    after: &str,
    page: u32,
) -> Result<BackfillPage, anyhow::Error> {
    let url = format!(
        "{}/repos/{owner}/{repo}/commits?sha={after}&per_page={PER_PAGE}&page={page}",
        api_base()
    );
    let items: Vec<CommitItem> = get_json(http, token, &url, "list commits").await?;

    let next_page = (items.len() as u32 == PER_PAGE).then_some(page + 1);
    Ok(BackfillPage {
        commits: items.into_iter().map(ForgeCommit::from).collect(),
        next_page,
    })
}

/// 切り詰められた push の差分コミットを 1 ページ取り直す。
pub async fn fetch_push_commits_page(
    db: &DatabaseConnection,
    http: &Client,
    settings: &GithubAppSettings,
    project_id: Uuid,
    range: PushRange<'_>,
) -> Result<BackfillPage, anyhow::Error> {
    let integration = crate::forge::integration::find_github_for_project(db, project_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("project {project_id} has no github integration"))?;
    let token = installation_token(http, settings, integration.installation_id).await?;

    let owner = &range.repo.repo_owner;
    let repo = &range.repo.repo_name;
    match range.before {
        Some(before) => {
            compare_page(http, &token, owner, repo, before, range.after, range.page).await
        }
        None => history_page(http, &token, owner, repo, range.after, range.page).await,
    }
}

/// GitHub の「PR のコミット一覧」が返す最大件数。これを超える PR は全ページ読んでも頭打ちになる。
///
/// <https://docs.github.com/en/rest/pulls/pulls#list-commits-on-a-pull-request>
const PULL_REQUEST_COMMITS_MAX: u32 = 250;

/// PR のコミット一覧を 1 ページ取る（`GET /repos/{owner}/{repo}/pulls/{number}/commits`）。
///
/// 終端は返った件数が `per_page` 未満のとき。上限（250 件）に達していたら、
/// 最後まで読めても集合を確定できないので `host_limit_reached` を立てる。
/// 一時の失敗は [`HostUnavailable`]。
pub async fn fetch_pull_request_commits_page(
    db: &DatabaseConnection,
    http: &Client,
    settings: &GithubAppSettings,
    project_id: Uuid,
    repo: &ForgeRepo,
    number: i32,
    page: u32,
) -> Result<PullRequestCommitsPage, anyhow::Error> {
    let integration = crate::forge::integration::find_github_for_project(db, project_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("project {project_id} has no github integration"))?;
    let token =
        installation_token_for_host_call(http, settings, integration.installation_id).await?;
    let url = format!(
        "{}/repos/{}/{}/pulls/{number}/commits?per_page={PER_PAGE}&page={page}",
        api_base(),
        repo.repo_owner,
        repo.repo_name
    );
    let items: Vec<CommitItem> = get_json(http, &token, &url, "list pull request commits").await?;

    let fetched = items.len() as u32;
    let read = (page - 1) * PER_PAGE + fetched;
    Ok(PullRequestCommitsPage {
        commits: items.into_iter().map(ForgeCommit::from).collect(),
        next_page: (fetched == PER_PAGE && read < PULL_REQUEST_COMMITS_MAX).then_some(page + 1),
        host_limit_reached: read >= PULL_REQUEST_COMMITS_MAX,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    #[test]
    fn status_failures_mark_only_the_temporary_ones() {
        let reset = (NOW + 120).to_string();
        let secondary = r#"{"message":"You have exceeded a secondary rate limit."}"#;
        for (status, headers, body, expected) in [
            (500, vec![], Some("oops"), Some(None)),
            (429, vec![("retry-after", "600")], Some(""), Some(Some(600))),
            (403, vec![("retry-after", "60")], Some(""), Some(Some(60))),
            (
                403,
                vec![
                    ("x-ratelimit-remaining", "0"),
                    ("x-ratelimit-reset", reset.as_str()),
                ],
                Some(""),
                Some(Some(120)),
            ),
            (403, vec![], Some(secondary), Some(None)),
            (403, vec![], None, Some(None)),
            (403, vec![], Some("forbidden"), None),
            (401, vec![], Some(""), None),
            (404, vec![], Some("missing"), None),
        ] {
            let map = headers
                .iter()
                .map(|(name, value)| {
                    (
                        reqwest::header::HeaderName::from_static(name),
                        value.parse().unwrap(),
                    )
                })
                .collect();
            let status = StatusCode::from_u16(status).unwrap();
            let error = status_failure("list commits", status, &map, body, NOW);
            assert_eq!(
                error
                    .downcast_ref::<HostUnavailable>()
                    .map(|host| host.retry_after.map(|wait| wait.as_secs())),
                expected,
                "{status} {headers:?} {body:?}"
            );
            assert_eq!(
                error.to_string(),
                format!(
                    "list commits failed: {status}: {}",
                    body.unwrap_or_default()
                )
            );
        }
    }
}
