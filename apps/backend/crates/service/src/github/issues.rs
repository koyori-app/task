//! GitHub Issues REST 呼び出し（インポートと書き戻しで使う分だけ）。
//!
//! `forge-github` は GitHub App のインストール周りを扱うクレートで、Issue API は持たない。
//! Issue はタスク同期というこのアプリ固有の用途にしか使わないため、こちら側に置いている。

use anyhow::Context;
use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::{Client, Method, StatusCode};

use super::client::api_base;
use super::snippets::{is_rate_limit_body, rate_limit_exhausted};
use serde::Deserialize;

use super::sync::SyncedContent;

const USER_AGENT: &str = "task-backend";
const API_VERSION: &str = "2022-11-28";

/// 1 ページあたりの取得件数（GitHub の上限）。
pub const PER_PAGE: u32 = 100;

#[derive(Debug, Clone, Deserialize)]
pub struct GithubIssue {
    pub number: i32,
    pub title: String,
    pub body: Option<String>,
    /// `open` / `closed`
    pub state: String,
    /// GitHub 側の最終更新時刻。古いイベントの巻き戻し防止に使う。
    pub updated_at: chrono::DateTime<chrono::Utc>,
    /// `/issues` は PR も返すため、このフィールドの有無で PR を判別する。
    #[serde(default)]
    pub pull_request: Option<serde_json::Value>,
}

impl GithubIssue {
    pub fn is_pull_request(&self) -> bool {
        self.pull_request.is_some()
    }

    pub fn is_closed(&self) -> bool {
        self.state == "closed"
    }
}

fn request(http: &Client, method: Method, url: &str, token: &str) -> reqwest::RequestBuilder {
    http.request(method, url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", API_VERSION)
        .header("User-Agent", USER_AGENT)
}

/// Issue を 1 ページ分取得する。PR も混ざったまま返す
/// （ページングの終端判定は生の件数で行う必要があるため、除外は呼び出し側）。
pub async fn list_issues(
    http: &Client,
    token: &str,
    owner: &str,
    repo: &str,
    page: u32,
) -> Result<Vec<GithubIssue>, anyhow::Error> {
    let url = format!(
        "{}/repos/{owner}/{repo}/issues?state=all&per_page={PER_PAGE}&page={page}&sort=created&direction=asc",
        api_base()
    );
    let res = request(http, Method::GET, &url, token).send().await?;

    let status = res.status();
    if !status.is_success() {
        let body = res.text().await.unwrap_or_default();
        return Err(anyhow::anyhow!("list issues failed: {status}: {body}"));
    }
    Ok(res.json().await?)
}

/// 書き戻しの結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pushed {
    /// 書き込めた。応答が読めなかったときは `None`（ウォーターマークを据え置く）
    At(Option<chrono::DateTime<chrono::Utc>>),
    /// `404` / `410`、入力の誤りと分かる `422`、レート制限でない `403`。再試行しても直らない
    Rejected(u16),
}

/// 再試行しても直らない応答か。GitHub は `403` と `422` を書き込みの制限にも使うので、
/// その印があれば除く。
fn is_permanent_rejection(status: StatusCode, headers: &HeaderMap, body: &[u8]) -> bool {
    // 秒数は使わないので、日付の形の `Retry-After` も印とみなす
    let limited = || {
        headers.contains_key(RETRY_AFTER)
            || rate_limit_exhausted(headers)
            || is_rate_limit_body(body)
    };
    match status {
        StatusCode::NOT_FOUND | StatusCode::GONE => true,
        StatusCode::FORBIDDEN => !limited(),
        StatusCode::UNPROCESSABLE_ENTITY => !limited() && is_invalid_input_body(body),
        _ => false,
    }
}

/// `422` の本文が、入力を直さない限り通らない誤りを示すか。
///
/// 連続した書き込みの制限も `code: custom`（`message` は `was submitted too quickly`）の `422` で
/// 返るので、`custom` は長さの超過だけを入力の誤りとみなし、分からないものは再試行に倒す。
fn is_invalid_input_body(body: &[u8]) -> bool {
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    json["errors"].as_array().is_some_and(|errors| {
        errors.iter().any(|error| match error["code"].as_str() {
            Some("missing" | "missing_field" | "invalid" | "already_exists" | "unprocessable") => {
                true
            }
            Some("custom") => error["message"]
                .as_str()
                .is_some_and(|message| message.contains("too long")),
            _ => false,
        })
    })
}

