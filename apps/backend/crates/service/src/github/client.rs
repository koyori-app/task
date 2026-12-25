//! アプリ設定から GitHub App クライアントを組み立てる。

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::db_handle::DbConn;
use common::settings::GithubAppSettings;
use forge_github::{GithubApp, GithubAppCredentials, GithubAppOAuthCredentials, StatusError};
use reqwest::Client;
use sea_orm::{DatabaseConnection, prelude::Uuid};

use crate::forge::events::ForgeRepo;
use crate::forge::pull_requests::{HostUnavailable, PullRequestSnapshot};

/// GitHub API に送る User-Agent。
const USER_AGENT: &str = "task-backend";

/// GitHub REST API の既定のベース URL。
const DEFAULT_API_BASE: &str = "https://api.github.com";
/// GitHub のユーザー認可（authorize / access_token）の既定のベース URL。
const DEFAULT_OAUTH_BASE: &str = "https://github.com";

/// GitHub のベース URL を差し替えてよい宛先。
///
/// ここを差し替えると GitHub の資格情報を載せたリクエストの宛先が変わるので、
/// 統合テストのモックサーバー（ループバック）以外は受け付けない。
/// env を 1 本間違えただけでシークレットが外へ出るのを防ぐ。
/// IPv6 は `Url::host_str` が角括弧付きで返すため、両方の表記を持つ。
const LOOPBACK_HOSTS: [&str; 4] = ["127.0.0.1", "localhost", "::1", "[::1]"];

fn loopback_base(base: &str) -> Option<String> {
    let base = base.trim();
    if base.is_empty() {
        return None;
    }
    let host = reqwest::Url::parse(base).ok()?.host_str()?.to_owned();
    if LOOPBACK_HOSTS.contains(&host.as_str()) {
        Some(base.to_owned())
    } else {
        None
    }
}

/// 環境変数に設定された差し替え先を、ループバック宛てのときだけ返す。
pub(super) fn loopback_base_override(var: &str) -> Option<String> {
    let base = std::env::var(var).ok()?;
    if base.trim().is_empty() {
        return None;
    }
    match loopback_base(&base) {
        Some(base) => Some(base),
        None => {
            let host = reqwest::Url::parse(base.trim())
                .ok()
                .and_then(|url| url.host_str().map(str::to_owned));
            tracing::warn!(
                variable = var,
                host = host.as_deref().unwrap_or("<invalid>"),
                "ignoring non-loopback GitHub base URL"
            );
            None
        }
    }
}

/// GitHub REST API のベース URL。
///
/// 既定は `https://api.github.com`。`GITHUB_API_BASE_URL` は**ループバック宛てのときだけ**
/// 採る（統合テストがモックサーバーを向けるための口で、それ以外の用途は無い）。
/// ここを素の環境変数で読むと、この URL へ載る installation token が任意のホストへ渡る。
pub(crate) fn api_base() -> String {
    loopback_base_override("GITHUB_API_BASE_URL")
        .map(|base| base.trim_end_matches('/').to_string())
        .unwrap_or_else(|| DEFAULT_API_BASE.to_string())
}

/// GitHub のユーザー認可のベース URL。差し替えの規則は [`api_base`] と同じ
/// （`GITHUB_OAUTH_BASE_URL` はループバック宛てのときだけ採る）。
pub(crate) fn oauth_base() -> String {
    loopback_base_override("GITHUB_OAUTH_BASE_URL")
        .map(|base| base.trim_end_matches('/').to_string())
        .unwrap_or_else(|| DEFAULT_OAUTH_BASE.to_string())
}

/// 設定から [`GithubApp`] を作る。
///
/// `GITHUB_API_BASE_URL` / `GITHUB_OAUTH_BASE_URL` が設定されていればベース URL を
/// 差し替える（統合テストがモックサーバーを向けるために使う）。API とユーザー認可は
/// GitHub でもホストが分かれている（`api.github.com` と `github.com`）ため、
/// 差し替え先も別々に持つ。
pub fn github_app(http: &Client, settings: &GithubAppSettings) -> GithubApp {
    let app = GithubApp::new(
        http.clone(),
        GithubAppCredentials::new(
            settings.github_app_id.clone(),
            settings.github_app_private_key.clone(),
        ),
    )
    .with_user_agent(USER_AGENT)
    .with_oauth_credentials(GithubAppOAuthCredentials::new(
        settings.github_app_client_id.clone(),
        settings.github_app_client_secret.clone(),
    ));

    let app = match loopback_base_override("GITHUB_API_BASE_URL") {
        Some(base) => app.with_api_base(base),
        None => app,
    };
    match loopback_base_override("GITHUB_OAUTH_BASE_URL") {
        Some(base) => app.with_oauth_base(base),
        None => app,
    }
}

