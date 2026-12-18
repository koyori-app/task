//! `task auth login` / `logout` / `status`。トークンは `hosts.<api_url>.token` にだけ保存し、
//! 保存したときの `api_url` にしか送らない。

mod common;

use std::rc::Rc;

use common::*;
use serde_json::json;
use task_cli::config::ConfigStore;
use task_cli::error::Result;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const ME: &str = "/v1/personal_tokens/me";

struct Auth {
    home: tempfile::TempDir,
    server: MockServer,
    repo: Option<tempfile::TempDir>,
    prompt: Rc<ScriptedPrompt>,
}

impl Auth {
    /// 認証なしの `/me` に API と同じ 401 を、`token-1` には素性を返すサーバー。
    async fn new() -> Self {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(ME))
            .and(header("authorization", "Bearer token-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(token_identity_json()))
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(ME))
            .respond_with(
                ResponseTemplate::new(401).set_body_json(json!({ "message": "unauthorized" })),
            )
            .with_priority(2)
            .mount(&server)
            .await;
        Self {
            home: tempfile::tempdir().unwrap(),
            server,
            repo: None,
            prompt: ScriptedPrompt::piped(Some("token-1\n")),
        }
    }

    fn store(&self) -> ConfigStore {
        ConfigStore::from_home(self.home.path())
    }

    /// `.koyori-task.yaml` を持つ git リポジトリの中で走らせる。
    fn in_repo(mut self, file: &str) -> Self {
        let repo = git_repo(None);
        std::fs::write(repo.path().join(".koyori-task.yaml"), file).unwrap();
        self.repo = Some(repo);
        self
    }

    async fn run(&self, args: &[&str]) -> Result<i32> {
        let mut context =
            task_cli::Context::new(self.store(), |_| None).with_prompt(self.prompt.clone());
        if let Some(repo) = &self.repo {
            context = context.with_repo_dir(repo.path());
        }
        task_cli::run(parse(args), &context).await
    }

    async fn authorized_requests(&self) -> usize {
        self.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| request.headers.contains_key("authorization"))
            .count()
    }
}

/// 端末でないときは標準入力のトークンを読み、`/me` が通ってから保存する。`default_host` も入る。
#[tokio::test]
async fn login_saves_the_token_for_the_confirmed_api_url() {
    let auth = Auth::new().await;
    let uri = auth.server.uri();

    assert_eq!(
        auth.run(&["task", "auth", "login", "--api-url", &format!("{uri}/")])
            .await
            .unwrap(),
        0
    );

    let config = auth.store().load().unwrap();
    assert_eq!(config.default_host.as_deref(), Some(uri.as_str()));
    assert_eq!(config.host(&uri).unwrap().token.as_deref(), Some("token-1"));
    assert_eq!(auth.authorized_requests().await, 1);

    // `auth token` は別名。2 つ目のホストでは default_host を変えない
    let other = Auth::new().await;
    std::fs::create_dir_all(other.store().path().parent().unwrap()).unwrap();
    std::fs::copy(auth.store().path(), other.store().path()).unwrap();
    let other_uri = other.server.uri();
    assert_eq!(
        other
            .run(&["task", "auth", "token", "--api-url", &other_uri])
            .await
            .unwrap(),
        0
    );
    let config = other.store().load().unwrap();
    assert_eq!(config.default_host.as_deref(), Some(uri.as_str()));
    assert_eq!(config.hosts.len(), 2);
}

/// 通らないトークン（401）は保存しない。
#[tokio::test]
async fn login_saves_nothing_when_the_token_is_rejected() {
    let mut auth = Auth::new().await;
    auth.prompt = ScriptedPrompt::piped(Some("wrong-token\n"));
    let uri = auth.server.uri();

    let err = auth
        .run(&["task", "auth", "login", "--api-url", &uri])
        .await
        .unwrap_err();

    assert_eq!(err.exit_code, 3);
    assert!(!auth.store().path().exists());
}

/// `--api-url` が無ければ `.koyori-task.yaml` の `api_url` にログインする。端末でなく行き先も無ければ止まる。
#[tokio::test]
async fn login_takes_the_api_url_from_the_repository_file() {
    let auth = Auth::new().await;
    let uri = auth.server.uri();
    let auth = auth.in_repo(&format!("api_url: {uri}\nproject: APP\n"));

    assert_eq!(auth.run(&["task", "auth", "login"]).await.unwrap(), 0);
    assert!(auth.store().load().unwrap().host(&uri).is_some());

    let outside = Auth::new().await;
    let err = outside.run(&["task", "auth", "login"]).await.unwrap_err();
    assert_eq!(err.exit_code, 2);
    assert!(err.message.contains("--api-url"), "{}", err.message);
    assert!(outside.server.received_requests().await.unwrap().is_empty());
}

/// `logout` は使う `api_url` のトークンだけを消し、ほかのホストは残す。
#[tokio::test]
async fn logout_removes_only_the_token_of_the_api_url_in_use() {
    let auth = Auth::new().await;
    let uri = auth.server.uri();
    let mut config = logged_in(&uri, "token-1", Some(TENANT));
    config.host_mut("https://other.invalid").token = Some("other".into());
    auth.store().save(&config).unwrap();

    assert_eq!(auth.run(&["task", "auth", "logout"]).await.unwrap(), 0);

    let config = auth.store().load().unwrap();
    let host = config.host(&uri).unwrap();
    assert_eq!(host.token, None);
    // 既定のテナントは資格情報ではないので残す
    assert_eq!(host.default_tenant.as_deref(), Some(TENANT));
    assert_eq!(
        config
            .host("https://other.invalid")
            .unwrap()
            .token
            .as_deref(),
        Some("other")
    );
    assert!(auth.server.received_requests().await.unwrap().is_empty());
}

/// `status --json` は行き先とその由来、トークンの素性を出す。
#[tokio::test]
async fn status_reports_each_value_and_where_it_came_from() {
    let auth = Auth::new().await;
    let uri = auth.server.uri();
    auth.store()
        .save(&logged_in(&uri, "token-1", None))
        .unwrap();
    let auth = auth.in_repo(&format!("api_url: {uri}\ntenant: acme\nproject: APP\n"));

    assert_eq!(
        auth.run(&["task", "--json", "auth", "status"])
            .await
            .unwrap(),
        0
    );
    assert_eq!(auth.authorized_requests().await, 1);

    // テナントの明示が無ければ、束縛が 1 つのトークンはその束縛先を出す
    let outside = Auth::new().await;
    outside
        .store()
        .save(&logged_in(&outside.server.uri(), "token-1", None))
        .unwrap();
    assert_eq!(outside.run(&["task", "auth", "status"]).await.unwrap(), 0);
}
