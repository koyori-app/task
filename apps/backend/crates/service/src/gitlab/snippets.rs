//! GitLab のパーマリンク（`{host_url}/{名前空間}/{プロジェクト}/-/blob/{sha}/{path}#L…`）が指す行を、
//! 連携しているプロジェクトから bot のトークンで取る。
//!
//! 行の切り出し・キャッシュ・利用者ごとの取得回数・取得の一時停止は GitHub の抜粋
//! （[`crate::github::snippets`]）と共用する。Forgejo（[`crate::forgejo::snippets`]）と違うのは次の点。
//! - URL の `/-/blob/` の前は、インスタンスのサブパスと入れ子の名前空間の境が字だけでは決まらない。
//!   要求はその全体（`project_url`）を受け、許可の一覧のインスタンスで割る（[`resolve_instance`]）
//! - 取得は連携行の数値の `repo_id` で引く。URL の名前では引かない
//! - 本文はファイルの中身そのもの（base64 の JSON ではない）で受ける
//! - `Retry-After` が読めれば、その秒数だけ止める
//!
//! 誰に見せてよいかはここでは決めない。呼び出し側（handler）が、連携行のプロジェクトに
//! 入れる利用者かを確かめてから [`snippet_for`] を呼ぶ。

use crate::db_handle::DbConn;
use common::cache::redis::RedisConnection;
use common::forge_repo::{OwnerShape, split_repo};
use common::settings::{GitlabInstanceSettings, GitlabIntegrationSettings, canonical_instance_url};
use forge_gitlab::{GitlabError, ProjectRef};
use payload::gitlab::GitlabSnippetQuery;
use sea_orm::{DatabaseConnection, DbErr, prelude::Uuid};

use super::client::bot_client;
use crate::forge::integration::{self, GITLAB_HOST, GitlabIntegration};
use crate::github::snippets::{
    Cached, MAX_RESPONSE_BYTES, Resolved, SnippetOutcome, SnippetRequest, cached_snippet,
    checked_request, find_candidates, settle_text,
};

pub const CACHE_KEY_PREFIX: &str = "gitlab:snippet:v1:";
/// GitLab 側の失敗の後、そのインスタンスで取りに行くのを止めるキー（`{host_url}` が続く）。
pub const PAUSE_KEY_PREFIX: &str = "gitlab:snippet:pause:";

/// `project_url` の長さの上限。
const MAX_PROJECT_URL_LEN: usize = 1024;

/// 形の検査を通った要求。どのインスタンスのどのプロジェクトかは、まだ決まっていない。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedQuery {
    /// 正規化した `scheme://host[:port]`
    origin: String,
    /// origin の後ろ（先頭の `/` は無い）。サブパス・名前空間・プロジェクトがつながっている
    project_path: String,
    /// `owner` は [`resolve_instance`] が埋めるまで空
    request: SnippetRequest,
}

/// `project_url` を origin と、その後ろのパスに割る。
///
/// `Url` で解かずに字のまま割る。`Url` は `a/../b` や `%2e%2e`、`\` を先に畳むので、畳む前の
/// 区切りを検査できない。
fn split_project_url(raw: &str) -> Option<(String, &str)> {
    if raw.len() > MAX_PROJECT_URL_LEN {
        return None;
    }
    let (scheme, rest) = raw.split_once("://")?;
    let (authority, path) = rest.split_once('/')?;
    // 認証情報（`@`）・符号化（`%`）・`\`・query・fragment を authority に置かせない
    let plain_authority = !authority.is_empty()
        && authority
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'));
    let plain_path = path.split('/').all(|segment| {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'~'))
    });
    if !plain_authority || !plain_path {
        return None;
    }
    let origin = canonical_instance_url(&format!("{scheme}://{authority}")).ok()?;
    Some((origin, path))
}

/// クエリの形を検査する。規則は frontend の `parsePermalink`（GitLab の形）と同じ。
/// インスタンスが許可の一覧に在るかはここでは見ない（[`resolve_instance`]）。
pub fn parse_request(query: &GitlabSnippetQuery) -> Option<ParsedQuery> {
    let (origin, project_path) = split_project_url(&query.project_url)?;
    let (_, name) = project_path.rsplit_once('/')?;
    let request = checked_request("", name, &query.sha, &query.path, query.start, query.end)?;
    Some(ParsedQuery {
        origin,
        project_path: project_path.to_string(),
        request,
    })
}