/// PR の現在のスナップショットを取り直す（`GET /repos/{owner}/{repo}/pulls/{number}`）。
///
/// 更新時刻が同じ webhook のどちらが後か決められないときに使う。取れなければエラーを返し、
/// 呼び出し側（ジョブ）は推測で確定せずに再試行する。一時の失敗は [`HostUnavailable`]。
pub async fn fetch_pull_request(
    db: &impl DbConn<Conn = DatabaseConnection>,
    http: &Client,
    settings: &GithubAppSettings,
    project_id: Uuid,
    repo: &ForgeRepo,
    number: i32,
) -> Result<PullRequestSnapshot, anyhow::Error> {
    let db = db.conn();
    let integration = crate::forge::integration::find_github_for_project(db, project_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("project {project_id} has no github integration"))?;
    let token =
        installation_token_for_host_call(http, settings, integration.installation_id).await?;
    let url = format!(
        "{}/repos/{}/{}/pulls/{number}",
        api_base(),
        repo.repo_owner,
        repo.repo_name
    );
    let pr: super::webhook_events::GithubPullRequest =
        super::commits::get_json(http, &token, &url, "get pull request").await?;
    Ok(pr.into_snapshot())
}

/// PR の作者がリポジトリへ write 以上か
/// （`GET /repos/{owner}/{repo}/collaborators/{username}/permission`。要る権限は Metadata の read だけ）。
///
/// 権限が無い・聞けない設定なら `Ok(false)`、GitHub が一時的に答えなければ [`HostUnavailable`]、
/// DB や App の設定の失敗ならそれ以外の `Err`。
pub async fn author_can_write(
    db: &impl DbConn<Conn = DatabaseConnection>,
    http: &Client,
    settings: &GithubAppSettings,
    project_id: Uuid,
    repo: &ForgeRepo,
    login: &str,
) -> Result<bool, anyhow::Error> {
    // 消えた利用者の PR は作者が分からない
    if login.is_empty() {
        return Ok(false);
    }
    let db = db.conn();
    let integration = crate::forge::integration::find_github_for_project(db, project_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("project {project_id} has no github integration"))?;
    let app = github_app(http, settings);
    // 秘密鍵の設定の誤りを、トークンの取得の失敗（ホストの失敗）と混ぜない
    app.app_jwt()?;
    let token = match app
        .installation_access_token(integration.installation_id)
        .await
    {
        Ok(access) => access.token,
        Err(e) => return token_failure(e),
    };
    // login は `dependabot[bot]` のような字を含むので、1 区切りとして符号化する
    let url = format!(
        "{}/repos/{}/{}/collaborators/{}/permission",
        api_base(),
        repo.repo_owner,
        repo.repo_name,
        urlencoding::encode(login)
    );
    let res = super::commits::request(http, reqwest::Method::GET, &url, &token)
        .send()
        .await
        .map_err(|e| HostUnavailable {
            reason: e.to_string(),
            retry_after: None,
        })?;
    let status = res.status();
    let can_write = read_permission(res).await?;
    if !can_write {
        if status.is_success() {
            tracing::info!(%project_id, login, "pull request author has no write permission");
        } else {
            tracing::warn!(
                %project_id,
                login,
                status = status.as_u16(),
                "pull request author permission is not available"
            );
        }
    }
    Ok(can_write)
}

/// インストールのトークンを取れなかったときの、[`author_can_write`] の答え。
///
/// インストールが無い・止められているなら権限の API の拒否と同じく `Ok(false)`、App の ID や鍵の
/// 食い違い（401）は設定の失敗としてそのまま返し、残りは [`HostUnavailable`] にする。
fn token_failure(e: anyhow::Error) -> Result<bool, anyhow::Error> {
    match classify_token_failure(e)? {
        TokenFailure::Refused(e) => {
            tracing::warn!(error = %e, "github installation is not available");
            Ok(false)
        }
        TokenFailure::Config(e) => Err(e),
        TokenFailure::Unexpected(e) => Err(HostUnavailable {
            reason: format!("{e:#}"),
            retry_after: None,
        }
        .into()),
        TokenFailure::Unavailable(host) => Err(host.into()),
    }
}

