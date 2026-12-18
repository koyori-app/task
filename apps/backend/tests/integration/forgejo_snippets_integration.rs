// テストケースの一覧
// - 連携プロジェクトに入れる利用者は 200 で行が合う。Forgejo へは連携行の owner / repo・要求の SHA（`ref`）・
//   Bot のトークン（`Authorization: token`）で、サブパス（`/git`）の API へ取りに行く。応答は `no-store`。
//   2 回目は Forgejo へ取りに行かない（Redis のキャッシュ）
// - 許可の一覧に無い `host_url` は 404 で、mock へも（一覧に在る instance へも）要求が出ない
// - 別テナントの利用者は 404（キャッシュが温まった後でも）
// - 同名のリポジトリを連携しているのが GitHub のプロジェクトだけなら 404 で、Forgejo へ要求が出ない
// - PAT は 403（対照: 同じ利用者のセッションは 200）
// - バイナリは 422。sha がブランチ名・owner の字種外は 400
// - 本文が 2 MiB を超える応答は 422（`size` が小さくても）
// - Forgejo の 429・401（Bot のトークンが通らない）は 503 `forgejo-unavailable` + `Retry-After`。
//   その間は同じ instance の別の抜粋も取りに行かない
//
//! Forgejo の連携リポジトリのコードの抜粋（GET /v1/forgejo/snippet）。

use crate::common::forgejo::{ForgejoMock, authorization, bot_auth};
use crate::common::{TestApp, TestUser, insert_forgejo_integration, insert_github_integration};
use crate::forge_commit_links_integration::unique_installation_id;
use crate::github_snippets_integration::{file_body, file_text};
use entity::scopes::Scope;
use reqwest::StatusCode;
use reqwest::header;
use service::forgejo::snippets::{CACHE_KEY_PREFIX, PAUSE_KEY_PREFIX};
use service::github::snippets::{DEFAULT_PAUSE_SECS, MAX_RESPONSE_BYTES};
use uuid::Uuid;
use wiremock::matchers::{header as header_is, method, path};
use wiremock::{Mock, ResponseTemplate};

const OWNER: &str = "koyori.app";
const SHA: &str = "a3f92c1e7b81d4000000000000000000000000aa";
const FILE_PATH: &str = "src/lib.rs";

struct Fixture {
    app: TestApp,
    mock: ForgejoMock,
    owner: TestUser,
    tenant_id: Uuid,
    /// 許可の一覧に載った instance の URL（正規化済み、`/git` 付き）
    host_url: String,
    repo: String,
}

async fn setup() -> Fixture {
    let mock = ForgejoMock::start().await;
    let mut app = TestApp::new_with_forgejo(&mock.url).await;
    let host_url = app.state.settings.forgejo.as_ref().unwrap().instances[0]
        .url
        .clone();
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let repo = format!("repo-{}", &Uuid::new_v4().simple().to_string()[..12]);
    insert_forgejo_integration(
        &app.state.db,
        tp.project_id,
        &host_url,
        OWNER,
        &repo,
        7001,
        owner.id,
    )
    .await;
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    Fixture {
        app,
        mock,
        owner,
        tenant_id: tp.tenant_id,
        host_url,
        repo,
    }
}

impl Fixture {
    fn contents_path(&self, file: &str) -> String {
        self.mock
            .api(&format!("/repos/{OWNER}/{}/contents/{file}", self.repo))
    }