/// 許可の一覧のインスタンスで `project_url` を割り、そのインスタンスと、名前空間の入った要求を返す。
///
/// サブパスは `/` の境で剥ぐ（`https://example.org/gitlab` は `https://example.org/gitlab2/…` に
/// 当たらない）。複数のインスタンスに当たれば、サブパスの長い方を取る。一覧のどれにも当たらない、
/// または剥いだ残りが `名前空間/プロジェクト` にならなければ `None`。外へは通信しない。
pub fn resolve_instance<'a>(
    settings: &'a GitlabIntegrationSettings,
    parsed: &ParsedQuery,
) -> Option<(&'a GitlabInstanceSettings, SnippetRequest)> {
    let (instance, project) = settings
        .instances
        .iter()
        .filter_map(|instance| {
            let base = instance.url.strip_prefix(parsed.origin.as_str())?;
            if base.is_empty() {
                return Some((instance, parsed.project_path.as_str()));
            }
            let project = parsed
                .project_path
                .strip_prefix(base.strip_prefix('/')?)?
                .strip_prefix('/')?;
            Some((instance, project))
        })
        .max_by_key(|(instance, _)| instance.url.len())?;
    let (owner, _) = split_repo(project, OwnerShape::Nested)?;
    let request = SnippetRequest {
        owner: owner.to_string(),
        ..parsed.request.clone()
    };
    Some((instance, request))
}

/// `host_url` の `owner/repo` を連携しているプロジェクトの GitLab の連携行を、テナントの ID と
/// 一緒に古い順で返す。`user_id` に関わりのあるプロジェクトだけ（GitHub・Forgejo の抜粋と同じ
/// 絞り込み）。
pub async fn find_integrations(
    db: &impl DbConn<Conn = DatabaseConnection>,
    user_id: Uuid,
    host_url: &str,
    owner: &str,
    repo: &str,
) -> Result<Vec<(GitlabIntegration, Uuid)>, DbErr> {
    let db = db.conn();
    let query = integration::by_repo_ci(GITLAB_HOST, host_url, owner, repo);
    find_candidates(db, user_id, query)
        .await?
        .into_iter()
        .map(|(row, tenant_id)| Ok((integration::into_gitlab(row)?, tenant_id)))
        .collect()
}

/// 抜粋のキャッシュのキー。名前でなく `repo_id` で分けるので、改名の後に同じ名前で作られた
/// 別のプロジェクトの中身と混ざらない。path は `:` を含み得るので末尾に置く。
pub fn cache_key(host_url: &str, repo_id: i64, request: &SnippetRequest) -> String {
    format!(
        "{CACHE_KEY_PREFIX}{host_url}:{repo_id}@{}:{}-{}:{}",
        request.sha, request.start, request.end, request.path
    )
}

/// `integration` のプロジェクトから抜粋を取る。`request` は [`resolve_instance`] を通した値。
/// 取得先は連携行の `repo_id` で決める。
pub async fn snippet_for(
    redis: &RedisConnection,
    settings: &GitlabIntegrationSettings,
    user_id: Uuid,
    integration: &GitlabIntegration,
    request: &SnippetRequest,
) -> Result<SnippetOutcome, anyhow::Error> {
    cached_snippet(
        redis,
        user_id,
        &cache_key(&integration.host_url, integration.repo_id, request),
        &format!("{PAUSE_KEY_PREFIX}{}", integration.host_url),
        || resolve(settings, integration, request),
    )
    .await
}

async fn resolve(
    settings: &GitlabIntegrationSettings,
    integration: &GitlabIntegration,
    request: &SnippetRequest,
) -> Result<Resolved, anyhow::Error> {
    // 許可の一覧から外れたインスタンスの連携行は、外へ取りに行かずに「無い」と同じにする
    let Ok(client) = bot_client(settings, &integration.host_url) else {
        return Ok(Resolved::Settled(Cached::NotFound));
    };
    // Git LFS のファイルは、Forgejo と同じく git に入っている指し札の字を返す（実体は取らない）
    match client
        .file_raw_limited(
            &ProjectRef::Id(integration.repo_id),
            &request.path,
            &request.sha,
            MAX_RESPONSE_BYTES,
        )
        .await
    {
        Ok(body) => Ok(settle_body(body, integration, request)),
        Err(error) => Ok(classify(&error)),
    }
}

/// 取れた中身から行を切り出す。UTF-8 でなければ「出せない」。
fn settle_body(
    body: Vec<u8>,
    integration: &GitlabIntegration,
    request: &SnippetRequest,
) -> Resolved {
    match String::from_utf8(body) {
        Ok(text) => settle_text(
            &text,
            &integration.repo_owner,
            &integration.repo_name,
            request,
        ),
        Err(_) => Resolved::Settled(Cached::NotDisplayable),
    }
}