/// インストールのトークンを取る。GitHub が一時的に答えなければ [`HostUnavailable`]、
/// インストールが無い・止められている・App の設定の誤り・直らない応答なら、それ以外の `Err`。
pub(super) async fn installation_token_for_host_call(
    http: &Client,
    settings: &GithubAppSettings,
    installation_id: i64,
) -> Result<String, anyhow::Error> {
    let app = github_app(http, settings);
    // 秘密鍵の設定の誤りを、トークンの取得の失敗（ホストの失敗）と混ぜない
    app.app_jwt()?;
    match app.installation_access_token(installation_id).await {
        Ok(access) => Ok(access.token),
        Err(e) => Err(match classify_token_failure(e)? {
            TokenFailure::Refused(e) | TokenFailure::Config(e) | TokenFailure::Unexpected(e) => e,
            TokenFailure::Unavailable(host) => host.into(),
        }),
    }
}

/// インストールのトークンを取れなかった理由。
enum TokenFailure {
    /// インストールが無い・止められている
    Refused(anyhow::Error),
    /// App の ID や鍵の食い違い
    Config(anyhow::Error),
    /// 待っても直ると言えない応答（ほかの 4xx と、読み切れたが型に合わない本文）
    Unexpected(anyhow::Error),
    /// GitHub が一時的に答えない
    Unavailable(HostUnavailable),
}

fn classify_token_failure(e: anyhow::Error) -> Result<TokenFailure, anyhow::Error> {
    let mut wait = None;
    if let Some(failed) = e.downcast_ref::<StatusError>() {
        // 本文を読めなかった 403 は、レート制限かもしれないので拒否と決めない
        let refused = match failed.status.as_u16() {
            401 => return Ok(TokenFailure::Config(e)),
            429 | 500.. => false,
            404 | 410 => true,
            403 => failed
                .body
                .as_ref()
                .is_ok_and(|body| !is_rate_limited(&failed.headers, body)),
            _ => return Ok(TokenFailure::Unexpected(e)),
        };
        if refused {
            return Ok(TokenFailure::Refused(e));
        }
        let now_unix = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        wait = retry_after(failed.status, &failed.headers, now_unix);
    } else if e.chain().any(|cause| cause.is::<serde_json::Error>()) {
        // reqwest は途中で切れた本文も `is_decode()` にするので、原因の型で見分ける
        return Ok(TokenFailure::Unexpected(e));
    }
    Ok(TokenFailure::Unavailable(HostUnavailable {
        reason: format!("{e:#}"),
        retry_after: wait,
    }))
}

async fn read_permission(res: reqwest::Response) -> Result<bool, anyhow::Error> {
    let status = res.status();
    let headers = res.headers().clone();
    let now_unix = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    // 本文が途中で切れても、ヘッダーで示された待つ時間は捨てない
    let body = res.text().await.map_err(|e| HostUnavailable {
        reason: format!("read collaborator permission failed: {status}: {e}"),
        retry_after: retry_after(status, &headers, now_unix),
    })?;
    Ok(permission_allows_write(status, &headers, &body, now_unix)?)
}

/// 失敗の応答のヘッダーで GitHub が示した、次に聞いてよくなるまでの時間。
pub(super) fn retry_after(
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
    now_unix: u64,
) -> Option<Duration> {
    let secs = super::snippets::pause_for_status(status, headers, now_unix)??;
    Some(Duration::from_secs(
        secs.min(super::snippets::MAX_PAUSE_SECS),
    ))
}

/// 403 がレート制限によるものか。GitHub の二次の制限は本文だけで知らせることがある。
pub(super) fn is_rate_limited(headers: &reqwest::header::HeaderMap, body: &str) -> bool {
    headers.contains_key("retry-after")
        || headers
            .get("x-ratelimit-remaining")
            .is_some_and(|remaining| remaining == "0")
        || super::snippets::is_rate_limit_body(body.as_bytes())
}