/// Issue のタイトル・本文・開閉状態を書き戻す。
/// 恒久エラーは [`Pushed::Rejected`]、`429`・`5xx`・制限の `403` / `422`・通信の失敗は `Err`
/// （ジョブが再試行する）。
///
/// [`Pushed::At`] は書き戻し後の `updated_at`。PATCH で GitHub 側の時刻が進むため、これを
/// リンク行のウォーターマークに反映しないと、書き戻し前に発生した古いイベントが
/// あとから届いたときに受理されてしまう。
///
/// レスポンスの本文が読めなかったときは `None`。書き込み自体は成功しているので
/// エラーにはしない（エラーにすると書き戻し済みの内容を再送し続けることになる）。
pub async fn update_issue(
    http: &Client,
    token: &str,
    owner: &str,
    repo: &str,
    number: i32,
    content: &SyncedContent,
) -> Result<Pushed, anyhow::Error> {
    let url = format!("{}/repos/{owner}/{repo}/issues/{number}", api_base());
    let res = request(http, Method::PATCH, &url, token)
        .json(&serde_json::json!({
            "title": content.title,
            "body": content.body,
            "state": if content.closed { "closed" } else { "open" },
        }))
        .send()
        .await?;

    let status = res.status();
    if !status.is_success() {
        let headers = res.headers().clone();
        // 本文を読めないまま判別すると、制限の 403 / 422 を恒久エラーと取り違える
        let body = res
            .bytes()
            .await
            .with_context(|| format!("update issue failed: {status}: unreadable body"))?;
        let text = String::from_utf8_lossy(&body);
        if is_permanent_rejection(status, &headers, &body) {
            tracing::warn!(%status, owner, repo, number, body = %text, "github rejected the issue update");
            return Ok(Pushed::Rejected(status.as_u16()));
        }
        return Err(anyhow::anyhow!("update issue failed: {status}: {text}"));
    }
    match res.json::<GithubIssue>().await {
        Ok(issue) => Ok(Pushed::At(Some(issue.updated_at))),
        Err(err) => {
            tracing::warn!(
                %err,
                owner, repo, number,
                "issue was updated but the response could not be read; leaving the watermark as is"
            );
            Ok(Pushed::At(None))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue(json: serde_json::Value) -> GithubIssue {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn detects_pull_request_entries() {
        let pr = issue(serde_json::json!({
            "number": 7, "title": "feat", "body": null, "state": "open",
            "updated_at": "2026-01-01T00:00:00Z",
            "pull_request": { "url": "https://api.github.com/repos/o/r/pulls/7" }
        }));
        assert!(pr.is_pull_request());

        let plain = issue(serde_json::json!({
            "number": 8, "title": "bug", "body": "detail", "state": "closed",
            "updated_at": "2026-01-01T00:00:00Z"
        }));
        assert!(!plain.is_pull_request());
        assert!(plain.is_closed());
    }

    #[test]
    fn permanent_rejections_exclude_rate_limits() {
        let archived = r#"{"message":"Repository was archived so is read-only."}"#;
        let secondary = r#"{"message":"You have exceeded a secondary rate limit."}"#;
        let too_long = r#"{"message":"Validation Failed","errors":[{"resource":"Issue","code":"custom","field":"body","message":"body is too long (maximum is 65536 characters)"}]}"#;
        let invalid = r#"{"message":"Validation Failed","errors":[{"resource":"Issue","code":"invalid","field":"title"}]}"#;
        let too_quickly = r#"{"message":"Validation Failed","errors":[{"resource":"Issue","code":"custom","field":"body","message":"was submitted too quickly"}]}"#;
        let spammed = r#"{"message":"Validation Failed, or the endpoint has been spammed."}"#;
        let retry_date = Some(("retry-after", "Wed, 21 Oct 2026 07:28:00 GMT"));
        let cases = [
            (404, None, "", true),
            (410, None, "", true),
            (422, None, too_long, true),
            (422, None, invalid, true),
            (422, None, too_quickly, false),
            (422, None, spammed, false),
            (422, None, secondary, false),
            (422, None, "", false),
            (422, Some(("retry-after", "60")), too_long, false),
            (403, None, archived, true),
            (403, None, "<html>forbidden</html>", true),
            (403, Some(("x-ratelimit-remaining", "12")), archived, true),
            (403, Some(("retry-after", "60")), "", false),
            (403, retry_date, "", false),
            (403, Some(("x-ratelimit-remaining", "0")), "", false),
            (403, None, secondary, false),
            (401, None, "", false),
            (429, None, "", false),
            (500, None, "", false),
            (503, None, "", false),
        ];
        for (status, header, body, expected) in cases {
            let mut headers = HeaderMap::new();
            if let Some((name, value)) = header {
                headers.insert(name, value.parse().unwrap());
            }
            assert_eq!(
                is_permanent_rejection(
                    StatusCode::from_u16(status).unwrap(),
                    &headers,
                    body.as_bytes()
                ),
                expected,
                "{status} {header:?} {body}"
            );
        }
    }
}