/// GitLab の失敗を、インスタンスを止めるか・その要求だけの結果かに分ける（分け方は Forgejo と同じ）。
/// 応答の本文はログに出さない。
fn classify(error: &GitlabError) -> Resolved {
    match error {
        // 401 は bot のトークンの失効などインスタンスの設定の問題で、どのファイルでも同じになる
        GitlabError::Status {
            status,
            retry_after,
            ..
        } if *status == 401 || *status == 429 || *status >= 500 => {
            tracing::warn!(status, "gitlab file request responded with an error");
            Resolved::Pause { secs: *retry_after }
        }
        // 404 と、その要求に固有の拒否（権限の無い 403 など）は取り直しても変わらない
        GitlabError::Status { status, .. } => {
            if *status != 404 {
                tracing::warn!(status, "gitlab refused the file request");
            }
            Resolved::Settled(Cached::NotFound)
        }
        // つながらない（接続のタイムアウトを含む。is_timeout() も真になるので先に見る）のは
        // インスタンス（または経路）の障害
        GitlabError::Transport(e) if e.is_connect() => {
            tracing::warn!(error = %e, "gitlab file request could not connect");
            Resolved::Pause { secs: None }
        }
        // 応答が時間内に来ない・本文が途中で切れたのは、そのファイルに固有のこともある
        GitlabError::Transport(e) if e.is_timeout() || e.is_body() || e.is_decode() => {
            tracing::warn!(error = %e, "gitlab file request timed out");
            Resolved::Settled(Cached::Unavailable)
        }
        // そのほかの通信の失敗もインスタンス（または経路）の障害として扱う
        GitlabError::Transport(e) => {
            tracing::warn!(error = %e, "gitlab file request failed");
            Resolved::Pause { secs: None }
        }
        // `.` / `..` の区切りは検査で弾いている。raw の取得は本文を型に当てない
        GitlabError::Decode(_) | GitlabError::InvalidPath => Resolved::Settled(Cached::NotFound),
        // 上限を超える本文は読み切らずに打ち切られる。ファイルが大きすぎて出せないのと同じ
        GitlabError::TooLarge { .. } => Resolved::Settled(Cached::NotDisplayable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "A3F92C1E7B81D4000000000000000000000000AA";

    fn query(project_url: &str, sha: &str, path: &str) -> GitlabSnippetQuery {
        GitlabSnippetQuery {
            project_url: project_url.into(),
            sha: sha.into(),
            path: path.into(),
            start: 1,
            end: Some(3),
        }
    }

    fn settings(urls: &[&str]) -> GitlabIntegrationSettings {
        GitlabIntegrationSettings {
            instances: urls
                .iter()
                .map(|url| GitlabInstanceSettings {
                    url: (*url).into(),
                    client_id: String::new(),
                    client_secret: String::new(),
                    bot_token: String::new(),
                })
                .collect(),
            token_encryption_key: String::new(),
            frontend_base_url: String::new(),
            webhook_base_url: String::new(),
        }
    }

    /// 割った結果（インスタンスの URL・名前空間・プロジェクト）
    fn resolved(urls: &[&str], project_url: &str) -> Option<(String, String, String)> {
        let parsed = parse_request(&query(project_url, SHA, "a.rs")).expect(project_url);
        let settings = settings(urls);
        resolve_instance(&settings, &parsed)
            .map(|(instance, request)| (instance.url.clone(), request.owner, request.repo))
    }

    fn triple(url: &str, owner: &str, repo: &str) -> Option<(String, String, String)> {
        Some((url.into(), owner.into(), repo.into()))
    }

    #[test]
    fn project_url_is_split_by_the_allowlist() {
        let root = "https://code.example";
        let sub = "https://code.example/gitlab";
        assert_eq!(
            resolved(&[root], "https://code.example/group/app"),
            triple(root, "group", "app")
        );
        assert_eq!(
            resolved(&[root], "https://code.example/group/sub/deep/App.rs"),
            triple(root, "group/sub/deep", "App.rs")
        );
        assert_eq!(
            resolved(&[sub], "https://code.example/gitlab/group/sub/app"),
            triple(sub, "group/sub", "app")
        );
        // 同じ host に二つ在れば、サブパスの長い方。一覧の順に依らない
        for urls in [[root, sub], [sub, root]] {
            assert_eq!(
                resolved(&urls, "https://code.example/gitlab/group/app"),
                triple(sub, "group", "app")
            );
            assert_eq!(
                resolved(&urls, "https://code.example/gitlab2/app"),
                triple(root, "gitlab2", "app")
            );
        }
        // host の大文字と既定の port は、一覧と同じ正規化で読む
        assert_eq!(
            resolved(&[root], "https://CODE.example:443/group/app"),
            triple(root, "group", "app")
        );
    }

    #[test]
    fn urls_outside_the_allowlist_do_not_resolve() {
        let sub = ["https://code.example/gitlab"];
        for url in [
            // サブパスは `/` の境で剥ぐ
            "https://code.example/gitlab2/group/app",
            "https://code.example/group/app",
            // 剥いだ残りが 1 段
            "https://code.example/gitlab/app",
            // 前方一致だけの別の host・port・scheme
            "https://code.example.org/gitlab/group/app",
            "https://code.example:8443/gitlab/group/app",
            "http://code.example/gitlab/group/app",
            "http://169.254.169.254/gitlab/group/app",
        ] {
            assert_eq!(resolved(&sub, url), None, "{url}");
        }
        assert_eq!(
            resolved(&["https://code.example"], "https://code.example.org/g/app"),
            None
        );
        assert_eq!(resolved(&[], "https://code.example/g/app"), None);
    }

    #[test]
    fn parse_request_rejects_malformed_queries() {
        let url = "https://code.example/group/app";
        for project_url in [
            "",
            "https://code.example",
            "https://code.example/",
            "https://code.example/app",
            "https://code.example/group/app/",
            "https://code.example//group/app",
            "https://code.example/group/../app",
            "https://code.example/./group/app",
            "https://code.example/group%2Fsub/app",
            "https://code.example/%2e%2e/app",
            "https://code.example/group/app?x=1",
            "https://code.example/group/app#x",
            "https://user@code.example/group/app",
            "https://code.example\\evil/group/app",
            "https:///group/app",
            "ftp://code.example/group/app",
            "code.example/group/app",
            &format!(
                "https://code.example/{}/app",
                "g".repeat(MAX_PROJECT_URL_LEN)
            ),
        ] {
            assert!(
                parse_request(&query(project_url, SHA, "a.rs")).is_none(),
                "{project_url}"
            );
        }
        let long = SHA.repeat(2);
        for sha in [
            "main",
            &long[..7],
            &long[..39],
            &long[..41],
            &long[..63],
            &long[..65],
        ] {
            assert!(parse_request(&query(url, sha, "a.rs")).is_none(), "{sha}");
        }
        for path in ["", "/a", "a//b", "a/../b", "..", "./a", "a\nb"] {
            assert!(parse_request(&query(url, SHA, path)).is_none(), "{path:?}");
        }
    }

    #[test]
    fn parse_request_accepts_both_sha_lengths_in_lowercase() {
        for sha in [SHA.to_string(), SHA.repeat(2)[..64].to_string()] {
            let parsed = parse_request(&query(
                "https://code.example/g/app",
                &sha,
                "a b/日本語%2F.rs",
            ))
            .expect("valid");
            assert_eq!(parsed.request.sha, sha.to_ascii_lowercase());
            assert_eq!(parsed.request.path, "a b/日本語%2F.rs");
            assert_eq!((parsed.request.start, parsed.request.end), (1, 3));
        }
    }

    #[test]
    fn cache_key_separates_instances_and_projects() {
        let request = parse_request(&query("https://code.example/g/app", SHA, "a:b.rs"))
            .unwrap()
            .request;
        let key = cache_key("https://code.example", 7, &request);
        assert_ne!(key, cache_key("https://code.example/gitlab", 7, &request));
        assert_ne!(key, cache_key("https://code.example", 8, &request));
        assert!(key.ends_with(":a:b.rs"), "{key}");
    }

    #[test]
    fn only_instance_wide_failures_pause() {
        let status = |status, retry_after| GitlabError::Status {
            status,
            body: String::new(),
            retry_after,
        };
        for code in [401, 429, 500, 502, 503] {
            assert!(matches!(
                classify(&status(code, None)),
                Resolved::Pause { secs: None }
            ));
        }
        assert!(matches!(
            classify(&status(429, Some(90))),
            Resolved::Pause { secs: Some(90) }
        ));
        for code in [302, 400, 403, 404, 422] {
            assert!(matches!(
                classify(&status(code, Some(90))),
                Resolved::Settled(Cached::NotFound)
            ));
        }
        assert!(matches!(
            classify(&GitlabError::InvalidPath),
            Resolved::Settled(Cached::NotFound)
        ));
        assert!(matches!(
            classify(&GitlabError::TooLarge {
                limit: MAX_RESPONSE_BYTES
            }),
            Resolved::Settled(Cached::NotDisplayable)
        ));
    }
}