fn permission_allows_write(
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
    body: &str,
    now_unix: u64,
) -> Result<bool, HostUnavailable> {
    #[derive(serde::Deserialize)]
    struct Permission {
        permission: String,
    }
    match status.as_u16() {
        // maintain は write、triage は read に写って返る
        200 => match serde_json::from_str::<Permission>(body) {
            Ok(got) => Ok(matches!(got.permission.as_str(), "admin" | "write")),
            Err(e) => Err(HostUnavailable {
                reason: format!("decode collaborator permission failed: {e}"),
                retry_after: None,
            }),
        },
        404 => Ok(false),
        403 if !is_rate_limited(headers, body) => Ok(false),
        _ => Err(HostUnavailable {
            reason: format!("get collaborator permission failed: {status}: {body}"),
            retry_after: retry_after(status, headers, now_unix),
        }),
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::{
        GithubApp, GithubAppCredentials, HostUnavailable, StatusError, TokenFailure, api_base,
        classify_token_failure, loopback_base, permission_allows_write, read_permission,
        token_failure,
    };

    const NOW: u64 = 1_800_000_000;

    #[test]
    fn collaborator_permission_separates_refusals_from_temporary_failures() {
        let judge = |status: u16, header: Option<(&'static str, &str)>, permission: &str| {
            let headers = header
                .into_iter()
                .map(|(name, value)| {
                    (
                        reqwest::header::HeaderName::from_static(name),
                        value.parse().unwrap(),
                    )
                })
                .collect();
            permission_allows_write(
                reqwest::StatusCode::from_u16(status).unwrap(),
                &headers,
                &serde_json::json!({ "permission": permission }).to_string(),
                NOW,
            )
            .ok()
        };
        for (status, header, permission, expected) in [
            (200, None, "admin", Some(true)),
            (200, None, "write", Some(true)),
            (200, None, "read", Some(false)),
            (200, None, "none", Some(false)),
            // 上限の最後の 1 回で取れた答えは、そのまま使う
            (
                200,
                Some(("x-ratelimit-remaining", "0")),
                "write",
                Some(true),
            ),
            (404, None, "", Some(false)),
            (403, None, "", Some(false)),
            (403, Some(("x-ratelimit-remaining", "12")), "", Some(false)),
            (403, Some(("x-ratelimit-remaining", "0")), "", None),
            (403, Some(("retry-after", "60")), "", None),
            (401, None, "", None),
            (429, None, "", None),
            (500, None, "", None),
        ] {
            assert_eq!(
                judge(status, header, permission),
                expected,
                "{status} {header:?} {permission}"
            );
        }
        // ヘッダーの無い 403 は、本文でレート制限と拒否を見分ける
        let forbidden = |message: &str| {
            permission_allows_write(
                reqwest::StatusCode::FORBIDDEN,
                &Default::default(),
                &serde_json::json!({ "message": message }).to_string(),
                NOW,
            )
            .ok()
        };
        assert_eq!(forbidden("You have exceeded a secondary rate limit."), None);
        assert_eq!(
            forbidden("Resource not accessible by integration"),
            Some(false)
        );
        // 読めない 200 は「権限が無い」と決めない
        assert!(
            permission_allows_write(reqwest::StatusCode::OK, &Default::default(), "{}", NOW)
                .is_err()
        );
    }

    #[test]
    fn collaborator_permission_failures_carry_the_wait_github_asked_for() {
        let reset = (NOW + 120).to_string();
        let secondary = r#"{"message":"You have exceeded a secondary rate limit."}"#;
        for (status, headers, body, expected) in [
            (403, vec![("retry-after", "60")], "", Some(60)),
            (429, vec![("retry-after", "60")], "", Some(60)),
            (
                403,
                vec![
                    ("x-ratelimit-remaining", "0"),
                    ("x-ratelimit-reset", reset.as_str()),
                ],
                "",
                Some(120),
            ),
            (429, vec![("retry-after", "3600")], "", Some(3600)),
            (429, vec![("retry-after", "3601")], "", Some(3600)),
            (403, vec![("retry-after", "7200")], "", Some(3600)),
            (403, vec![], secondary, None),
            (503, vec![], "", None),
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
            let error = permission_allows_write(
                reqwest::StatusCode::from_u16(status).unwrap(),
                &map,
                body,
                NOW,
            )
            .expect_err("temporary failure");
            assert_eq!(
                error.retry_after.map(|wait| wait.as_secs()),
                expected,
                "{status} {headers:?}"
            );
        }
    }

    /// `head`（ステータス行とヘッダー）の後、本文の途中で接続を切る応答。
    async fn truncated_response(head: &'static str) -> reqwest::Response {
        let url = truncated_server(head).await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        client.get(url).send().await.unwrap()
    }

    async fn truncated_server(head: &'static str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
            }
            stream
                .write_all(format!("HTTP/1.1 {head}\r\nContent-Length: 100\r\n\r\n{{").as_bytes())
                .await
                .unwrap();
        });
        url
    }

    /// 成功の応答が途中で切れたのは通信の失敗、最後まで読めて型に合わないのは直らない失敗。
    #[tokio::test]
    async fn a_truncated_json_response_is_a_temporary_failure() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for (head, temporary) in [
            ("200 OK", true),
            (
                "200 OK\r\nContent-Length: 1\r\nConnection: close\r\n\r\n{",
                false,
            ),
        ] {
            let url = truncated_server(head).await;
            let error =
                super::super::commits::get_json::<serde_json::Value>(&client, "token", &url, "get")
                    .await
                    .expect_err("unreadable body");
            assert_eq!(error.is::<HostUnavailable>(), temporary, "{head}: {error}");
        }
    }

    #[test]
    fn token_failures_are_split_by_what_can_fix_them() {
        let classify = |status: u16, body: &str| {
            classify_token_failure(
                StatusError {
                    context: "github installation token".into(),
                    status: reqwest::StatusCode::from_u16(status).unwrap(),
                    headers: Default::default(),
                    body: Ok(body.into()),
                }
                .into(),
            )
            .unwrap()
        };
        assert!(matches!(classify(401, ""), TokenFailure::Config(_)));
        for status in [403, 404, 410] {
            assert!(matches!(classify(status, ""), TokenFailure::Refused(_)));
        }
        for status in [400, 422] {
            assert!(matches!(classify(status, ""), TokenFailure::Unexpected(_)));
        }
        for (status, body) in [
            (
                403,
                r#"{"message":"You have exceeded a secondary rate limit."}"#,
            ),
            (429, ""),
            (503, ""),
        ] {
            assert!(
                matches!(classify(status, body), TokenFailure::Unavailable(_)),
                "{status}"
            );
        }
        assert!(matches!(
            classify_token_failure(anyhow::anyhow!("connection reset")).unwrap(),
            TokenFailure::Unavailable(_)
        ));
    }

    /// トークンの成功の応答も、途中で切れたら一時の失敗、読み切れて型に合わなければ直らない失敗。
    #[tokio::test]
    async fn an_unreadable_token_is_temporary_only_when_truncated() {
        for (head, temporary) in [
            ("201 Created", true),
            (
                "201 Created\r\nContent-Length: 13\r\nConnection: close\r\n\r\n{\"token\":\"t\"}",
                false,
            ),
        ] {
            let app = GithubApp::new(
                reqwest::Client::builder().no_proxy().build().unwrap(),
                GithubAppCredentials::new(
                    "1",
                    include_str!("../../../../tests/fixtures/github_test_rsa.pem"),
                ),
            )
            .with_api_base(truncated_server(head).await);
            let error = app.installation_access_token(1).await.unwrap_err();
            let failure = classify_token_failure(error).unwrap();
            assert_eq!(
                matches!(failure, TokenFailure::Unavailable(_)),
                temporary,
                "{head}"
            );
            assert_eq!(
                matches!(failure, TokenFailure::Unexpected(_)),
                !temporary,
                "{head}"
            );
        }
    }

    /// 失敗の応答の本文が途中で切れても、ヘッダーで示された待つ時間に従う。
    #[tokio::test]
    async fn truncated_permission_failure_keeps_the_wait_github_asked_for() {
        let res = truncated_response("429 Too Many Requests\r\nRetry-After: 600").await;
        let error = read_permission(res).await.expect_err("truncated body");
        assert_eq!(
            error
                .downcast_ref::<HostUnavailable>()
                .expect("host failure")
                .retry_after
                .map(|wait| wait.as_secs()),
            Some(600)
        );
    }

    /// トークンの取得の 403 は、本文を読めたときだけ「止められている」と決める。
    #[tokio::test]
    async fn token_refusal_is_not_decided_from_a_truncated_body() {
        let failed = |body| {
            token_failure(
                StatusError {
                    context: "github installation token".into(),
                    status: reqwest::StatusCode::FORBIDDEN,
                    headers: Default::default(),
                    body,
                }
                .into(),
            )
        };
        let cut = truncated_response("403 Forbidden").await.text().await;
        assert!(cut.is_err());
        assert!(failed(cut).expect_err("temporary").is::<HostUnavailable>());
        assert!(!failed(Ok(String::new())).expect("suspended"));
    }

    /// `api_base` は非ループバックの上書きを無視して既定へ落ちる。
    ///
    /// この URL には GitHub App の installation token が `Authorization: Bearer` で
    /// 載るので、素の環境変数で読むとその資格情報が任意のホストへ渡る。
    /// `loopback_base` 単体のテストでは、呼び出し側が helper を通していることまでは
    /// 固定できない（実際、要約コメントの経路だけ素読みしていた）。
    ///
    /// 環境変数を書き換えるが、このクレートでこの変数を読むのは `api_base` と
    /// `github_app` だけで、どちらも他のテストからは呼ばれない。
    #[test]
    fn api_base_ignores_non_loopback_overrides() {
        // SAFETY: この変数を読むテストは他に無く、書き換えが競合しない。
        unsafe { std::env::set_var("GITHUB_API_BASE_URL", "https://evil.example.com") };
        assert_eq!(api_base(), "https://api.github.com");

        // 対照: ループバックなら差し替わる（統合テストのモックが向く先）
        unsafe { std::env::set_var("GITHUB_API_BASE_URL", "http://127.0.0.1:8080/") };
        assert_eq!(api_base(), "http://127.0.0.1:8080");

        // SAFETY: 上と同じ。
        unsafe { std::env::remove_var("GITHUB_API_BASE_URL") };
        assert_eq!(api_base(), "https://api.github.com");
    }

    #[test]
    fn accepts_loopback_github_base_urls() {
        for base in [
            "http://127.0.0.1:8080",
            "http://localhost:8080/",
            "http://[::1]:8080",
        ] {
            assert_eq!(loopback_base(base).as_deref(), Some(base));
        }
    }

    /// GitHub API を叩く側が、ベース URL を環境変数から素読みしていない。
    ///
    /// [`api_base_ignores_non_loopback_overrides`] は helper の挙動しか固定できず、
    /// 呼び出し側が helper を迂回して `std::env::var` を読む形に戻ると素通りする
    /// （要約コメントの経路が実際にそうなっていた）。
    ///
    /// 対象は手で並べず `github/` を走査する。防ぎたいのは「新しいモジュールで
    /// helper を通し忘れる」形なので、一覧を手書きにすると増えた経路を拾えず、
    /// まさにその再発を見逃す。
    #[test]
    fn github_api_callers_do_not_read_the_base_url_directly() {
        let var = "GITHUB_API_BASE_URL";
        let needle = format!("env::var(\"{var}\")");
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src/github");

        let mut checked = 0;
        for entry in std::fs::read_dir(dir).expect("read github module dir") {
            let path = entry.expect("dir entry").path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .expect("file name")
                .to_owned();
            // client.rs だけが読んでよい（ここが唯一の入口）
            if name == "client.rs" {
                continue;
            }
            let source = std::fs::read_to_string(&path).expect("read module");
            assert!(
                !source.contains(&needle),
                "{name} は {var} を素読みしている。client::api_base() を使う\
                 （この URL には installation token が載るので、ループバック制限を外せない）"
            );
            checked += 1;
        }
        assert!(checked > 0, "走査対象が 0 件（パスがずれている: {dir}）");
    }

    #[test]
    fn rejects_non_loopback_github_base_urls() {
        for base in [
            "https://example.com",
            "http://192.0.2.1:8080",
            "not a url",
            "",
            "   ",
        ] {
            assert_eq!(loopback_base(base), None, "base URL: {base:?}");
        }
    }
}
