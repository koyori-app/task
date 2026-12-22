//! Forgejo のパーマリンク（`{host_url}/{owner}/{repo}/src/commit/{sha}/{path}#L…`）が指す行を、
//! 連携リポジトリから Bot のトークンで取る。
//!
//! 行の切り出し・キャッシュ・利用者ごとの取得回数・取得の一時停止は GitHub の抜粋
//! （[`crate::github::snippets`]）と共用する。違うのは次の点。
//! - 取りに行く先は許可の一覧に在るインスタンスだけ。呼び出し側が一覧で引いた URL を渡す
//! - 取得を止める単位はインスタンス（Bot のトークンがインスタンスごとに 1 つ）
//! - Forgejo のエラーは `Retry-After` を見せないので、止める秒数は既定の値にする
//!
//! 誰に見せてよいかはここでは決めない。呼び出し側（handler）が、連携行のプロジェクトに
//! 入れる利用者かを確かめてから [`snippet_for`] を呼ぶ。

use crate::db_handle::DbConn;
use common::cache::redis::RedisConnection;
use common::settings::ForgejoSettings;
use forge_core::Repository;
use forge_forgejo::{FileContents, ForgejoError};
use payload::forgejo::ForgejoSnippetQuery;
use sea_orm::{DatabaseConnection, DbErr, prelude::Uuid};

use super::client::bot_client;
use crate::forge::integration::{self, FORGEJO_HOST, ForgejoIntegration};
use crate::github::snippets::{
    Cached, MAX_FILE_BYTES, MAX_RESPONSE_BYTES, Resolved, SnippetOutcome, SnippetRequest,
    cached_snippet, checked_request, decode_base64_text, find_candidates, settle_text,
};

pub const CACHE_KEY_PREFIX: &str = "forgejo:snippet:v1:";
/// ホスト側の失敗の後、そのインスタンスで取りに行くのを止めるキー（`{host_url}` が続く）。
pub const PAUSE_KEY_PREFIX: &str = "forgejo:snippet:pause:";

/// Forgejo のユーザー名・組織名の長さの上限。
const MAX_OWNER_LEN: usize = 40;