    /// Bot のトークンで来たときだけ答える
    async fn mount_file(&self, file: &str, body: serde_json::Value) {
        Mock::given(method("GET"))
            .and(path(self.contents_path(file)))
            .and(header_is("authorization", bot_auth().as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&self.mock.server)
            .await;
    }

    async fn contents_requests(&self, file: &str) -> Vec<wiremock::Request> {
        self.mock.requests("GET", &self.contents_path(file)).await
    }

    fn url(&self, host_url: &str, owner: &str, sha: &str, file: &str, range: &str) -> String {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("host_url", host_url)
            .append_pair("owner", owner)
            .append_pair("repo", &self.repo)
            .append_pair("sha", sha)
            .append_pair("path", file)
            .finish();
        format!("/v1/forgejo/snippet?{query}&{range}")
    }

    fn snippet_url(&self, range: &str) -> String {
        self.url(&self.host_url, OWNER, SHA, FILE_PATH, range)
    }

    async fn login(&mut self, user: &TestUser) {
        self.app.reset_session_client();
        self.app
            .login_session_no_content(&user.email, &user.password)
            .await;
    }

    async fn redis_ttl(&self, key: &str) -> i64 {
        let mut conn = self.app.state.redis_client.conn.acquire().await.unwrap();
        redis::cmd("TTL")
            .arg(key)
            .query_async(&mut conn)
            .await
            .unwrap()
    }

    async fn redis_del(&self, key: &str) {
        let mut conn = self.app.state.redis_client.conn.acquire().await.unwrap();
        let _: i64 = redis::cmd("DEL")
            .arg(key)
            .query_async(&mut conn)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn member_gets_lines_from_the_subpath_instance_and_second_read_is_cached() {
    let fx = setup().await;
    fx.mount_file(FILE_PATH, file_body(file_text().as_bytes()))
        .await;

    let url = fx.snippet_url("start=3&end=5");
    let res = fx.app.get(&url).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
    let body: serde_json::Value = res.json().await.unwrap();
    assert_eq!(
        body,
        serde_json::json!({
            "repo_owner": OWNER,
            "repo_name": fx.repo,
            "sha": SHA,
            "path": FILE_PATH,
            "start_line": 3,
            "end_line": 5,
            "lines": ["line 3", "line 4", "line 5"],
            "truncated": false,
        })
    );
    let requests = fx.contents_requests(FILE_PATH).await;
    assert_eq!(requests.len(), 1);
    assert_eq!(authorization(&requests[0]), bot_auth());
    assert_eq!(
        requests[0].url.query_pairs().collect::<Vec<_>>(),
        vec![("ref".into(), SHA.into())]
    );

    // 2 回目は Forgejo へ取りに行かない
    let res = fx.app.get(&url).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.json::<serde_json::Value>().await.unwrap(), body);
    assert_eq!(fx.contents_requests(FILE_PATH).await.len(), 1);
    let key = format!(
        "{CACHE_KEY_PREFIX}{}:{}/{}@{SHA}:3-5:{FILE_PATH}",
        fx.host_url, OWNER, fx.repo
    );
    assert!(fx.redis_ttl(&key).await > 0, "{key}");
    fx.redis_del(&key).await;
}

#[tokio::test]
async fn host_url_outside_the_allowlist_is_not_found_without_any_request() {
    let fx = setup().await;
    fx.mount_file(FILE_PATH, file_body(file_text().as_bytes()))
        .await;
    // 同じ mock の別のパス、サブパス無し、別のホスト
    let root = fx.host_url.trim_end_matches("/git").to_string();
    for host_url in [
        format!("{root}/other"),
        root,
        "https://forgejo.example.com".to_string(),
        "http://169.254.169.254".to_string(),
    ] {
        let res = fx
            .app
            .get(&fx.url(&host_url, OWNER, SHA, FILE_PATH, "start=1"))
            .await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{host_url}");
        assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
    }
    assert!(
        fx.mock
            .server
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty()
    );
    // 対照: 一覧に在る URL は 200
    assert_eq!(
        fx.app.get(&fx.snippet_url("start=1")).await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn outsiders_get_not_found_even_after_the_cache_is_warm() {
    let mut fx = setup().await;
    fx.mount_file(FILE_PATH, file_body(file_text().as_bytes()))
        .await;
    let url = fx.snippet_url("start=1");
    assert_eq!(fx.app.get(&url).await.status(), StatusCode::OK);

    let outsider = fx.app.insert_user(false, false).await;
    fx.app.insert_tenant_project(outsider.id).await;
    fx.login(&outsider).await;
    assert_eq!(fx.app.get(&url).await.status(), StatusCode::NOT_FOUND);
    assert_eq!(fx.contents_requests(FILE_PATH).await.len(), 1);
}

#[tokio::test]
async fn same_named_github_integration_is_not_a_candidate() {
    let mut fx = setup().await;
    fx.mount_file(FILE_PATH, file_body(file_text().as_bytes()))
        .await;
    // GitHub で同名のリポジトリを連携したプロジェクトにだけ入れる利用者
    let user = fx.app.insert_user(false, false).await;
    let tp = fx.app.insert_tenant_project(user.id).await;
    insert_github_integration(
        &fx.app.state.db,
        tp.project_id,
        unique_installation_id(),
        OWNER,
        &fx.repo,
        user.id,
    )
    .await;
    fx.login(&user).await;
    let res = fx.app.get(&fx.snippet_url("start=1")).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert!(fx.contents_requests(FILE_PATH).await.is_empty());

    // 対照: Forgejo の連携プロジェクトの持ち主は 200
    let owner = fx.owner.clone();
    fx.login(&owner).await;
    assert_eq!(
        fx.app.get(&fx.snippet_url("start=1")).await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn personal_token_is_forbidden() {
    let mut fx = setup().await;
    fx.mount_file(FILE_PATH, file_body(file_text().as_bytes()))
        .await;
    let token = fx
        .app
        .insert_pat(fx.owner.id, fx.tenant_id, vec![Scope::ReadTask], None)
        .await;
    let url = fx.snippet_url("start=1");
    fx.app.reset_session_client();
    let res = fx.app.get_with_bearer(&url, &token).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert!(fx.contents_requests(FILE_PATH).await.is_empty());

    // 対照: 同じ利用者のセッションは 200
    let owner = fx.owner.clone();
    fx.login(&owner).await;
    assert_eq!(fx.app.get(&url).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn binary_is_unprocessable_and_malformed_queries_are_bad_requests() {
    let fx = setup().await;
    fx.mount_file("bin.dat", file_body(&[0xff, 0xfe, 0x00, 0x01]))
        .await;
    let res = fx
        .app
        .get(&fx.url(&fx.host_url, OWNER, SHA, "bin.dat", "start=1"))
        .await;
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);

    for (owner, sha, file) in [
        (OWNER, "main", FILE_PATH),
        ("-koyori", SHA, FILE_PATH),
        (OWNER, SHA, "src/../lib.rs"),
    ] {
        let res = fx
            .app
            .get(&fx.url(&fx.host_url, owner, sha, file, "start=1"))
            .await;
        assert_eq!(
            res.status(),
            StatusCode::BAD_REQUEST,
            "{owner} {sha} {file}"
        );
    }
}

/// 本文が上限を超える応答は、`size` が小さく見えても読み切らずに 422 にする
#[tokio::test]
async fn oversized_response_is_unprocessable() {
    let fx = setup().await;
    let mut body = file_body(file_text().as_bytes());
    body["padding"] = serde_json::Value::String("a".repeat(MAX_RESPONSE_BYTES));
    fx.mount_file(FILE_PATH, body).await;

    let res = fx.app.get(&fx.snippet_url("start=1")).await;
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn rate_limited_instance_is_paused() {
    assert_instance_paused_by(429).await;
}

/// Bot のトークンが通らないのは instance の設定の問題なので、抜粋ごとに「無い」と覚えない
#[tokio::test]
async fn unauthorized_bot_pauses_the_instance() {
    assert_instance_paused_by(401).await;
}

async fn assert_instance_paused_by(status: u16) {
    let fx = setup().await;
    Mock::given(method("GET"))
        .and(path(fx.contents_path(FILE_PATH)))
        .respond_with(ResponseTemplate::new(status))
        .mount(&fx.mock.server)
        .await;
    fx.mount_file("other.rs", file_body(file_text().as_bytes()))
        .await;

    let res = fx.app.get(&fx.snippet_url("start=1")).await;
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
    let retry_after: u64 = res.headers()[header::RETRY_AFTER]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=DEFAULT_PAUSE_SECS).contains(&retry_after));
    let body: serde_json::Value = res.json().await.unwrap();
    assert_eq!(body["message"], "forgejo-unavailable");

    // 止めている間は、同じ instance の別の抜粋も取りに行かない
    let other = fx.url(&fx.host_url, OWNER, SHA, "other.rs", "start=1");
    assert_eq!(
        fx.app.get(&other).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(fx.contents_requests("other.rs").await.is_empty());

    // 止めるのをやめれば取れる
    fx.redis_del(&format!("{PAUSE_KEY_PREFIX}{}", fx.host_url))
        .await;
    assert_eq!(fx.app.get(&other).await.status(), StatusCode::OK);
}