/// Forgejo の owner は英数字で始まり、英数字・`-`・`_`・`.` からなる（GitHub と違い `.` と `_` を持てる）。
fn valid_owner(owner: &str) -> bool {
    let bytes = owner.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_OWNER_LEN
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// クエリを検査する。規則は frontend の `parsePermalink`（Forgejo の形）と同じ。
/// `host_url` はここでは見ない（許可の一覧との照合は呼び出し側）。
pub fn parse_request(query: &ForgejoSnippetQuery) -> Option<SnippetRequest> {
    if !valid_owner(&query.owner) {
        return None;
    }
    checked_request(
        &query.owner,
        &query.repo,
        &query.sha,
        &query.path,
        query.start,
        query.end,
    )
}

/// `host_url` の `owner/repo` を連携しているプロジェクトの Forgejo の連携行を、テナントの ID と
/// 一緒に古い順で返す。`user_id` に関わりのあるプロジェクトだけ（GitHub の抜粋と同じ絞り込み）。
pub async fn find_integrations(
    db: &impl DbConn<Conn = DatabaseConnection>,
    user_id: Uuid,
    host_url: &str,
    owner: &str,
    repo: &str,
) -> Result<Vec<(ForgejoIntegration, Uuid)>, DbErr> {
    let db = db.conn();
    let query = integration::by_repo_ci(FORGEJO_HOST, host_url, owner, repo);
    find_candidates(db, user_id, query)
        .await?
        .into_iter()
        .map(|(row, tenant_id)| Ok((integration::into_forgejo(row)?, tenant_id)))
        .collect()
}

/// 抜粋のキャッシュのキー。path は `:` を含み得るので末尾に置く。
pub fn cache_key(host_url: &str, request: &SnippetRequest) -> String {
    format!(
        "{CACHE_KEY_PREFIX}{host_url}:{}/{}@{}:{}-{}:{}",
        request.owner.to_lowercase(),
        request.repo.to_lowercase(),
        request.sha,
        request.start,
        request.end,
        request.path
    )
}

/// `integration` のリポジトリから抜粋を取る。`request` は [`parse_request`] を通した値。
/// 取得先の owner / repo は連携行の値を使う。
pub async fn snippet_for(
    redis: &RedisConnection,
    settings: &ForgejoSettings,
    user_id: Uuid,
    integration: &ForgejoIntegration,
    request: &SnippetRequest,
) -> Result<SnippetOutcome, anyhow::Error> {
    cached_snippet(
        redis,
        user_id,
        &cache_key(&integration.host_url, request),
        &format!("{PAUSE_KEY_PREFIX}{}", integration.host_url),
        || resolve(settings, integration, request),
    )
    .await
}

async fn resolve(
    settings: &ForgejoSettings,
    integration: &ForgejoIntegration,
    request: &SnippetRequest,
) -> Result<Resolved, anyhow::Error> {
    // 許可の一覧から外れた instance の連携行は、外へ取りに行かずに「無い」と同じにする
    let Ok(client) = bot_client(settings, &integration.host_url) else {
        return Ok(Resolved::Settled(Cached::NotFound));
    };
    let repo = Repository::new(&integration.repo_owner, &integration.repo_name);
    // 本文は GitHub と同じ 2 MiB まで受け取る（base64 にした 1 MiB のファイルが収まる）。
    // shortcut: タイムアウトは Bot のクライアントの 30 秒（GitHub は 10 秒）、遅い instance で困ったら短くする
    let contents = match client
        .file_contents_limited(&repo, &request.path, &request.sha, MAX_RESPONSE_BYTES)
        .await
    {
        Ok(contents) => contents,
        Err(error) => return Ok(classify(&error)),
    };
    Ok(settle_file(contents, integration, request))
}

/// 取れた中身から行を切り出す。ファイルでなければ「無い」、出せなければ「出せない」。
fn settle_file(
    contents: FileContents,
    integration: &ForgejoIntegration,
    request: &SnippetRequest,
) -> Resolved {
    // symlink / submodule は type が file でない
    if contents.kind != "file" {
        return Resolved::Settled(Cached::NotFound);
    }
    let too_large = u64::try_from(contents.size).map_or(true, |size| size > MAX_FILE_BYTES);
    if contents.encoding.as_deref() != Some("base64") || too_large {
        return Resolved::Settled(Cached::NotDisplayable);
    }
    match contents.content.as_deref().and_then(decode_base64_text) {
        Some(text) => settle_text(
            &text,
            &integration.repo_owner,
            &integration.repo_name,
            request,
        ),
        None => Resolved::Settled(Cached::NotDisplayable),
    }
}

/// Forgejo の失敗を、インスタンスを止めるか・その要求だけの結果かに分ける。
fn classify(error: &ForgejoError) -> Resolved {
    match error {
        // 401 は Bot のトークンの失効など instance の設定の問題で、どのファイルでも同じになる
        ForgejoError::Status { status, .. }
            if *status == 401 || *status == 429 || *status >= 500 =>
        {
            tracing::warn!(status, "forgejo contents responded with an error");
            Resolved::Pause { secs: None }
        }
        // 404 と、その要求に固有の拒否（権限の無い 403 など）は取り直しても変わらない
        ForgejoError::Status { status, .. } => {
            if *status != 404 {
                tracing::warn!(status, "forgejo contents refused the request");
            }
            Resolved::Settled(Cached::NotFound)
        }
        // つながらない（接続のタイムアウトを含む。is_timeout() も真になるので先に見る）のは
        // インスタンス（または経路）の障害
        ForgejoError::Transport(e) if e.is_connect() => {
            tracing::warn!(error = %e, "forgejo contents request could not connect");
            Resolved::Pause { secs: None }
        }
        // 応答が時間内に来ない・本文が途中で切れたのは、そのファイルに固有のこともある
        ForgejoError::Transport(e) if e.is_timeout() || e.is_body() || e.is_decode() => {
            tracing::warn!(error = %e, "forgejo contents request timed out");
            Resolved::Settled(Cached::Unavailable)
        }
        // そのほかの通信の失敗もインスタンス（または経路）の障害として扱う
        ForgejoError::Transport(e) => {
            tracing::warn!(error = %e, "forgejo contents request failed");
            Resolved::Pause { secs: None }
        }
        // ディレクトリは配列で返り、型に合わない。`.` / `..` の区切りは検査で弾いている
        ForgejoError::Decode(_) | ForgejoError::InvalidPath => Resolved::Settled(Cached::NotFound),
        // 上限を超える本文は読み切らずに打ち切られる。ファイルが大きすぎて出せないのと同じ
        ForgejoError::TooLarge { .. } => Resolved::Settled(Cached::NotDisplayable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(owner: &str, sha: &str, path: &str) -> ForgejoSnippetQuery {
        ForgejoSnippetQuery {
            host_url: "https://code.example/git".into(),
            owner: owner.into(),
            repo: "app.rs".into(),
            sha: sha.into(),
            path: path.into(),
            start: 1,
            end: Some(3),
        }
    }

    const SHA: &str = "A3F92C1E7B81D4000000000000000000000000AA";

    #[test]
    fn parse_request_accepts_forgejo_owner_names() {
        for owner in ["koyori-app", "a.b_c", "x", &"a".repeat(MAX_OWNER_LEN)] {
            let request = parse_request(&query(owner, SHA, "src/a.rs")).expect(owner);
            assert_eq!(request.owner, owner);
            assert_eq!(request.sha, SHA.to_ascii_lowercase());
            // SHA-256 の repo の 64 桁も受け、小文字にそろえる（GitHub の経路と同じ規則）
            let sha256 = SHA.repeat(2)[..64].to_string();
            let request = parse_request(&query(owner, &sha256, "src/a.rs")).expect(owner);
            assert_eq!(request.sha, sha256.to_ascii_lowercase());
            assert_eq!((request.start, request.end), (1, 3));
        }
    }

    #[test]
    fn parse_request_rejects_everything_else() {
        let long_owner = "a".repeat(MAX_OWNER_LEN + 1);
        for owner in ["", "-a", ".a", "_a", "a/b", "a b", long_owner.as_str()] {
            assert!(
                parse_request(&query(owner, SHA, "a.rs")).is_none(),
                "{owner}"
            );
        }
        assert!(parse_request(&query("o", "main", "a.rs")).is_none());
        assert!(parse_request(&query("o", &SHA[..39], "a.rs")).is_none());
        // 40 桁と 64 桁の前後
        let long = SHA.repeat(2);
        for len in [41, 63, 65] {
            assert!(
                parse_request(&query("o", &long[..len], "a.rs")).is_none(),
                "{len}"
            );
        }
        assert!(parse_request(&query("o", SHA, "a/../b")).is_none());
        assert!(parse_request(&query("o", SHA, "")).is_none());
    }

    #[test]
    fn cache_key_separates_instances() {
        let request = parse_request(&query("O", SHA, "a:b.rs")).unwrap();
        let root = cache_key("https://code.example", &request);
        let sub = cache_key("https://code.example/git", &request);
        assert_ne!(root, sub);
        assert!(sub.ends_with(":a:b.rs"), "{sub}");
        assert!(sub.contains(":o/app.rs@"), "{sub}");
    }

    fn contents(
        kind: &str,
        encoding: Option<&str>,
        content: Option<&str>,
        size: i64,
    ) -> FileContents {
        FileContents {
            kind: kind.into(),
            encoding: encoding.map(Into::into),
            content: content.map(Into::into),
            size,
        }
    }

    #[test]
    fn settle_file_reads_only_displayable_files() {
        let integration = ForgejoIntegration {
            id: Uuid::nil(),
            project_id: Uuid::nil(),
            host_url: "https://code.example/git".into(),
            repo_owner: "Owner".into(),
            repo_name: "App".into(),
            repo_id: 1,
            webhook_id: 2,
            webhook_secret_enc: String::new(),
            created_by: Uuid::nil(),
            created_at: chrono::Utc::now().into(),
        };
        let request = parse_request(&query("owner", SHA, "a.rs")).unwrap();
        let file_text = |c| settle_file(c, &integration, &request);
        // "a\nb\n" を 4 桁ごとに改行した base64。owner / repo は連携行の値を返す
        let Resolved::Settled(Cached::Found(found)) =
            file_text(contents("file", Some("base64"), Some("YQpi\nCg==\n"), 4))
        else {
            panic!("expected lines");
        };
        assert_eq!(found.lines, vec!["a", "b"]);
        assert_eq!(
            (found.repo_owner.as_str(), found.repo_name.as_str()),
            ("Owner", "App")
        );
        assert!(matches!(
            file_text(contents("symlink", None, None, 4)),
            Resolved::Settled(Cached::NotFound)
        ));
        let large = i64::try_from(MAX_FILE_BYTES).unwrap() + 1;
        for c in [
            contents("file", Some("base64"), Some("YQ=="), large),
            contents("file", None, None, 4),
            contents("file", Some("base64"), None, 4),
            // UTF-8 でない（0xff）
            contents("file", Some("base64"), Some("/w=="), 1),
        ] {
            assert!(matches!(
                file_text(c),
                Resolved::Settled(Cached::NotDisplayable)
            ));
        }
    }

    #[test]
    fn only_instance_wide_failures_pause() {
        let status = |status| ForgejoError::Status {
            status,
            body: String::new(),
        };
        // 401 は Bot のトークンが通らない（instance の設定の問題）
        for code in [401, 429, 500, 502, 503] {
            assert!(matches!(
                classify(&status(code)),
                Resolved::Pause { secs: None }
            ));
        }
        for code in [400, 403, 404, 422] {
            assert!(matches!(
                classify(&status(code)),
                Resolved::Settled(Cached::NotFound)
            ));
        }
        assert!(matches!(
            classify(&ForgejoError::InvalidPath),
            Resolved::Settled(Cached::NotFound)
        ));
        assert!(matches!(
            classify(&ForgejoError::TooLarge {
                limit: MAX_RESPONSE_BYTES
            }),
            Resolved::Settled(Cached::NotDisplayable)
        ));
    }
}
