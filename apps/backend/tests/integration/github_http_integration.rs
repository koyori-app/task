use crate::common::{
    TestApp, TestTenantProject, TestUser, execute_sql, stop_inheriting, unique_installation_id,
};
use axum::http::StatusCode;
use backend::utils::github::install_state::{
    self as github_oauth_state, GithubOAuthStateKind, GithubOAuthStatePayload,
};
use entity::project_members::{self, ProjectRole};
use entity::tenant_members::{self, TenantRole};
use entity::{forge_integrations, projects, scopes::Scope, tenants};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter, TransactionTrait,
};
use uuid::Uuid;
use wiremock::matchers::{header, method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn mount_github_api_mocks(server: &MockServer) {
    // installation id の帯でトークンを変え、リポジトリ一覧のモックを出し分ける
    // （単一リポジトリ / 複数リポジトリのインストールを同じ MockServer で共存させるため）。
    Mock::given(method("POST"))
        .and(path_regex(r"^/app/installations/\d+/access_tokens$"))
        .respond_with(|req: &wiremock::Request| {
            let id = installation_id_from_url(&req.url);
            let token = if id >= HUGE_ID_BASE {
                "ghs_huge_repo_token"
            } else if id >= OLD_ID_BASE {
                "ghs_multi_repo_token"
            } else if id >= NO_REPO_ID_BASE {
                "ghs_no_repo_token"
            } else if id >= MULTI_REPO_ID_BASE {
                "ghs_multi_repo_token"
            } else {
                "ghs_test_installation_token"
            };
            ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "token": token,
                "expires_at": "2030-01-01T00:00:00Z"
            }))
        })
        .mount(server)
        .await;

    Mock::given(method("GET"))
        .and(path_regex(r"^/app/installations/\d+$"))
        .respond_with(|req: &wiremock::Request| {
            let installation_id = installation_id_from_url(&req.url);
            let created_at = if installation_id >= OLD_ID_BASE {
                chrono::Utc::now() - chrono::Duration::hours(1)
            } else {
                chrono::Utc::now()
            };
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": installation_id,
                "account": { "login": "acme" },
                "created_at": created_at.to_rfc3339(),
            }))
        })
        .mount(server)
        .await;

    Mock::given(method("GET"))
        .and(path("/installation/repositories"))
        .and(header(
            "authorization",
            "Bearer ghs_test_installation_token",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "total_count": 1,
            "repositories": [{
                "full_name": "acme/backend",
                "owner": { "login": "acme" }
            }]
        })))
        .mount(server)
        .await;

    Mock::given(method("GET"))
        .and(path("/installation/repositories"))
        .and(header("authorization", "Bearer ghs_no_repo_token"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "total_count": 0, "repositories": [] })),
        )
        .mount(server)
        .await;

    for (token, count) in [
        ("Bearer ghs_multi_repo_token", MULTI_REPO_COUNT),
        ("Bearer ghs_huge_repo_token", HUGE_REPO_COUNT),
    ] {
        mount_paged_installation_repositories(server, token, count).await;
    }

    Mock::given(method("DELETE"))
        .and(path_regex(r"^/app/installations/\d+$"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1..)
        .mount(server)
        .await;

    // インストール時のユーザー認可。code を交換してユーザーアクセストークンにし、
    // そのユーザーが見えるインストールを返す。code は `user-<installation_id>` 形式で、
    // 「その installation を入れた本人」を表す（別 ID の code を使えば他人になる）。
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .respond_with(|req: &wiremock::Request| {
            let code = url::form_urlencoded::parse(&req.body)
                .find(|(key, _)| key == "code")
                .map(|(_, value)| value.into_owned())
                .unwrap_or_default();
            if code == FLAKY_CODE {
                // 拒否ではなく GitHub 側の不調。呼び出し側が両者を分けているかを見る。
                return ResponseTemplate::new(500).set_body_string("upstream error");
            }
            match user_token_for_code(&code) {
                Some(token) => ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "access_token": token,
                    "token_type": "bearer",
                    "scope": ""
                })),
                // GitHub は無効な code でも 200 を返し、error フィールドで伝えてくる。
                None => ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "error": "bad_verification_code",
                    "error_description": "The code passed is incorrect or expired."
                })),
            }
        })
        .mount(server)
        .await;

    Mock::given(method("GET"))
        .and(path("/user/installations"))
        .respond_with(|req: &wiremock::Request| {
            // トークンは `ghu_` の後ろに、見えるインストールの ID を `_` 区切りで持つ
            // （`ghu_member_<id>` の `member` や `ghu_none` のように、数でない部分は読み飛ばす）。
            let installations: Vec<serde_json::Value> = req
                .headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix("Bearer ghu_"))
                .into_iter()
                .flat_map(|ids| ids.split('_'))
                .filter_map(|id| id.parse::<i64>().ok())
                .map(|id| serde_json::json!({ "id": id }))
                .collect();
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "total_count": installations.len(),
                "installations": installations,
            }))
        })
        .mount(server)
        .await;

    // 利用者から見た、インストール配下のリポジトリ。中身は installation id の帯で決め、
    // インストール側の一覧（`/installation/repositories`）と揃える。admin 権限は
    // ユーザートークンで出し分ける（`ghu_member_…` は最後の 1 件だけ admin でない）。
    Mock::given(method("GET"))
        .and(path_regex(r"^/user/installations/\d+/repositories$"))
        .respond_with(|req: &wiremock::Request| {
            let id = installation_id_from_url(&req.url);
            let names: Vec<String> = if id >= HUGE_ID_BASE {
                // 一覧の取得上限（10,000 件）ちょうどまでが見え、その全部の admin。
                // インストール側の最後の 1 件だけが、利用者からは見えない。
                (0..HUGE_REPO_COUNT - 1)
                    .map(|i| format!("repo-{i}"))
                    .collect()
            } else if id >= OLD_ID_BASE {
                (0..MULTI_REPO_COUNT).map(|i| format!("repo-{i}")).collect()
            } else if id >= NO_REPO_ID_BASE {
                Vec::new()
            } else if id >= MULTI_REPO_ID_BASE {
                (0..MULTI_REPO_COUNT).map(|i| format!("repo-{i}")).collect()
            } else {
                vec!["backend".to_owned()]
            };
            let member = req
                .headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.starts_with("Bearer ghu_member_"));
            let number = |key: &str, fallback: usize| -> usize {
                req.url
                    .query_pairs()
                    .find(|(name, _)| name == key)
                    .and_then(|(_, value)| value.parse().ok())
                    .unwrap_or(fallback)
            };
            let per_page = number("per_page", 30);
            let start = (number("page", 1) - 1) * per_page;
            let last = names.len().saturating_sub(1);
            let repositories: Vec<serde_json::Value> = names
                .iter()
                .enumerate()
                .skip(start)
                .take(per_page)
                .map(|(i, name)| {
                    serde_json::json!({
                        "name": name,
                        "full_name": format!("acme/{name}"),
                        "owner": { "login": "acme" },
                        "permissions": { "admin": !(member && i == last), "push": true, "pull": true }
                    })
                })
                .collect();
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "total_count": names.len(),
                "repositories": repositories,
            }))
        })
        .mount(server)
        .await;
}

/// このトークンのインストールが見えるリポジトリを、`count` 件ぶんページングして返す。
/// 1 ページ（100 件）に収まらない件数を渡して、ページングを踏ませる。
async fn mount_paged_installation_repositories(
    server: &MockServer,
    authorization: &'static str,
    count: usize,
) {
    Mock::given(method("GET"))
        .and(path("/installation/repositories"))
        .and(header("authorization", authorization))
        .respond_with(move |req: &wiremock::Request| {
            let number = |key: &str, fallback: usize| -> usize {
                req.url
                    .query_pairs()
                    .find(|(name, _)| name == key)
                    .and_then(|(_, value)| value.parse().ok())
                    .unwrap_or(fallback)
            };
            let per_page = number("per_page", 30);
            let start = (number("page", 1) - 1) * per_page;
            let repositories: Vec<serde_json::Value> = (start..count.min(start + per_page))
                .map(|i| {
                    serde_json::json!({
                        "full_name": format!("acme/repo-{i}"),
                        "owner": { "login": "acme" }
                    })
                })
                .collect();
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "total_count": count,
                "repositories": repositories,
            }))
        })
        .mount(server)
        .await;
}

async fn delete_installation_count(server: &MockServer, installation_id: i64) -> usize {
    let expected_path = format!("/app/installations/{installation_id}");
    server
        .received_requests()
        .await
        .expect("received GitHub mock requests")
        .iter()
        .filter(|request| {
            request.method == wiremock::http::Method::DELETE && request.url.path() == expected_path
        })
        .count()
}

/// この認可コードは交換のたびに GitHub 側の不調（500）を返す。
const FLAKY_CODE: &str = "flaky-code";

/// テスト用の認可コードが表すインストール（`user-<installation_id>`）。
fn user_code_installation_id(code: &str) -> Option<i64> {
    code.strip_prefix("user-").and_then(|id| id.parse().ok())
}

/// 見えるインストールが 1 件も無い利用者の認可コード。
const NO_INSTALLATIONS_CODE: &str = "nobody";

/// テスト用の認可コードを交換して得られるユーザーアクセストークン。
///
/// - `user-<id>`: そのインストールが見え、配下の全リポジトリの admin
/// - `member-<id>`: そのインストールが見えるが、配下の最後の 1 件だけ admin でない
/// - `multi-<a>-<b>`: 2 つのインストールが見え、どちらも全リポジトリの admin
/// - `nobody`（[`NO_INSTALLATIONS_CODE`]）は、見えるインストールが無い
fn user_token_for_code(code: &str) -> Option<String> {
    if code == NO_INSTALLATIONS_CODE {
        return Some("ghu_none".to_owned());
    }
    if let Some(id) = user_code_installation_id(code) {
        return Some(format!("ghu_{id}"));
    }
    if let Some(id) = code
        .strip_prefix("member-")
        .and_then(|id| id.parse::<i64>().ok())
    {
        return Some(format!("ghu_member_{id}"));
    }
    let ids: Vec<i64> = code
        .strip_prefix("multi-")?
        .split('-')
        .map(|id| id.parse::<i64>())
        .collect::<Result<_, _>>()
        .ok()?;
    Some(format!(
        "ghu_{}",
        ids.iter()
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join("_")
    ))
}

/// そのインストールを入れた本人であることを示す認可コード。
fn owner_code(installation_id: i64) -> String {
    format!("user-{installation_id}")
}

/// この値以上の installation id は「複数リポジトリが見えるインストール」として扱う。
const MULTI_REPO_ID_BASE: i64 = 1_500_000_000_000;
/// 複数リポジトリのインストールが見せる件数。1 ページ（100 件）を超える値にして、
/// ページングが効いていないと 100 件で切れることを検出できるようにしている。
const MULTI_REPO_COUNT: usize = 130;
/// この値以上は「1 件も見えないインストール」。
const NO_REPO_ID_BASE: i64 = 2_500_000_000_000;
/// この値以上は「作成から時間が経った、複数リポジトリのインストール」。
/// 新規インストール扱いの鮮度チェック（state の TTL 内に作成されたもののみ）に落ちる。
const OLD_ID_BASE: i64 = 3_500_000_000_000;

fn installation_id_from_url(url: &url::Url) -> i64 {
    url.path_segments()
        .and_then(|mut segments| segments.find_map(|segment| segment.parse::<i64>().ok()))
        .unwrap_or(0)
}

fn unique_multi_repo_installation_id() -> i64 {
    MULTI_REPO_ID_BASE + (Uuid::new_v4().as_u128() % 900_000_000_000) as i64
}

fn unique_no_repo_installation_id() -> i64 {
    NO_REPO_ID_BASE + (Uuid::new_v4().as_u128() % 900_000_000_000) as i64
}

/// この値以上は「一覧の取得上限（100 件 × 100 ページ）を 1 件だけ超えるインストール」。
const HUGE_ID_BASE: i64 = 4_500_000_000_000;
/// 取得上限の 10,000 件を越える件数。上限ちょうどでは、打ち切りを全件として扱う不具合が隠れる。
const HUGE_REPO_COUNT: usize = 10_001;

fn unique_huge_installation_id() -> i64 {
    HUGE_ID_BASE + (Uuid::new_v4().as_u128() % 900_000_000_000) as i64
}

fn unique_old_installation_id() -> i64 {
    OLD_ID_BASE + (Uuid::new_v4().as_u128() % 900_000_000_000) as i64
}

fn repositories_path(tp: &TestTenantProject) -> String {
    format!(
        "/v1/tenants/{}/projects/{}/github/repositories",
        tp.tenant_id, tp.project_id
    )
}

/// 選択トークンはクエリではなくヘッダーで送る
/// （クエリだと backend とその手前のプロキシのアクセスログに残る）。
async fn get_repositories(
    app: &TestApp,
    tp: &TestTenantProject,
    select_token: &str,
) -> reqwest::Response {
    app.session_client()
        .get(format!("{}{}", app.base_url(), repositories_path(tp)))
        .header("X-Github-Select-Token", select_token)
        .send()
        .await
        .expect("repositories request")
}

fn connect_path(tp: &TestTenantProject) -> String {
    format!(
        "/v1/tenants/{}/projects/{}/github/connect",
        tp.tenant_id, tp.project_id
    )
}

/// 選択トークンはクエリではなくフラグメントで返る（アクセスログ・Referer に残さないため）。
fn select_token_from_location(location: &str) -> String {
    let fragment = url::Url::parse(location)
        .expect("redirect location")
        .fragment()
        .expect("redirect fragment")
        .to_owned();
    url::form_urlencoded::parse(fragment.as_bytes())
        .find(|(key, _)| key == "github_select")
        .map(|(_, value)| value.into_owned())
        .expect("github_select fragment param")
}

fn install_path(tp: &TestTenantProject) -> String {
    format!(
        "/v1/tenants/{}/projects/{}/github/install",
        tp.tenant_id, tp.project_id
    )
}

/// 既定では「本人が入れたインストール」の認可コード付きで叩く。
fn callback_path(state: &str, installation_id: i64) -> String {
    callback_path_with_code(state, installation_id, &owner_code(installation_id))
}

fn callback_path_with_code(state: &str, installation_id: i64, code: &str) -> String {
    format!("/v1/github/callback?state={state}&installation_id={installation_id}&code={code}")
}

/// ユーザー認可を通っていない（App 設定が古い・直接叩かれた）ときの callback。
fn callback_path_without_code(state: &str, installation_id: i64) -> String {
    format!("/v1/github/callback?state={state}&installation_id={installation_id}")
}

fn state_from_install_url(url: &str) -> String {
    url::Url::parse(url)
        .expect("install url")
        .query_pairs()
        .find(|(key, _)| key == "state")
        .map(|(_, value)| value.into_owned())
        .expect("state query param in install url")
}

/// GET /install を呼び、200 OK + JSON body から state トークンを取り出す。
async fn get_install_state(app: &TestApp, tp: &TestTenantProject) -> String {
    let response = app.get_with_session(&install_path(tp)).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "install should return 200"
    );
    let body: serde_json::Value = response.json().await.expect("install json body");
    let url = body["url"].as_str().expect("install url field");
    assert!(url.contains("github.com/apps/task-app/installations/new"));
    assert!(url.contains("state="));
    state_from_install_url(url)
}

fn integration_path(tp: &TestTenantProject) -> String {
    format!(
        "/v1/tenants/{}/projects/{}/github/integration",
        tp.tenant_id, tp.project_id
    )
}

fn installations_path(tp: &TestTenantProject) -> String {
    format!(
        "/v1/tenants/{}/projects/{}/github/installations",
        tp.tenant_id, tp.project_id
    )
}

fn reuse_path(tp: &TestTenantProject) -> String {
    format!(
        "/v1/tenants/{}/projects/{}/github/reuse",
        tp.tenant_id, tp.project_id
    )
}

/// 再利用候補を取得する（200 を前提に配列を返す）。
async fn reusable_installations(app: &TestApp, tp: &TestTenantProject) -> Vec<serde_json::Value> {
    let response = app.get_with_session(&installations_path(tp)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value = response.json().await.expect("installations json");
    body["installations"]
        .as_array()
        .expect("installations array")
        .clone()
}

async fn post_reuse(app: &TestApp, tp: &TestTenantProject, source: Uuid) -> reqwest::Response {
    app.post_json_with_session(
        &reuse_path(tp),
        serde_json::json!({ "source_integration_id": source }),
    )
    .await
}

/// 再利用を開始して選択トークンを受け取る（200 を前提にする）。
async fn reuse_token(app: &TestApp, tp: &TestTenantProject, source: Uuid) -> String {
    let response = post_reuse(app, tp, source).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value = response.json().await.expect("reuse json");
    body["select_token"]
        .as_str()
        .expect("select_token")
        .to_owned()
}

async fn connect(
    app: &TestApp,
    tp: &TestTenantProject,
    select_token: &str,
    repo_name: &str,
) -> reqwest::Response {
    app.post_json_with_session(
        &connect_path(tp),
        serde_json::json!({
            "select_token": select_token,
            "repo_owner": "acme",
            "repo_name": repo_name
        }),
    )
    .await
}

async fn find_integration(
    app: &TestApp,
    tp: &TestTenantProject,
) -> Option<service::forge::integration::GithubIntegration> {
    service::forge::integration::find_github_for_project(&app.state.db, tp.project_id)
        .await
        .expect("query integration")
}

async fn insert_project_in_tenant(app: &TestApp, tenant_id: Uuid) -> TestTenantProject {
    let project_id = Uuid::new_v4();
    projects::ActiveModel {
        id: Set(project_id),
        name: Set("github-test".into()),
        description: Set(String::new()),
        tenant_id: Set(tenant_id),
        icon_emoji: Set(None),
        icon_url: Set(None),
        icon_storage_key: Set(None),
        key: Set(format!("R{}", project_id.to_string()[..8].to_uppercase())),
        personal_owner_id: Set(None),
        inherit_tenant_members: Set(true),
        default_status_id: Set(None),
        default_done_status_id: Set(None),
        is_public: Set(false),
        public_attachments: Set(false),
        public_reviews: Set(false),
        auto_progress_on_done: Set(false),
    }
    .insert(&app.state.db)
    .await
    .expect("insert project");
    TestTenantProject {
        tenant_id,
        project_id,
    }
}

/// 既存の連携行を DB へ直に作る（そのプロジェクトが過去に連携した状態の用意）。
async fn insert_integration(
    app: &TestApp,
    tp: &TestTenantProject,
    user_id: Uuid,
    installation_id: i64,
    repo_name: &str,
) -> forge_integrations::Model {
    crate::common::insert_github_integration(
        &app.state.db,
        tp.project_id,
        installation_id,
        "acme",
        repo_name,
        user_id,
    )
    .await
}

/// この installation のトークン発行だけ、指定の応答に差し替える（既定のモックより優先）。
async fn override_access_token(
    server: &MockServer,
    installation_id: i64,
    response: ResponseTemplate,
    times: Option<u64>,
) {
    let mock = Mock::given(method("POST"))
        .and(path(format!(
            "/app/installations/{installation_id}/access_tokens"
        )))
        .respond_with(response)
        .with_priority(1);
    match times {
        Some(n) => mock.up_to_n_times(n).mount(server).await,
        None => mock.mount(server).await,
    }
}

fn authorize_path(tp: &TestTenantProject) -> String {
    format!(
        "/v1/tenants/{}/projects/{}/github/authorize",
        tp.tenant_id, tp.project_id
    )
}

fn authorized_installations_path(tp: &TestTenantProject) -> String {
    format!(
        "/v1/tenants/{}/projects/{}/github/authorized-installations",
        tp.tenant_id, tp.project_id
    )
}

fn authorized_select_path(tp: &TestTenantProject) -> String {
    format!(
        "/v1/tenants/{}/projects/{}/github/authorized-installations/select",
        tp.tenant_id, tp.project_id
    )
}

/// ユーザー認可からの戻り。インストール画面を通らないので `installation_id` は付かない。
fn authorize_callback_path(state: &str, code: &str) -> String {
    format!("/v1/github/callback?state={state}&code={code}")
}

/// GET /authorize を呼び、GitHub のユーザー認可の URL から state を取り出す。
async fn get_authorize_state(app: &TestApp, tp: &TestTenantProject) -> String {
    let response = app.get_with_session(&authorize_path(tp)).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "authorize should return 200"
    );
    let body: serde_json::Value = response.json().await.expect("authorize json body");
    let url = body["url"].as_str().expect("authorize url field");
    assert!(
        url.starts_with("https://github.com/login/oauth/authorize?client_id="),
        "unexpected authorize url: {url}"
    );
    assert!(
        !url.contains("redirect_uri"),
        "redirect_uri は付けない（App に登録した Callback URL の 1 件目へ戻す）: {url}"
    );
    state_from_install_url(url)
}

/// callback を叩いて、リダイレクト先を返す（リダイレクトであることを前提にする）。
async fn redirect_location(app: &TestApp, path: &str) -> String {
    let response = app.get_with_session(path).await;
    let status = response.status();
    assert!(
        status == StatusCode::FOUND || status == StatusCode::TEMPORARY_REDIRECT,
        "expected a redirect, got {status}"
    );
    response
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .expect("location header")
}

/// 認可トークンはクエリではなくフラグメントで返る（選択トークンと同じ扱い）。
fn authorize_token_from_location(location: &str) -> String {
    let parsed = url::Url::parse(location).expect("redirect location");
    assert!(
        !parsed.query_pairs().any(|(key, _)| key == "github_error"),
        "unexpected redirect location: {location}"
    );
    let fragment = parsed
        .fragment()
        .unwrap_or_else(|| panic!("redirect fragment missing: {location}"))
        .to_owned();
    url::form_urlencoded::parse(fragment.as_bytes())
        .find(|(key, _)| key == "github_installations")
        .map(|(_, value)| value.into_owned())
        .expect("github_installations fragment param")
}

/// GET /authorize → callback（`code` と `state` だけ）を通して、認可トークンを受け取る。
async fn authorize_token(app: &TestApp, tp: &TestTenantProject, code: &str) -> String {
    let state = get_authorize_state(app, tp).await;
    let location = redirect_location(app, &authorize_callback_path(&state, code)).await;
    authorize_token_from_location(&location)
}

/// 認可トークンはクエリではなくヘッダーで送る。
async fn get_authorized_installations(
    app: &TestApp,
    tp: &TestTenantProject,
    authorize_token: &str,
) -> reqwest::Response {
    app.session_client()
        .get(format!(
            "{}{}",
            app.base_url(),
            authorized_installations_path(tp)
        ))
        .header("X-Github-Authorize-Token", authorize_token)
        .send()
        .await
        .expect("authorized installations request")
}

/// 候補の一覧を取得する（200 を前提に配列を返す）。
async fn authorized_candidates(
    app: &TestApp,
    tp: &TestTenantProject,
    authorize_token: &str,
) -> Vec<serde_json::Value> {
    let response = get_authorized_installations(app, tp, authorize_token).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value = response
        .json()
        .await
        .expect("authorized installations json");
    body["installations"]
        .as_array()
        .expect("installations array")
        .clone()
}

/// 候補が 1 件であることを前提に、その `candidate_id` を返す。
async fn only_candidate(app: &TestApp, tp: &TestTenantProject, authorize_token: &str) -> Uuid {
    let candidates = authorized_candidates(app, tp, authorize_token).await;
    assert_eq!(candidates.len(), 1, "candidates: {candidates:?}");
    candidates[0]["candidate_id"]
        .as_str()
        .expect("candidate_id")
        .parse()
        .expect("candidate_id uuid")
}

async fn post_authorized_select(
    app: &TestApp,
    tp: &TestTenantProject,
    authorize_token: &str,
    candidate_id: Uuid,
) -> reqwest::Response {
    app.post_json_with_session(
        &authorized_select_path(tp),
        serde_json::json!({
            "authorize_token": authorize_token,
            "candidate_id": candidate_id
        }),
    )
    .await
}

/// ステータスと、エラー本文の `message` を確かめる。選択トークンが返っていないことも見る。
async fn assert_select_rejected(response: reqwest::Response, status: StatusCode, message: &str) {
    assert_eq!(response.status(), status);
    let body: serde_json::Value = response.json().await.expect("error json");
    assert_eq!(body["message"], message, "unexpected body: {body}");
    assert!(
        body.get("select_token").is_none(),
        "unexpected body: {body}"
    );
}

/// この installation の「利用者から見たリポジトリ一覧」だけ、指定の応答に差し替える。
async fn override_user_repositories(
    server: &MockServer,
    installation_id: i64,
    response: ResponseTemplate,
    times: Option<u64>,
) {
    let mock = Mock::given(method("GET"))
        .and(path(format!(
            "/user/installations/{installation_id}/repositories"
        )))
        .respond_with(response)
        .with_priority(1);
    match times {
        Some(n) => mock.up_to_n_times(n).mount(server).await,
        None => mock.mount(server).await,
    }
}

/// 16. 他のテナントで連携済みのインストールを、別のテナントから連携できる（TASK-593）。
///
/// インストール済みのアカウント・組織へ GitHub のインストール画面から進むと、既存の
/// インストールの設定画面になり、callback に戻っても鮮度チェックで弾かれる。GitHub の
/// ユーザー認可で利用者を確かめ、その利用者が見えるインストールから選ぶ経路で連携する。
async fn authorize_flow_scenarios(app: &mut TestApp, mock_server: &MockServer) {
    // テナント A が、作成から 600 秒を超えたインストールを連携済み。
    let owner_a = app.insert_user(false, false).await;
    let tp_a = app.insert_tenant_project(owner_a.id).await;
    let shared_id = unique_old_installation_id();
    insert_integration(app, &tp_a, owner_a.id, shared_id, "repo-0").await;

    let owner_b = app.insert_user(false, false).await;
    let tp_b = app.insert_tenant_project(owner_b.id).await;
    app.login_session(&owner_b.email, &owner_b.password).await;

    // 対照: 同じインストールをインストール画面の経路（`kind = Install`）で通すと、
    // 今までどおり鮮度チェックで弾かれる（経路は state の種別で決まる）。
    {
        let state = get_install_state(app, &tp_b).await;
        let location = redirect_location(app, &callback_path(&state, shared_id)).await;
        assert!(
            location.contains("github_error=installation_rejected"),
            "unexpected redirect location: {location}"
        );
        assert!(find_integration(app, &tp_b).await.is_none());
    }

    // 回帰: テナント B のオーナーが、ユーザー認可の経路で同じインストールを連携できる。
    {
        let state = get_authorize_state(app, &tp_b).await;
        let callback = authorize_callback_path(&state, &owner_code(shared_id));
        let location = redirect_location(app, &callback).await;
        let token = authorize_token_from_location(&location);
        assert!(
            !location.contains("ghu_"),
            "ユーザーアクセストークンを URL に出さない: {location}"
        );
        // state は 1 回で消費される
        assert_eq!(
            app.get_with_session(&callback).await.status(),
            StatusCode::BAD_REQUEST
        );

        // 認可トークンの中身: ユーザーアクセストークンは平文で置かない
        let stored =
            github_oauth_state::peek_authorized_installations(&app.state.redis_client, &token)
                .await
                .expect("peek authorized installations")
                .expect("authorized installations payload");
        let stored_json = serde_json::to_string(&stored).expect("serialize payload");
        assert!(
            !stored_json.contains("ghu_"),
            "ユーザーアクセストークンの平文を Redis に置かない: {stored_json}"
        );
        assert_eq!(stored.user_id, owner_b.id);
        assert_eq!(
            stored
                .installations
                .iter()
                .map(|i| i.installation_id)
                .collect::<Vec<_>>(),
            vec![shared_id]
        );

        let listed = get_authorized_installations(app, &tp_b, &token).await;
        assert_eq!(listed.status(), StatusCode::OK);
        assert_eq!(
            listed
                .headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let listed_body = listed.text().await.expect("authorized installations body");
        assert!(
            !listed_body.contains(&shared_id.to_string()),
            "installation_id は返さない: {listed_body}"
        );
        let listed_json: serde_json::Value =
            serde_json::from_str(&listed_body).expect("authorized installations json");
        assert_eq!(listed_json["installations"][0]["account_login"], "acme");

        // 一覧はトークンを消さない
        let candidate = only_candidate(app, &tp_b, &token).await;

        let selected = post_authorized_select(app, &tp_b, &token, candidate).await;
        assert_eq!(selected.status(), StatusCode::OK);
        assert_eq!(
            selected
                .headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let selected_body: serde_json::Value = selected.json().await.expect("select json");
        let select_token = selected_body["select_token"]
            .as_str()
            .expect("select_token")
            .to_owned();

        // 以降は既存の経路（一覧 → 確定）。インストール側もユーザー側も 1 ページ
        // （100 件）を超えるので、2 ページ目を落とすと上の選択が 403 になる。
        let repositories = get_repositories(app, &tp_b, &select_token).await;
        assert_eq!(repositories.status(), StatusCode::OK);
        let repositories: serde_json::Value = repositories.json().await.expect("repos json");
        assert_eq!(
            repositories["repositories"]
                .as_array()
                .expect("repositories array")
                .len(),
            MULTI_REPO_COUNT
        );
        assert_eq!(
            connect(app, &tp_b, &select_token, "repo-129")
                .await
                .status(),
            StatusCode::NO_CONTENT
        );
        let row = find_integration(app, &tp_b)
            .await
            .expect("tenant B integration row");
        assert_eq!(row.installation_id, shared_id);
        assert_eq!(row.repo_owner, "acme");
        assert_eq!(row.repo_name, "repo-129");
        assert_eq!(row.created_by, owner_b.id);
        // テナント A の連携はそのまま
        let row_a = find_integration(app, &tp_a)
            .await
            .expect("tenant A integration row");
        assert_eq!(row_a.installation_id, shared_id);
        assert_eq!(row_a.repo_name, "repo-0");

        // 選択のあとも認可トークンは残る（別の候補を選び直せる）
        assert_eq!(
            post_authorized_select(app, &tp_b, &token, candidate)
                .await
                .status(),
            StatusCode::OK
        );
    }

    // 以降の拒否系は、同じテナント B の未連携のプロジェクトで見る。
    let tp_b2 = insert_project_in_tenant(app, tp_b.tenant_id).await;

    // 1 件でも admin でないリポジトリがあれば連携させない。admin でない 1 件は 2 ページ目に
    // ある（130 件の最後）ので、ユーザー側の 2 ページ目を読んでいないと見落とす。
    {
        let installation_id = unique_old_installation_id();
        let token = authorize_token(app, &tp_b2, &format!("member-{installation_id}")).await;
        let candidate = only_candidate(app, &tp_b2, &token).await;
        assert_select_rejected(
            post_authorized_select(app, &tp_b2, &token, candidate).await,
            StatusCode::FORBIDDEN,
            "github-installation-admin-required",
        )
        .await;

        // 対照: 同じインストールでも、全リポジトリの admin なら通る
        let token = authorize_token(app, &tp_b2, &owner_code(installation_id)).await;
        let candidate = only_candidate(app, &tp_b2, &token).await;
        assert_eq!(
            post_authorized_select(app, &tp_b2, &token, candidate)
                .await
                .status(),
            StatusCode::OK
        );
    }

    // リポジトリが 1 件も見えないインストールは、任せる範囲を確かめられない → 409
    {
        let installation_id = unique_no_repo_installation_id();
        let token = authorize_token(app, &tp_b2, &owner_code(installation_id)).await;
        let candidate = only_candidate(app, &tp_b2, &token).await;
        assert_select_rejected(
            post_authorized_select(app, &tp_b2, &token, candidate).await,
            StatusCode::CONFLICT,
            "github-installation-no-repositories",
        )
        .await;
    }

    // 一覧の取得上限（100 件 × 100 ページ）を超えるインストールは、全件を確かめられない → 409。
    // インストール側は 10,001 件、利用者は先頭の 10,000 件の全部の admin で、最後の 1 件は
    // 見えない。打ち切られた 10,000 件どうしを比べると一致してしまうので、GitHub の総数と
    // 合わない一覧では選択トークンを発行しない。
    {
        let installation_id = unique_huge_installation_id();
        let token = authorize_token(app, &tp_b2, &owner_code(installation_id)).await;
        let candidate = only_candidate(app, &tp_b2, &token).await;
        assert_select_rejected(
            post_authorized_select(app, &tp_b2, &token, candidate).await,
            StatusCode::CONFLICT,
            "github-installation-repositories-incomplete",
        )
        .await;
    }

    // ユーザー側の一覧が総数に届かないまま終わったときも、部分的な一覧では認可しない → 409。
    // 対照: 同じインストールで一覧が揃えば通る。
    {
        let installation_id = unique_installation_id();
        let token = authorize_token(app, &tp_b2, &owner_code(installation_id)).await;
        let candidate = only_candidate(app, &tp_b2, &token).await;
        override_user_repositories(
            mock_server,
            installation_id,
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "total_count": 2,
                "repositories": [{
                    "name": "backend",
                    "owner": { "login": "acme" },
                    "permissions": { "admin": true }
                }]
            })),
            Some(1),
        )
        .await;
        assert_select_rejected(
            post_authorized_select(app, &tp_b2, &token, candidate).await,
            StatusCode::CONFLICT,
            "github-installation-repositories-incomplete",
        )
        .await;
        assert_eq!(
            post_authorized_select(app, &tp_b2, &token, candidate)
                .await
                .status(),
            StatusCode::OK
        );
    }

    // 候補に無い candidate_id / でたらめなトークン / トークン無し → 400
    {
        let installation_id = unique_installation_id();
        let token = authorize_token(app, &tp_b2, &owner_code(installation_id)).await;
        assert_eq!(
            post_authorized_select(app, &tp_b2, &token, Uuid::new_v4())
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
        let candidate = only_candidate(app, &tp_b2, &token).await;
        assert_eq!(
            post_authorized_select(app, &tp_b2, "bogus-token", candidate)
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            get_authorized_installations(app, &tp_b2, "bogus-token")
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            app.get_with_session(&authorized_installations_path(&tp_b2))
                .await
                .status(),
            StatusCode::BAD_REQUEST,
            "ヘッダーが無ければ 400"
        );

        // 同じ利用者でも、トークンに束縛されていない別プロジェクトのパスでは使えない（400）
        assert_eq!(
            get_authorized_installations(app, &tp_b, &token)
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            post_authorized_select(app, &tp_b, &token, candidate)
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );

        // 別の利用者に束縛されたトークンは、オーナー本人のセッションでも使えない（403）。
        // 実際の他人はオーナーでないので `require_tenant_owner` で先に落ちる。トークン側の
        // 利用者の照合を見るため、「user_id だけ別人のトークン」を本人のセッションで使う。
        let stranger = app.insert_user(false, false).await;
        let stranger_token = github_oauth_state::new_state_token();
        let stranger_candidate = Uuid::new_v4();
        github_oauth_state::store_authorized_installations(
            &app.state.redis_client,
            &stranger_token,
            &github_oauth_state::AuthorizedInstallationsPayload {
                tenant_id: tp_b2.tenant_id,
                project_id: tp_b2.project_id,
                user_id: stranger.id,
                user_token_enc: "unused".into(),
                installations: vec![github_oauth_state::AuthorizedInstallation {
                    candidate_id: stranger_candidate,
                    installation_id,
                    account_login: "acme".into(),
                }],
            },
        )
        .await
        .expect("store authorized installations");
        assert_eq!(
            get_authorized_installations(app, &tp_b2, &stranger_token)
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            post_authorized_select(app, &tp_b2, &stranger_token, stranger_candidate)
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
        app.cleanup_user(stranger.id).await;

        // 対照: 正しいトークンとパスなら通る（上の拒否が過剰でないこと）
        assert_eq!(
            post_authorized_select(app, &tp_b2, &token, candidate)
                .await
                .status(),
            StatusCode::OK
        );
    }

    // インストールが GitHub 側で消えている → 410
    {
        let installation_id = unique_installation_id();
        let token = authorize_token(app, &tp_b2, &owner_code(installation_id)).await;
        let candidate = only_candidate(app, &tp_b2, &token).await;
        override_access_token(
            mock_server,
            installation_id,
            ResponseTemplate::new(404).set_body_string("Not Found"),
            None,
        )
        .await;
        assert_eq!(
            post_authorized_select(app, &tp_b2, &token, candidate)
                .await
                .status(),
            StatusCode::GONE
        );
    }

    // ユーザーアクセストークンが無効（GitHub が 401）→ 400（認可からやり直す）。
    // 利用者からインストールが見えなくなった（404）→ 403。
    {
        let installation_id = unique_installation_id();
        let token = authorize_token(app, &tp_b2, &owner_code(installation_id)).await;
        let candidate = only_candidate(app, &tp_b2, &token).await;
        override_user_repositories(
            mock_server,
            installation_id,
            ResponseTemplate::new(401).set_body_string("Bad credentials"),
            Some(1),
        )
        .await;
        assert_eq!(
            post_authorized_select(app, &tp_b2, &token, candidate)
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
        override_user_repositories(
            mock_server,
            installation_id,
            ResponseTemplate::new(404).set_body_string("Not Found"),
            Some(1),
        )
        .await;
        assert_select_rejected(
            post_authorized_select(app, &tp_b2, &token, candidate).await,
            StatusCode::FORBIDDEN,
            "github-installation-admin-required",
        )
        .await;
    }

    // GitHub の一時障害は 5xx。認可トークンは残り、同じトークンで再試行すると通る。
    {
        let installation_id = unique_installation_id();
        let token = authorize_token(app, &tp_b2, &owner_code(installation_id)).await;
        let candidate = only_candidate(app, &tp_b2, &token).await;
        override_user_repositories(
            mock_server,
            installation_id,
            ResponseTemplate::new(500).set_body_string("upstream error"),
            Some(1),
        )
        .await;
        let failed = post_authorized_select(app, &tp_b2, &token, candidate).await;
        assert!(
            failed.status().is_server_error(),
            "一時障害を 4xx にしない: {}",
            failed.status()
        );
        assert_eq!(
            post_authorized_select(app, &tp_b2, &token, candidate)
                .await
                .status(),
            StatusCode::OK
        );
    }

    // 複数のインストールが見える利用者には、その全部が候補に出る。
    // クエリに他人の installation_id を足しても、候補は GitHub が答えたものだけ。
    {
        let first = unique_installation_id();
        let second = unique_multi_repo_installation_id();
        let token = authorize_token(app, &tp_b2, &format!("multi-{first}-{second}")).await;
        let candidates = authorized_candidates(app, &tp_b2, &token).await;
        assert_eq!(candidates.len(), 2, "candidates: {candidates:?}");

        let injected = unique_installation_id();
        let state = get_authorize_state(app, &tp_b2).await;
        let location = redirect_location(
            app,
            &format!(
                "{}&installation_id={injected}",
                authorize_callback_path(&state, &owner_code(first))
            ),
        )
        .await;
        let token = authorize_token_from_location(&location);
        let stored =
            github_oauth_state::peek_authorized_installations(&app.state.redis_client, &token)
                .await
                .expect("peek authorized installations")
                .expect("authorized installations payload");
        assert_eq!(
            stored
                .installations
                .iter()
                .map(|i| i.installation_id)
                .collect::<Vec<_>>(),
            vec![first]
        );
    }

    // callback の失敗は、設定画面へ理由付きで戻す。
    {
        let app: &TestApp = app;
        let reason_for = async |query: &str| -> String {
            let state = get_authorize_state(app, &tp_b2).await;
            redirect_location(app, &format!("/v1/github/callback?state={state}&{query}")).await
        };
        // 利用者が GitHub の画面で拒否した（code が無く error が付く）
        let location = reason_for("error=access_denied").await;
        assert!(
            location.contains("github_error=authorization_denied"),
            "unexpected redirect location: {location}"
        );
        // code も error も無い
        let location = reason_for("setup_action=install").await;
        assert!(
            location.contains("github_error=authorization_denied"),
            "unexpected redirect location: {location}"
        );
        // 無効な code
        let location = reason_for("code=invalid-code").await;
        assert!(
            location.contains("github_error=authorization_denied"),
            "unexpected redirect location: {location}"
        );
        // 拒否ではなく GitHub 側の不調
        let location = reason_for(&format!("code={FLAKY_CODE}")).await;
        assert!(
            location.contains("github_error=github_unavailable"),
            "unexpected redirect location: {location}"
        );
        // 見えるインストールが 1 件も無い
        let location = reason_for(&format!("code={NO_INSTALLATIONS_CODE}")).await;
        assert!(
            location.contains("github_error=no_installations"),
            "unexpected redirect location: {location}"
        );
        assert!(
            !location.contains("github_installations="),
            "失敗では認可トークンを発行しない: {location}"
        );

        // インストールの経路の state は、installation_id が無ければ認可の経路に入らない
        // （経路は state で決まる）。400 の JSON ではなく理由付きで設定画面へ戻す（TASK-804）
        let install_state = get_install_state(app, &tp_b2).await;
        let location = redirect_location(
            app,
            &authorize_callback_path(&install_state, &owner_code(unique_installation_id())),
        )
        .await;
        assert!(
            location.contains("github_error=installation_missing"),
            "unexpected redirect location: {location}"
        );
        assert!(
            !location.contains("github_installations="),
            "インストールの経路では認可トークンを発行しない: {location}"
        );
    }

    // 別テナントのプロジェクトは 404
    assert_eq!(
        app.get_with_session(&format!(
            "/v1/tenants/{}/projects/{}/github/authorize",
            tp_b.tenant_id, tp_a.project_id
        ))
        .await
        .status(),
        StatusCode::NOT_FOUND
    );

    // 拒否系: 未ログイン・非オーナー・state を始めた利用者と別の利用者
    // （対照の成功系は上の回帰）。
    {
        let installation_id = unique_installation_id();
        let token = authorize_token(app, &tp_b2, &owner_code(installation_id)).await;
        let candidate = only_candidate(app, &tp_b2, &token).await;
        let pending_state = get_authorize_state(app, &tp_b2).await;
        let select_body = serde_json::json!({
            "authorize_token": token,
            "candidate_id": candidate
        });

        app.reset_session_client();
        assert_eq!(
            app.get(&authorize_path(&tp_b2)).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            app.get(&authorized_installations_path(&tp_b2))
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            app.post_json(&authorized_select_path(&tp_b2), select_body.clone())
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );

        let outsider = app.insert_user(false, false).await;
        app.login_session(&outsider.email, &outsider.password).await;
        assert_eq!(
            app.get_with_session(&authorize_path(&tp_b2)).await.status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            get_authorized_installations(app, &tp_b2, &token)
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            app.post_json_with_session(&authorized_select_path(&tp_b2), select_body)
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
        // state を始めた利用者と別の利用者が callback に着地した → 403
        assert_eq!(
            app.get_with_session(&authorize_callback_path(
                &pending_state,
                &owner_code(installation_id)
            ))
            .await
            .status(),
            StatusCode::FORBIDDEN
        );
        app.cleanup_user(outsider.id).await;
    }

    app.cleanup_user(owner_b.id).await;
    app.cleanup_user(owner_a.id).await;
    app.reset_session_client();
}

// serial: GITHUB_API_BASE_URL を OnceLock でキャッシュするため、
// 並列実行すると別テストが先にキャッシュした URL が使われる競合が起きる。
#[serial_test::serial]
#[tokio::test]
async fn github_http_integration_suite() {
    let mock_server = MockServer::start().await;
    // SAFETY: シングルスレッドの初期化前に set_var するため safe。
    // serial アトリビュートにより他テストとの並列実行を防いでいる。
    unsafe {
        std::env::set_var("GITHUB_API_BASE_URL", mock_server.uri());
    }
    // ユーザー認可（code 交換）だけは api.github.com ではなく github.com 側にある。
    // SAFETY: 上と同じ理由（シングルスレッドの初期化前 + serial）。
    unsafe {
        std::env::set_var("GITHUB_OAUTH_BASE_URL", mock_server.uri());
    }
    mount_github_api_mocks(&mock_server).await;

    let mut app = TestApp::new_with_github().await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    // 1. GET /install — URL と state の形は get_install_state が見ている

    // 2. GET /callback 正常系 — /install の state を /callback に渡して DB に integration 作成
    {
        let user = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(user.id).await;
        app.login_session(&user.email, &user.password).await;

        let state_token = get_install_state(&app, &tp).await;

        let installation_id = unique_installation_id();
        let response = app
            .get_with_session(&callback_path(&state_token, installation_id))
            .await;
        let status = response.status();
        let location = response
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body = response.text().await.unwrap_or_default();
        assert!(
            status == StatusCode::FOUND || status == StatusCode::TEMPORARY_REDIRECT,
            "callback failed: status={status} body={body}"
        );

        // 回帰テスト: 戻り先は frontend に実在するルート
        // （display_id / プロジェクトキー基準 + section クエリ）であること。
        // 修正前は /tenants/{uuid}/projects/{uuid}/settings/github（実在しない）だった。
        let tenant = tenants::Entity::find_by_id(tp.tenant_id)
            .one(&app.state.db)
            .await
            .expect("query tenant")
            .expect("tenant row");
        let project = projects::Entity::find_by_id(tp.project_id)
            .one(&app.state.db)
            .await
            .expect("query project")
            .expect("project row");
        let location = location.expect("location header");
        assert!(
            location.ends_with(&format!(
                "/{}/projects/{}/settings?section=integrations",
                tenant.display_id, project.key
            )),
            "unexpected redirect location: {location}"
        );
        assert!(
            !location.contains("/tenants/"),
            "redirect still uses non-existent uuid route: {location}"
        );

        let row =
            service::forge::integration::find_github_for_project(&app.state.db, tp.project_id)
                .await
                .expect("query integration")
                .expect("integration row");
        assert_eq!(row.installation_id, installation_id);
        assert_eq!(row.repo_owner, "acme");
        assert_eq!(row.repo_name, "backend");

        app.cleanup_user(user.id).await;
        app.reset_session_client();
    }

    // 3. GET /callback — 無効な state → 400
    {
        let user = app.insert_user(false, false).await;
        app.login_session(&user.email, &user.password).await;

        let response = app
            .get_with_session(&callback_path(
                "nonexistent-state-token",
                unique_installation_id(),
            ))
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        app.cleanup_user(user.id).await;
        app.reset_session_client();
    }

    // 4. GET /callback — installation_id が state と不一致 → 400
    {
        let user = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(user.id).await;
        app.login_session(&user.email, &user.password).await;

        let bound_id = unique_installation_id();
        let state_token = github_oauth_state::new_state_token();
        github_oauth_state::store_state(
            &app.state.redis_client,
            &state_token,
            &GithubOAuthStatePayload {
                tenant_id: tp.tenant_id,
                project_id: tp.project_id,
                user_id: user.id,
                kind: GithubOAuthStateKind::Install,
                installation_id: Some(bound_id),
            },
        )
        .await
        .expect("store oauth state");

        let response = app
            .get_with_session(&callback_path(&state_token, bound_id + 1))
            .await;
        assert!(
            response.status() == StatusCode::FOUND
                || response.status() == StatusCode::TEMPORARY_REDIRECT
        );
        let location = response
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
            .expect("location header");
        assert!(
            location.contains("github_error=installation_rejected"),
            "unexpected redirect location: {location}"
        );
        assert!(
            service::forge::integration::find_github_for_project(&app.state.db, tp.project_id)
                .await
                .expect("query integration")
                .is_none()
        );

        app.cleanup_user(user.id).await;
        app.reset_session_client();
    }

    // 5. DELETE /integration 正常系
    {
        let user = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(user.id).await;
        app.login_session(&user.email, &user.password).await;

        let state_token = get_install_state(&app, &tp).await;

        let installation_id = unique_installation_id();
        let callback = app
            .get_with_session(&callback_path(&state_token, installation_id))
            .await;
        let cb_status = callback.status();
        assert!(
            cb_status == StatusCode::FOUND || cb_status == StatusCode::TEMPORARY_REDIRECT,
            "callback status={cb_status}"
        );

        let lock_token =
            backend::utils::github::try_acquire_import_slot(&app.state.redis_client, tp.project_id)
                .await
                .expect("acquire import slot before disconnect")
                .expect("import slot should be available");

        let delete = app.delete_with_session(&integration_path(&tp)).await;
        assert_eq!(delete.status(), StatusCode::NO_CONTENT);

        let remaining =
            service::forge::integration::find_github_for_project(&app.state.db, tp.project_id)
                .await
                .expect("query integration");
        assert!(remaining.is_none());

        let reacquired =
            backend::utils::github::try_acquire_import_slot(&app.state.redis_client, tp.project_id)
                .await
                .expect("reacquire import slot after disconnect");
        assert!(reacquired.is_some(), "連携解除時に取り込み枠を破棄する");
        assert!(
            !backend::utils::github::release_import_slot(
                &app.state.redis_client,
                tp.project_id,
                &lock_token,
            )
            .await
            .expect("release disconnected import slot"),
            "解除前のトークンは無効になっている"
        );
        let reacquired = reacquired.expect("reacquired import slot token");
        backend::utils::github::release_import_slot(
            &app.state.redis_client,
            tp.project_id,
            &reacquired,
        )
        .await
        .expect("release reacquired import slot");

        app.cleanup_user(user.id).await;
        app.reset_session_client();
    }

    // 6. DELETE /integration — 未連携 → 404
    {
        let user = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(user.id).await;
        app.login_session(&user.email, &user.password).await;

        let response = app.delete_with_session(&integration_path(&tp)).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        app.cleanup_user(user.id).await;
    }

    // 7. 複数リポジトリが見えるインストール — 選択トークン経由で 1 件選んで連携する（#594）
    {
        let user = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(user.id).await;
        app.login_session(&user.email, &user.password).await;

        let state_token = get_install_state(&app, &tp).await;
        let installation_id = unique_multi_repo_installation_id();
        let response = app
            .get_with_session(&callback_path(&state_token, installation_id))
            .await;
        let status = response.status();
        assert!(
            status == StatusCode::FOUND || status == StatusCode::TEMPORARY_REDIRECT,
            "callback should redirect, got {status}"
        );
        let location = response
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
            .expect("location header");

        // 修正前は 400（"select one explicitly"）で、ここまで到達しなかった。
        let select_token = select_token_from_location(&location);

        // 選択が済むまで連携レコードは作らない
        let pending =
            service::forge::integration::find_github_for_project(&app.state.db, tp.project_id)
                .await
                .expect("query integration");
        assert!(pending.is_none(), "integration must wait for selection");

        // 一覧が取れる（トークンは消費されない）
        let list = get_repositories(&app, &tp, &select_token).await;
        assert_eq!(list.status(), StatusCode::OK);
        let body: serde_json::Value = list.json().await.expect("repositories json");
        assert_eq!(
            body["repositories"].as_array().unwrap().len(),
            MULTI_REPO_COUNT,
            "ページングされていないと 100 件で切れる"
        );

        // 知らない選択トークンは 400（フロントの「期限切れ」判定が 4xx に依存している）
        let unknown = get_repositories(&app, &tp, "no-such-select-token").await;
        assert_eq!(unknown.status(), StatusCode::BAD_REQUEST);

        // ヘッダーが無いのも 400（クエリに載せていた頃の呼び方は通らない）
        let missing_header = app.get_with_session(&repositories_path(&tp)).await;
        assert_eq!(missing_header.status(), StatusCode::BAD_REQUEST);

        // 選択トークンの user 束縛を突く（403）。
        // 別ユーザーのセッションで叩くと require_tenant_owner が先に 403 を返すため、
        // resolve_select_token の user 判定まで到達せず、この検査を消しても緑のままになる。
        // そこで「user_id だけ別人のトークン」をオーナー本人のセッションで使う。
        let outsider = app.insert_user(false, false).await;
        let outsider_token = github_oauth_state::new_state_token();
        github_oauth_state::store_select_token(
            &app.state.redis_client,
            &outsider_token,
            &github_oauth_state::RepoSelectPayload {
                tenant_id: tp.tenant_id,
                project_id: tp.project_id,
                user_id: outsider.id,
                installation_id,
                basis: Default::default(),
            },
        )
        .await
        .expect("store select token");
        let stolen_list = get_repositories(&app, &tp, &outsider_token).await;
        assert_eq!(stolen_list.status(), StatusCode::FORBIDDEN);
        let stolen_connect = app
            .post_json_with_session(
                &connect_path(&tp),
                serde_json::json!({
                    "select_token": outsider_token,
                    "repo_owner": "acme",
                    "repo_name": "repo-1"
                }),
            )
            .await;
        assert_eq!(stolen_connect.status(), StatusCode::FORBIDDEN);
        app.cleanup_user(outsider.id).await;

        // 同じユーザーでも、トークンに束縛されていない別プロジェクトには使えない（400）
        let other_project = app.insert_tenant_project(user.id).await;
        let wrong_project = app
            .post_json_with_session(
                &connect_path(&other_project),
                serde_json::json!({
                    "select_token": select_token,
                    "repo_owner": "acme",
                    "repo_name": "repo-1"
                }),
            )
            .await;
        assert_eq!(wrong_project.status(), StatusCode::BAD_REQUEST);

        // installation の可視範囲にないリポジトリは拒否する（このときトークンは残す）
        let rejected = app
            .post_json_with_session(
                &connect_path(&tp),
                serde_json::json!({
                    "select_token": select_token,
                    "repo_owner": "attacker",
                    "repo_name": "private"
                }),
            )
            .await;
        assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);

        let connect = app
            .post_json_with_session(
                &connect_path(&tp),
                serde_json::json!({
                    "select_token": select_token,
                    "repo_owner": "acme",
                    "repo_name": "repo-7"
                }),
            )
            .await;
        assert_eq!(connect.status(), StatusCode::NO_CONTENT);

        let row =
            service::forge::integration::find_github_for_project(&app.state.db, tp.project_id)
                .await
                .expect("query integration")
                .expect("integration row");
        assert_eq!(row.installation_id, installation_id);
        assert_eq!(row.repo_owner, "acme");
        assert_eq!(row.repo_name, "repo-7");

        // 連携済みでも選び直せる（既存行の更新ブランチ）
        let reselect_state = get_install_state(&app, &tp).await;
        let reselect = app
            .get_with_session(&callback_path(&reselect_state, installation_id))
            .await;
        let reselect_token = select_token_from_location(
            reselect
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .expect("location header"),
        );
        let reconnect = app
            .post_json_with_session(
                &connect_path(&tp),
                serde_json::json!({
                    "select_token": reselect_token,
                    "repo_owner": "acme",
                    "repo_name": "repo-9"
                }),
            )
            .await;
        assert_eq!(reconnect.status(), StatusCode::NO_CONTENT);
        let rows = forge_integrations::Entity::find()
            .filter(forge_integrations::Column::ProjectId.eq(tp.project_id))
            .all(&app.state.db)
            .await
            .expect("query integrations");
        assert_eq!(rows.len(), 1, "1 プロジェクト = 1 連携のまま");
        let repository =
            crate::common::forge_repository(&app.state.db, rows[0].repository_id).await;
        assert_eq!(repository.name, "repo-9");

        // 連携済みプロジェクトでは、その installation の選択トークンしか受け付けない
        // （別タブに残った古いトークンで連携先が巻き戻らない）
        let foreign_token = github_oauth_state::new_state_token();
        github_oauth_state::store_select_token(
            &app.state.redis_client,
            &foreign_token,
            &github_oauth_state::RepoSelectPayload {
                tenant_id: tp.tenant_id,
                project_id: tp.project_id,
                user_id: user.id,
                installation_id: unique_multi_repo_installation_id(),
                basis: Default::default(),
            },
        )
        .await
        .expect("store select token");
        let foreign = app
            .post_json_with_session(
                &connect_path(&tp),
                serde_json::json!({
                    "select_token": foreign_token,
                    "repo_owner": "acme",
                    "repo_name": "repo-1"
                }),
            )
            .await;
        assert_eq!(foreign.status(), StatusCode::BAD_REQUEST);
        let unchanged =
            service::forge::integration::find_github_for_project(&app.state.db, tp.project_id)
                .await
                .expect("query integration")
                .expect("integration row");
        assert_eq!(unchanged.repo_name, "repo-9");

        // 確定後のトークンは使い捨て
        let reused = app
            .post_json_with_session(
                &connect_path(&tp),
                serde_json::json!({
                    "select_token": select_token,
                    "repo_owner": "acme",
                    "repo_name": "repo-8"
                }),
            )
            .await;
        assert_eq!(reused.status(), StatusCode::BAD_REQUEST);

        app.cleanup_user(user.id).await;
        app.reset_session_client();
    }

    // 8. 1 件も見えないインストールは選択画面に入れず、理由付きで設定画面へ戻す（#594 レビュー指摘）
    {
        let user = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(user.id).await;
        app.login_session(&user.email, &user.password).await;

        let state_token = get_install_state(&app, &tp).await;
        let response = app
            .get_with_session(&callback_path(
                &state_token,
                unique_no_repo_installation_id(),
            ))
            .await;
        assert!(
            response.status() == StatusCode::FOUND
                || response.status() == StatusCode::TEMPORARY_REDIRECT
        );
        let location = response
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
            .expect("location header");
        assert!(
            location.contains("github_error=no_repositories"),
            "unexpected redirect location: {location}"
        );
        assert!(!location.contains("github_select="));

        let row =
            service::forge::integration::find_github_for_project(&app.state.db, tp.project_id)
                .await
                .expect("query integration");
        assert!(row.is_none());

        app.cleanup_user(user.id).await;
        app.reset_session_client();
    }

    // 9. 選択を放棄しても同じインストールへ戻れる／連携解除で束縛が残らない（#594 レビュー指摘）
    {
        let user = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(user.id).await;
        app.login_session(&user.email, &user.password).await;

        // 選択画面まで進んで放棄する
        let state_token = get_install_state(&app, &tp).await;
        let installation_id = unique_multi_repo_installation_id();
        let abandoned = app
            .get_with_session(&callback_path(&state_token, installation_id))
            .await;
        assert!(
            abandoned.status() == StatusCode::FOUND
                || abandoned.status() == StatusCode::TEMPORARY_REDIRECT
        );

        // 選択を放棄したあとでも、別のインストールへ乗り換えられる
        // （選択待ちの束縛が排他ロックになっていないこと）
        let switch_state = get_install_state(&app, &tp).await;
        let switched = app
            .get_with_session(&callback_path(&switch_state, unique_installation_id()))
            .await;
        assert!(
            switched.status() == StatusCode::FOUND
                || switched.status() == StatusCode::TEMPORARY_REDIRECT,
            "switching to another installation should be accepted, got {}",
            switched.status()
        );
        let delete_switched = app.delete_with_session(&integration_path(&tp)).await;
        assert_eq!(delete_switched.status(), StatusCode::NO_CONTENT);

        // 再訪: 同じインストールで戻ってこられる（新規扱いの鮮度チェックで弾かれない）
        let retry_state = get_install_state(&app, &tp).await;
        let retry = app
            .get_with_session(&callback_path(&retry_state, installation_id))
            .await;
        assert!(
            retry.status() == StatusCode::FOUND || retry.status() == StatusCode::TEMPORARY_REDIRECT,
            "abandoned installation should be reusable, got {}",
            retry.status()
        );
        let select_token = select_token_from_location(
            retry
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .expect("location header"),
        );

        let connect = app
            .post_json_with_session(
                &connect_path(&tp),
                serde_json::json!({
                    "select_token": select_token,
                    "repo_owner": "acme",
                    "repo_name": "repo-3"
                }),
            )
            .await;
        assert_eq!(connect.status(), StatusCode::NO_CONTENT);

        // 解除したあとは別のインストールで連携し直せる（古い束縛が残っていない）
        let delete = app.delete_with_session(&integration_path(&tp)).await;
        assert_eq!(delete.status(), StatusCode::NO_CONTENT);

        let new_state = get_install_state(&app, &tp).await;
        let reinstalled = app
            .get_with_session(&callback_path(&new_state, unique_installation_id()))
            .await;
        assert!(
            reinstalled.status() == StatusCode::FOUND
                || reinstalled.status() == StatusCode::TEMPORARY_REDIRECT,
            "reinstall with a new installation should be accepted, got {}",
            reinstalled.status()
        );

        app.cleanup_user(user.id).await;
        app.reset_session_client();
    }

    // 10. 古い installation は、そのプロジェクトの選択待ちとして控えてあるものだけ通す
    {
        let user = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(user.id).await;
        app.login_session(&user.email, &user.password).await;

        let pending_id = unique_old_installation_id();
        github_oauth_state::store_pending_installation(
            &app.state.redis_client,
            tp.project_id,
            pending_id,
        )
        .await
        .expect("store pending installation");

        // 控えてある ID と一致 → 鮮度チェックを免除して選択画面へ。
        // 束縛先が決まっているので所有者確認も省く（この控えは所有者確認を通った
        // callback からしか生まれない）。GitHub が code を付け直さない復旧経路でも
        // 戻れることを、認可コード無しで叩いて押さえる。
        let state_token = get_install_state(&app, &tp).await;
        let accepted = app
            .get_with_session(&callback_path_without_code(&state_token, pending_id))
            .await;
        assert!(
            accepted.status() == StatusCode::FOUND
                || accepted.status() == StatusCode::TEMPORARY_REDIRECT,
            "pending installation should skip the freshness check, got {}",
            accepted.status()
        );

        // 無関係なインストールを連携して解除しても、控えは消えない
        // （プロジェクトの枠は 1 つしかないので、無条件に消すと戻り道を失う）
        let unrelated_state = get_install_state(&app, &tp).await;
        let unrelated = app
            .get_with_session(&callback_path(&unrelated_state, unique_installation_id()))
            .await;
        assert!(
            unrelated.status() == StatusCode::FOUND
                || unrelated.status() == StatusCode::TEMPORARY_REDIRECT
        );
        let unrelated_delete = app.delete_with_session(&integration_path(&tp)).await;
        assert_eq!(unrelated_delete.status(), StatusCode::NO_CONTENT);

        let back_state = get_install_state(&app, &tp).await;
        let back = app
            .get_with_session(&callback_path(&back_state, pending_id))
            .await;
        assert!(
            back.status() == StatusCode::FOUND || back.status() == StatusCode::TEMPORARY_REDIRECT,
            "pending installation should survive an unrelated connect/disconnect, got {}",
            back.status()
        );

        // 一致しない古い ID は通常どおり拒否（古い installation_id の差し込み防止）
        let other_state = get_install_state(&app, &tp).await;
        let rejected = app
            .get_with_session(&callback_path(&other_state, unique_old_installation_id()))
            .await;
        let rejected_location = rejected
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
            .expect("location header");
        assert!(
            rejected_location.contains("github_error=installation_rejected"),
            "unexpected redirect location: {rejected_location}"
        );
        assert!(!rejected_location.contains("github_select="));

        app.cleanup_user(user.id).await;
        app.reset_session_client();
    }

    // 11. 同じ org のインストールを、同じテナントの別プロジェクトへ連携できる（#594 の受け入れ条件）
    {
        let user = app.insert_user(false, false).await;
        let first = app.insert_tenant_project(user.id).await;
        // 同じテナントに 2 つ目のプロジェクトを足す
        let second_project_id = Uuid::new_v4();
        entity::projects::ActiveModel {
            id: sea_orm::ActiveValue::Set(second_project_id),
            name: sea_orm::ActiveValue::Set("github-test-2".into()),
            description: sea_orm::ActiveValue::Set(String::new()),
            tenant_id: sea_orm::ActiveValue::Set(first.tenant_id),
            icon_emoji: sea_orm::ActiveValue::Set(None),
            icon_url: sea_orm::ActiveValue::Set(None),
            icon_storage_key: sea_orm::ActiveValue::Set(None),
            key: sea_orm::ActiveValue::Set(format!(
                "Q{}",
                second_project_id.to_string()[..8].to_uppercase()
            )),
            personal_owner_id: sea_orm::ActiveValue::Set(None),
            inherit_tenant_members: sea_orm::ActiveValue::Set(true),
            default_status_id: sea_orm::ActiveValue::Set(None),
            default_done_status_id: sea_orm::ActiveValue::Set(None),
            is_public: Set(false),
            public_attachments: Set(false),
            public_reviews: Set(false),
            auto_progress_on_done: sea_orm::ActiveValue::Set(false),
        }
        .insert(&app.state.db)
        .await
        .expect("insert second project");
        let second = TestTenantProject {
            tenant_id: first.tenant_id,
            project_id: second_project_id,
        };
        app.login_session(&user.email, &user.password).await;

        // 1 つ目のプロジェクトを、作成から時間が経ったインストールへ連携する
        let installation_id = unique_old_installation_id();
        github_oauth_state::store_pending_installation(
            &app.state.redis_client,
            first.project_id,
            installation_id,
        )
        .await
        .expect("store pending installation");
        let first_state = get_install_state(&app, &first).await;
        let first_callback = app
            .get_with_session(&callback_path(&first_state, installation_id))
            .await;
        let first_token = select_token_from_location(
            first_callback
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .expect("location header"),
        );
        let first_connect = app
            .post_json_with_session(
                &connect_path(&first),
                serde_json::json!({
                    "select_token": first_token,
                    "repo_owner": "acme",
                    "repo_name": "repo-1"
                }),
            )
            .await;
        assert_eq!(first_connect.status(), StatusCode::NO_CONTENT);

        // 2 つ目のプロジェクトは控えを持たないが、同じテナントで使用中のインストールなので通る
        // （修正前は鮮度チェックで installation_rejected になっていた）。
        // ここも束縛先が決まっているので、認可コード無しで通ることを押さえる。
        let second_state = get_install_state(&app, &second).await;
        let second_callback = app
            .get_with_session(&callback_path_without_code(&second_state, installation_id))
            .await;
        let second_location = second_callback
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
            .expect("location header");
        assert!(
            second_location.contains("github_select="),
            "second project should reach the selection UI: {second_location}"
        );
        let second_connect = app
            .post_json_with_session(
                &connect_path(&second),
                serde_json::json!({
                    "select_token": select_token_from_location(&second_location),
                    "repo_owner": "acme",
                    "repo_name": "repo-2"
                }),
            )
            .await;
        assert_eq!(second_connect.status(), StatusCode::NO_CONTENT);

        // 2 プロジェクトを同時に解除しても共有判定を直列化し、最後の 1 件を処理する側が
        // GitHub App をちょうど一度だけアンインストールする。
        let delete_calls_before = delete_installation_count(&mock_server, installation_id).await;
        let first_integration_path = integration_path(&first);
        let second_integration_path = integration_path(&second);
        let (delete_first, delete_second) = tokio::join!(
            app.delete_with_session(&first_integration_path),
            app.delete_with_session(&second_integration_path),
        );
        assert_eq!(delete_first.status(), StatusCode::NO_CONTENT);
        assert_eq!(delete_second.status(), StatusCode::NO_CONTENT);

        let remaining = forge_integrations::Entity::find()
            .filter(forge_integrations::Column::InstallationId.eq(installation_id))
            .all(&app.state.db)
            .await
            .expect("query integrations after concurrent disconnect");
        assert!(remaining.is_empty(), "両プロジェクトの連携が消える");
        assert_eq!(
            delete_installation_count(&mock_server, installation_id).await - delete_calls_before,
            1,
            "GitHub App のアンインストールは一度だけ"
        );

        app.cleanup_user(user.id).await;
        app.reset_session_client();
    }

    // 12. callback は installation の所有者を確認する（#595 レビュー指摘）
    {
        let user = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(user.id).await;
        app.login_session(&user.email, &user.password).await;

        let redirect_error = |response: reqwest::Response| -> String {
            let status = response.status();
            assert!(
                status == StatusCode::FOUND || status == StatusCode::TEMPORARY_REDIRECT,
                "callback should redirect, got {status}"
            );
            response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
                .expect("location header")
        };

        // 他人が入れたインストールの ID を差し込む。認可コードが指すのは別の
        // インストールなので、GitHub は「このユーザーからは見えない」と答える。
        // 修正前は鮮度チェックだけだったため、ここを通ってリポジトリ名の一覧が読めた。
        let victim_installation_id = unique_multi_repo_installation_id();
        let attacker_installation_id = unique_multi_repo_installation_id();
        let state_token = get_install_state(&app, &tp).await;
        let stolen = app
            .get_with_session(&callback_path_with_code(
                &state_token,
                victim_installation_id,
                &owner_code(attacker_installation_id),
            ))
            .await;
        let location = redirect_error(stolen);
        assert!(
            location.contains("github_error=installation_forbidden"),
            "unexpected redirect location: {location}"
        );
        // 選択トークンも出さない（一覧すら開かせない）
        assert!(!location.contains("github_select="));

        // 無効・期限切れの認可コードも拒否
        let invalid_state = get_install_state(&app, &tp).await;
        let invalid = app
            .get_with_session(&callback_path_with_code(
                &invalid_state,
                unique_multi_repo_installation_id(),
                "not-a-valid-code",
            ))
            .await;
        let invalid_location = redirect_error(invalid);
        assert!(
            invalid_location.contains("github_error=installation_forbidden"),
            "unexpected redirect location: {invalid_location}"
        );

        // 認可コードが付いていない新規の callback も拒否。ただし理由は所有者違いと分ける
        // （原因は App 設定でユーザー認可が無効なことで、入れ直しても直らない）。
        let missing_state = get_install_state(&app, &tp).await;
        let missing = app
            .get_with_session(&callback_path_without_code(
                &missing_state,
                unique_installation_id(),
            ))
            .await;
        let missing_location = redirect_error(missing);
        assert!(
            missing_location.contains("github_error=installation_authorization_required"),
            "unexpected redirect location: {missing_location}"
        );

        // 交換が通信レベルで失敗したときは拒否ではなく一時障害として戻す
        // （アンインストールや入れ直しを促す文言に落とさないため）。
        let flaky_state = get_install_state(&app, &tp).await;
        let flaky = app
            .get_with_session(&callback_path_with_code(
                &flaky_state,
                unique_multi_repo_installation_id(),
                FLAKY_CODE,
            ))
            .await;
        let flaky_location = redirect_error(flaky);
        assert!(
            flaky_location.contains("github_error=github_unavailable"),
            "unexpected redirect location: {flaky_location}"
        );

        // どの経路でも連携レコードは作られない
        assert!(
            service::forge::integration::find_github_for_project(&app.state.db, tp.project_id)
                .await
                .expect("query integration")
                .is_none()
        );

        // 対照: 本人の認可コードなら、これまでどおり連携できる（過剰拒否でない）
        let ok_state = get_install_state(&app, &tp).await;
        let ok = app
            .get_with_session(&callback_path(&ok_state, unique_installation_id()))
            .await;
        let ok_location = redirect_error(ok);
        assert!(
            !ok_location.contains("github_error="),
            "owner callback must not be rejected: {ok_location}"
        );
        let row =
            service::forge::integration::find_github_for_project(&app.state.db, tp.project_id)
                .await
                .expect("query integration")
                .expect("integration row");
        assert_eq!(row.repo_name, "backend");

        app.cleanup_user(user.id).await;
        app.reset_session_client();
    }

    // N. 選択トークンとインストール控えの Redis 操作が原子的であること
    {
        let user = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(user.id).await;

        app.login_session(&user.email, &user.password).await;

        // 同じ選択トークンで POST /connect が同時に来ても、連携が成立するのは 1 本だけ。
        // 検証を通してから DB を更新するまでの間にトークンが残っていると、両方が別の
        // リポジトリを書き込めてしまい、連携先が後勝ちで入れ替わる。
        let racing_installation_id = unique_multi_repo_installation_id();
        github_oauth_state::store_pending_installation(
            &app.state.redis_client,
            tp.project_id,
            racing_installation_id,
        )
        .await
        .expect("store pending installation");
        let racing_state = get_install_state(&app, &tp).await;
        let racing_callback = app
            .get_with_session(&callback_path(&racing_state, racing_installation_id))
            .await;
        let racing_token = select_token_from_location(
            racing_callback
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .expect("location header"),
        );
        let racing_connect_path = connect_path(&tp);
        let (racing_a, racing_b) = tokio::join!(
            app.post_json_with_session(
                &racing_connect_path,
                serde_json::json!({
                    "select_token": racing_token,
                    "repo_owner": "acme",
                    "repo_name": "repo-1"
                }),
            ),
            app.post_json_with_session(
                &racing_connect_path,
                serde_json::json!({
                    "select_token": racing_token,
                    "repo_owner": "acme",
                    "repo_name": "repo-2"
                }),
            ),
        );
        let racing_statuses = [racing_a.status(), racing_b.status()];
        assert_eq!(
            racing_statuses
                .iter()
                .filter(|s| **s == StatusCode::NO_CONTENT)
                .count(),
            1,
            "連携が成立するのは 1 本だけ: {racing_statuses:?}"
        );
        assert_eq!(
            racing_statuses
                .iter()
                .filter(|s| **s == StatusCode::BAD_REQUEST)
                .count(),
            1,
            "トークンを取れなかった側は弾く: {racing_statuses:?}"
        );
        let racing_row =
            service::forge::integration::find_github_for_project(&app.state.db, tp.project_id)
                .await
                .expect("query integration")
                .expect("integration row");
        let winner = if racing_statuses[0] == StatusCode::NO_CONTENT {
            "repo-1"
        } else {
            "repo-2"
        };
        assert_eq!(
            racing_row.repo_name, winner,
            "成立した側のリポジトリが残る（後勝ちで入れ替わらない）"
        );
        let disconnect = app.delete_with_session(&integration_path(&tp)).await;
        assert_eq!(disconnect.status(), StatusCode::NO_CONTENT);

        // 同じトークンへ同時に権利取得を掛けても、通るのは 1 本だけ。
        // 読んでから消すまでに間があると、複数の POST /connect が別々のリポジトリを
        // 書き込めてしまう（連携先が後勝ちで入れ替わる）。
        let token = github_oauth_state::new_state_token();
        let payload = github_oauth_state::RepoSelectPayload {
            tenant_id: tp.tenant_id,
            project_id: tp.project_id,
            user_id: user.id,
            installation_id: unique_multi_repo_installation_id(),
            basis: Default::default(),
        };
        github_oauth_state::store_select_token(&app.state.redis_client, &token, &payload)
            .await
            .expect("store select token");

        let (a, b, c, d) = tokio::join!(
            github_oauth_state::take_select_token(&app.state.redis_client, &token),
            github_oauth_state::take_select_token(&app.state.redis_client, &token),
            github_oauth_state::take_select_token(&app.state.redis_client, &token),
            github_oauth_state::take_select_token(&app.state.redis_client, &token),
        );
        let claimed = [a, b, c, d]
            .into_iter()
            .filter_map(|r| r.expect("claim select token"))
            .collect::<Vec<_>>();
        assert_eq!(claimed.len(), 1, "権利を取れるのは 1 本だけ");
        let (claimed_payload, expires_at) = claimed.into_iter().next().expect("claimed");
        assert_eq!(claimed_payload.project_id, tp.project_id);
        // 失効時刻の単位は Unix ミリ秒。秒に取り違えると過去になり、必ず落ちる。
        let remaining = expires_at - chrono::Utc::now().timestamp_millis();
        assert!(
            (500_000..=600_000).contains(&remaining),
            "失効時刻を Unix ミリ秒で返す: {expires_at}"
        );

        // 戻したトークンは有効期限が延びない（DB 更新に失敗して選び直させるとき用）。
        // 渡す失効時刻は元の 10 分後から充分離しておき、「引数を無視して
        // store_select_token に戻す」退行も見分ける。
        let shortened = chrono::Utc::now().timestamp_millis() + 5_000;
        github_oauth_state::restore_select_token(
            &app.state.redis_client,
            &token,
            &claimed_payload,
            shortened,
        )
        .await
        .expect("restore select token");
        let (_, expires_after_restore) =
            github_oauth_state::take_select_token(&app.state.redis_client, &token)
                .await
                .expect("claim restored token")
                .expect("restored token is usable again");
        assert_eq!(
            expires_after_restore, shortened,
            "戻したトークンの失効時刻は変わらない"
        );

        // インストール控えは、控えている当人のときだけ消える。
        // ここで見るのは条件そのもの（他人の控えを消さない）。比較と削除を 1 操作に
        // まとめてある点は Redis 側の実装で担保しており、逐次のテストでは再現できない。
        let first_installation = unique_multi_repo_installation_id();
        let second_installation = unique_multi_repo_installation_id();
        github_oauth_state::store_pending_installation(
            &app.state.redis_client,
            tp.project_id,
            first_installation,
        )
        .await
        .expect("store pending installation");
        github_oauth_state::store_pending_installation(
            &app.state.redis_client,
            tp.project_id,
            second_installation,
        )
        .await
        .expect("overwrite pending installation");
        github_oauth_state::delete_pending_installation_if(
            &app.state.redis_client,
            tp.project_id,
            first_installation,
        )
        .await
        .expect("delete pending installation");
        assert_eq!(
            github_oauth_state::peek_pending_installation(&app.state.redis_client, tp.project_id)
                .await
                .expect("peek pending installation"),
            Some(second_installation),
            "他のインストールの控えを消さない"
        );
        github_oauth_state::delete_pending_installation_if(
            &app.state.redis_client,
            tp.project_id,
            second_installation,
        )
        .await
        .expect("delete pending installation");
        assert_eq!(
            github_oauth_state::peek_pending_installation(&app.state.redis_client, tp.project_id)
                .await
                .expect("peek pending installation"),
            None,
            "控えている当人なら消える"
        );

        app.cleanup_user(user.id).await;
        app.reset_session_client();
    }

    // 13. 連携（UPSERT）は解除と同じ advisory lock で直列化される（#595 レビュー指摘）。
    // 解除側が共有判定〜アンインストールを行っている間に連携行が増減しないことの回帰ガード。
    {
        let user = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(user.id).await;
        app.login_session(&user.email, &user.password).await;

        let installation_id = unique_multi_repo_installation_id();

        // まず連携しておく（2 回目の連携で UPSERT の更新経路を通す）。
        let first_token = github_oauth_state::new_state_token();
        github_oauth_state::store_select_token(
            &app.state.redis_client,
            &first_token,
            &github_oauth_state::RepoSelectPayload {
                tenant_id: tp.tenant_id,
                project_id: tp.project_id,
                user_id: user.id,
                installation_id,
                basis: Default::default(),
            },
        )
        .await
        .expect("store first select token");
        let first_connect = app
            .post_json_with_session(
                &connect_path(&tp),
                serde_json::json!({
                    "select_token": first_token,
                    "repo_owner": "acme",
                    "repo_name": "repo-1"
                }),
            )
            .await;
        assert_eq!(first_connect.status(), StatusCode::NO_CONTENT);

        // 解除側と同じキー（installation_id）の advisory lock をテストが握る。
        let blocker = app.state.db.begin().await.expect("begin blocker txn");
        ::common::db::execute_bound(
            &blocker,
            "SELECT pg_advisory_xact_lock(?)",
            vec![installation_id.into()],
        )
        .await
        .expect("acquire advisory lock");

        let second_token = github_oauth_state::new_state_token();
        github_oauth_state::store_select_token(
            &app.state.redis_client,
            &second_token,
            &github_oauth_state::RepoSelectPayload {
                tenant_id: tp.tenant_id,
                project_id: tp.project_id,
                user_id: user.id,
                installation_id,
                basis: Default::default(),
            },
        )
        .await
        .expect("store second select token");

        // ロック保持中は、再連携（リポジトリ変更）の UPSERT が完了しない。
        // タイムアウトしても future は破棄しない（リクエストを継続させるため pin で保持する）。
        let second_path = connect_path(&tp);
        {
            let connect_fut = app.post_json_with_session(
                &second_path,
                serde_json::json!({
                    "select_token": second_token,
                    "repo_owner": "acme",
                    "repo_name": "repo-2"
                }),
            );
            tokio::pin!(connect_fut);
            let blocked =
                tokio::time::timeout(std::time::Duration::from_millis(500), &mut connect_fut).await;
            if let Ok(response) = blocked {
                let status = response.status();
                let body = response.text().await.unwrap_or_default();
                panic!("advisory lock 保持中に UPSERT が完了してはいけない: {status} {body}");
            }

            // 解放すると完了し、行が新しいリポジトリへ切り替わる。
            blocker.rollback().await.expect("release advisory lock");
            let second_connect = connect_fut.await;
            assert_eq!(second_connect.status(), StatusCode::NO_CONTENT);
        }
        let row =
            service::forge::integration::find_github_for_project(&app.state.db, tp.project_id)
                .await
                .expect("query integration")
                .expect("integration row survives the lock contention");
        assert_eq!(row.installation_id, installation_id);
        assert_eq!(row.repo_name, "repo-2");

        app.cleanup_user(user.id).await;
        app.reset_session_client();
    }

    // 14. 同じテナントで使用中のインストールを、callback を経ずに別プロジェクトへ連携できる（TASK-218）。
    // 修正前は「連携する」が毎回 GitHub のインストール画面へ進み、既存の Organization では
    // callback に戻らないため、B の連携を完了する経路が無かった。
    {
        let user = app.insert_user(false, false).await;
        let a = app.insert_tenant_project(user.id).await;
        let b = insert_project_in_tenant(&app, a.tenant_id).await;
        let c = insert_project_in_tenant(&app, a.tenant_id).await;
        let d = insert_project_in_tenant(&app, a.tenant_id).await;
        app.login_session(&user.email, &user.password).await;

        // 候補 0 件は空配列（エラーにしない）
        assert!(reusable_installations(&app, &b).await.is_empty());

        // A と C が同じ古いインストール（新規扱いの鮮度チェックに落ちる）を共有し、
        // D が別のインストール（リポジトリ 1 件）を使う
        let shared_id = unique_old_installation_id();
        let a_row = insert_integration(&app, &a, user.id, shared_id, "repo-1").await;
        let single = reusable_installations(&app, &b).await;
        assert_eq!(single.len(), 1);
        assert_eq!(single[0]["source_integration_id"], a_row.id.to_string());
        assert_eq!(single[0]["account_login"], "acme");

        insert_integration(&app, &c, user.id, shared_id, "repo-2").await;
        let single_repo_id = unique_installation_id();
        let d_row = insert_integration(&app, &d, user.id, single_repo_id, "backend").await;

        let outsider = app.insert_user(false, false).await;
        let foreign = app.insert_tenant_project(outsider.id).await;
        let foreign_row = insert_integration(
            &app,
            &foreign,
            outsider.id,
            unique_multi_repo_installation_id(),
            "repo-1",
        )
        .await;

        let candidates = reusable_installations(&app, &b).await;
        let sources: Vec<&str> = candidates
            .iter()
            .map(|item| item["source_integration_id"].as_str().expect("source id"))
            .collect();
        assert_eq!(
            sources,
            [a_row.id.to_string(), d_row.id.to_string()],
            "同じ installation は 1 件にまとめ、他テナントの連携は含めない"
        );

        // 他テナント・存在しない再利用元は 404
        assert_eq!(
            post_reuse(&app, &b, foreign_row.id).await.status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            post_reuse(&app, &b, Uuid::new_v4()).await.status(),
            StatusCode::NOT_FOUND
        );

        // 開始: 選択トークンだけを no-store で返し、この時点では B の連携行を作らない
        let reuse = post_reuse(&app, &b, a_row.id).await;
        assert_eq!(reuse.status(), StatusCode::OK);
        assert_eq!(
            reuse
                .headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let body: serde_json::Value = reuse.json().await.expect("reuse json");
        assert_eq!(
            body.as_object().map(|fields| fields.len()),
            Some(1),
            "選択トークン以外を返さない: {body}"
        );
        let token = body["select_token"]
            .as_str()
            .expect("select_token")
            .to_owned();
        assert!(find_integration(&app, &b).await.is_none());

        // 一覧はページ境界（100 件）を越えて返る。トークンは別プロジェクトには使えない
        let list = get_repositories(&app, &b, &token).await;
        assert_eq!(list.status(), StatusCode::OK);
        let list: serde_json::Value = list.json().await.expect("repositories json");
        assert_eq!(
            list["repositories"].as_array().unwrap().len(),
            MULTI_REPO_COUNT
        );
        assert_eq!(
            get_repositories(&app, &c, &token).await.status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            connect(&app, &c, &token, "repo-3").await.status(),
            StatusCode::BAD_REQUEST
        );

        // 有効期限は 600 秒。期限の直前は使え、到達後は拒否される
        // （600 秒待つ代わりに、失効時刻を早めて戻す）
        let (payload, expires_at) =
            github_oauth_state::take_select_token(&app.state.redis_client, &token)
                .await
                .expect("claim select token")
                .expect("select token exists");
        let now = chrono::Utc::now().timestamp_millis();
        let ttl = expires_at - now;
        assert!((590_000..=600_000).contains(&ttl), "TTL は 600 秒: {ttl}");
        github_oauth_state::restore_select_token(
            &app.state.redis_client,
            &token,
            &payload,
            now + 2_000,
        )
        .await
        .expect("restore select token");
        assert_eq!(
            get_repositories(&app, &b, &token).await.status(),
            StatusCode::OK
        );
        tokio::time::sleep(std::time::Duration::from_millis(2_100)).await;
        assert_eq!(
            get_repositories(&app, &b, &token).await.status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            connect(&app, &b, &token, "repo-3").await.status(),
            StatusCode::BAD_REQUEST
        );

        // 同じ候補から取り直せば再開できる（入れ直しは要らない）
        let token = reuse_token(&app, &b, a_row.id).await;

        // 一覧に無い（取得後に外れた）リポジトリは接続しない
        assert_eq!(
            connect(&app, &b, &token, "repo-999").await.status(),
            StatusCode::BAD_REQUEST
        );

        // GitHub の一時障害では接続せず、同じトークンのまま再試行できる
        override_access_token(&mock_server, shared_id, ResponseTemplate::new(502), Some(1)).await;
        assert_eq!(
            connect(&app, &b, &token, "repo-3").await.status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert!(find_integration(&app, &b).await.is_none());
        assert_eq!(
            connect(&app, &b, &token, "repo-3").await.status(),
            StatusCode::NO_CONTENT
        );

        let b_row = find_integration(&app, &b).await.expect("b integration");
        assert_eq!(b_row.installation_id, shared_id);
        assert_eq!(b_row.repo_name, "repo-3");
        assert_eq!(
            find_integration(&app, &a)
                .await
                .expect("a integration")
                .repo_name,
            "repo-1",
            "A の連携先は変わらない"
        );

        // 確定済みトークンでの二重確定は拒否
        assert_eq!(
            connect(&app, &b, &token, "repo-4").await.status(),
            StatusCode::BAD_REQUEST
        );

        // 共有しているうち A だけを解除しても、GitHub 側はアンインストールしない
        let deletes_before = delete_installation_count(&mock_server, shared_id).await;
        assert_eq!(
            app.delete_with_session(&integration_path(&a))
                .await
                .status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            delete_installation_count(&mock_server, shared_id).await,
            deletes_before
        );
        assert!(find_integration(&app, &b).await.is_some());

        // リポジトリ 1 件でも自動接続せずに選ばせる。開始時の一時障害は 5xx で、やり直せる
        let e = insert_project_in_tenant(&app, a.tenant_id).await;
        override_access_token(
            &mock_server,
            single_repo_id,
            ResponseTemplate::new(502),
            Some(1),
        )
        .await;
        assert_eq!(
            post_reuse(&app, &e, d_row.id).await.status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        let token = reuse_token(&app, &e, d_row.id).await;
        let list: serde_json::Value = get_repositories(&app, &e, &token)
            .await
            .json()
            .await
            .expect("repositories json");
        assert_eq!(list["repositories"].as_array().unwrap().len(), 1);
        assert!(find_integration(&app, &e).await.is_none());

        // 0 件（取得失敗とは区別して 200 の空配列）でも選択は始められ、GitHub 側で
        // リポジトリを足せば callback なしの再読み込みだけで一覧に出て接続できる
        let empty_source = insert_project_in_tenant(&app, a.tenant_id).await;
        let empty_id = unique_no_repo_installation_id();
        let empty_row =
            insert_integration(&app, &empty_source, user.id, empty_id, "archived").await;
        let f = insert_project_in_tenant(&app, a.tenant_id).await;
        let token = reuse_token(&app, &f, empty_row.id).await;
        let empty = get_repositories(&app, &f, &token).await;
        assert_eq!(empty.status(), StatusCode::OK);
        let empty: serde_json::Value = empty.json().await.expect("repositories json");
        assert!(empty["repositories"].as_array().unwrap().is_empty());

        override_access_token(
            &mock_server,
            empty_id,
            ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "token": "ghs_added_repo_token",
                "expires_at": "2030-01-01T00:00:00Z"
            })),
            None,
        )
        .await;
        Mock::given(method("GET"))
            .and(path("/installation/repositories"))
            .and(header("authorization", "Bearer ghs_added_repo_token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "total_count": 1,
                "repositories": [{ "full_name": "acme/added", "owner": { "login": "acme" } }]
            })))
            .mount(&mock_server)
            .await;
        let reloaded: serde_json::Value = get_repositories(&app, &f, &token)
            .await
            .json()
            .await
            .expect("repositories json");
        assert_eq!(reloaded["repositories"][0]["name"], "added");
        assert_eq!(
            connect(&app, &f, &token, "added").await.status(),
            StatusCode::NO_CONTENT
        );

        // GitHub 側で削除済みのインストールは 410 で案内し、再利用元の連携行は消さない
        let gone_id = unique_installation_id();
        let gone_source = insert_project_in_tenant(&app, a.tenant_id).await;
        let gone_row = insert_integration(&app, &gone_source, user.id, gone_id, "legacy").await;
        override_access_token(
            &mock_server,
            gone_id,
            ResponseTemplate::new(404).set_body_string("Not Found"),
            None,
        )
        .await;
        assert_eq!(
            post_reuse(&app, &e, gone_row.id).await.status(),
            StatusCode::GONE
        );
        assert!(find_integration(&app, &gone_source).await.is_some());

        // 再利用の確定と最後の参照の解除が競合しても、アンインストール済みの installation に
        // 連携行を残さない。修正前は確定側の GitHub 確認がロックの外にあり、204 で行ができていた。
        let last_id = unique_multi_repo_installation_id();
        let last_source = insert_project_in_tenant(&app, a.tenant_id).await;
        let last_row = insert_integration(&app, &last_source, user.id, last_id, "repo-1").await;
        let racer = insert_project_in_tenant(&app, a.tenant_id).await;
        let token = reuse_token(&app, &racer, last_row.id).await;

        let blocker = app.state.db.begin().await.expect("begin blocker txn");
        ::common::db::execute_bound(
            &blocker,
            "SELECT pg_advisory_xact_lock(?)",
            vec![last_id.into()],
        )
        .await
        .expect("acquire advisory lock");
        {
            let connect_fut = connect(&app, &racer, &token, "repo-2");
            tokio::pin!(connect_fut);
            let blocked =
                tokio::time::timeout(std::time::Duration::from_millis(500), &mut connect_fut).await;
            assert!(
                blocked.is_err(),
                "advisory lock 保持中に確定が完了してはいけない"
            );

            // 解除が先にロックを取り、GitHub 側を消して最後の連携行を削除した状態を作る
            override_access_token(
                &mock_server,
                last_id,
                ResponseTemplate::new(404).set_body_string("Not Found"),
                None,
            )
            .await;
            forge_integrations::Entity::delete_by_id(last_row.id)
                .exec(&blocker)
                .await
                .expect("delete last integration");
            blocker.commit().await.expect("commit disconnect");

            assert_eq!(connect_fut.await.status(), StatusCode::BAD_REQUEST);
        }
        assert!(
            find_integration(&app, &racer).await.is_none(),
            "アンインストール済みの installation に連携行を作らない"
        );

        // 拒否系: 未ログイン・API トークン・非オーナー（対照の成功系は上の B / F）
        app.reset_session_client();
        let reuse_body = serde_json::json!({ "source_integration_id": d_row.id });
        assert_eq!(
            app.get(&installations_path(&e)).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            app.post_json(&reuse_path(&e), reuse_body.clone())
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let pat = app
            .insert_pat(user.id, a.tenant_id, vec![Scope::Api], None)
            .await;
        assert_eq!(
            app.get_with_bearer(&installations_path(&e), &pat)
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            app.post_json_with_bearer(&reuse_path(&e), reuse_body.clone(), &pat)
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
        app.login_session(&outsider.email, &outsider.password).await;
        assert_eq!(
            app.get_with_session(&installations_path(&e)).await.status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            app.post_json_with_session(&reuse_path(&e), reuse_body)
                .await
                .status(),
            StatusCode::FORBIDDEN
        );

        app.cleanup_user(outsider.id).await;
        app.cleanup_user(user.id).await;
        app.reset_session_client();
    }

    // 15. callback の自動接続で、ロック内でのトークン取り直しだけが失敗しても、素の 500 を
    // 返さず設定画面へ理由付きで戻す。一時障害なら installation を控え、鮮度が切れても再試行できる。
    {
        let user = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(user.id).await;
        app.login_session(&user.email, &user.password).await;

        // 1 回目（callback 本体での取得）は通し、2 回目（ロック内での取り直し）だけ失敗させる
        let fail_second_access_token = async |installation_id: i64, failure: ResponseTemplate| {
            override_access_token(
                &mock_server,
                installation_id,
                ResponseTemplate::new(201).set_body_json(serde_json::json!({
                    "token": "ghs_test_installation_token",
                    "expires_at": "2030-01-01T00:00:00Z"
                })),
                Some(1),
            )
            .await;
            Mock::given(method("POST"))
                .and(path(format!(
                    "/app/installations/{installation_id}/access_tokens"
                )))
                .respond_with(failure)
                .up_to_n_times(1)
                .with_priority(2)
                .mount(&mock_server)
                .await;
        };
        let callback_location = async |installation_id: i64| -> String {
            let state_token = get_install_state(&app, &tp).await;
            let response = app
                .get_with_session(&callback_path(&state_token, installation_id))
                .await;
            let status = response.status();
            assert!(
                status == StatusCode::FOUND || status == StatusCode::TEMPORARY_REDIRECT,
                "callback should redirect, got {status}"
            );
            response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
                .expect("location header")
        };

        let flaky_id = unique_installation_id();
        fail_second_access_token(flaky_id, ResponseTemplate::new(502)).await;
        let location = callback_location(flaky_id).await;
        assert!(
            location.contains("github_error=github_unavailable"),
            "unexpected redirect location: {location}"
        );
        assert!(find_integration(&app, &tp).await.is_none());
        assert_eq!(
            github_oauth_state::peek_pending_installation(&app.state.redis_client, tp.project_id)
                .await
                .expect("peek pending installation"),
            Some(flaky_id),
            "再試行が鮮度チェックで弾かれないよう控える"
        );

        // 取り直しが通れば、同じインストールで連携できる
        let retry = callback_location(flaky_id).await;
        assert!(
            !retry.contains("github_error="),
            "unexpected redirect location: {retry}"
        );
        assert_eq!(
            find_integration(&app, &tp)
                .await
                .expect("integration row")
                .installation_id,
            flaky_id
        );
        assert_eq!(
            app.delete_with_session(&integration_path(&tp))
                .await
                .status(),
            StatusCode::NO_CONTENT
        );

        // 取り直しの間に GitHub 側で消えたインストールは、消えたものとして戻す
        // （アンインストールを促す installation_rejected だと、対象が無く行き止まりになる）
        let gone_id = unique_installation_id();
        fail_second_access_token(
            gone_id,
            ResponseTemplate::new(404).set_body_string("Not Found"),
        )
        .await;
        let location = callback_location(gone_id).await;
        assert!(
            location.contains("github_error=installation_gone"),
            "unexpected redirect location: {location}"
        );
        assert!(find_integration(&app, &tp).await.is_none());

        // 検証の時点で消えていた場合も同じ理由で戻す（入れ直し先が無いのは同じ）
        let vanished_id = unique_installation_id();
        Mock::given(method("GET"))
            .and(path(format!("/app/installations/{vanished_id}")))
            .respond_with(ResponseTemplate::new(404).set_body_string("Not Found"))
            .with_priority(1)
            .mount(&mock_server)
            .await;
        let location = callback_location(vanished_id).await;
        assert!(
            location.contains("github_error=installation_gone"),
            "unexpected redirect location: {location}"
        );
        assert!(find_integration(&app, &tp).await.is_none());

        app.cleanup_user(user.id).await;
        app.reset_session_client();
    }

    // 16. 他のテナントで連携済みのインストールを、別のテナントから連携できる（TASK-593）
    authorize_flow_scenarios(&mut app, &mock_server).await;

    // 17. 連携を変えられる人と、状態を読める人（TASK-595）
    integration_manager_scenarios(&mut app).await;

    // 18. プロジェクト Admin の解除は、GitHub 側の App を外さない（TASK-595）
    project_admin_disconnect_scenarios(&mut app, &mock_server).await;

    // 19. GitHub の連携 API は Forgejo と連携中のプロジェクトを未連携として扱う（TASK-667）
    forgejo_project_scenarios(&mut app).await;
}

/// シナリオ 19: 連携の表は GitHub と Forgejo で 1 つ（1 プロジェクトに連携は 1 つ）。
/// GitHub の連携 API は Forgejo の行を「未連携」として答え、触らない。GitHub の接続は 409 で断る
async fn forgejo_project_scenarios(app: &mut TestApp) {
    let user = app.insert_user(false, false).await;
    let source = app.insert_tenant_project(user.id).await;
    let forgejo = insert_project_in_tenant(app, source.tenant_id).await;
    let empty = insert_project_in_tenant(app, source.tenant_id).await;
    app.login_session(&user.email, &user.password).await;

    let shared_id = unique_multi_repo_installation_id();
    let source_row = insert_integration(app, &source, user.id, shared_id, "repo-1").await;
    let forgejo_row = crate::common::insert_forgejo_integration(
        &app.state.db,
        forgejo.project_id,
        "https://code.example.org",
        "acme",
        "repo-3",
        3,
        user.id,
    )
    .await;
    let forgejo_row_now = || async {
        forge_integrations::Entity::find_by_id(forgejo_row.id)
            .one(&app.state.db)
            .await
            .expect("query forgejo row")
    };

    // 状態は未連携で、Forgejo の行の中身を返さない
    let body = integration_body(app, &forgejo).await;
    assert_eq!(body["connected"], false);
    assert!(body["repo_owner"].is_null() && body["repo_name"].is_null());

    // 解除・取り込みは 404 で、行は残る
    assert_eq!(
        app.delete_with_session(&integration_path(&forgejo))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.post_json_with_session(&import_path(&forgejo), serde_json::json!({}))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(forgejo_row_now().await, Some(forgejo_row.clone()));

    // GitHub の接続は 409 で、行に触らない
    let token = reuse_token(app, &forgejo, source_row.id).await;
    let response = connect(app, &forgejo, &token, "repo-3").await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let body: serde_json::Value = response.json().await.expect("conflict json");
    assert_eq!(body["message"], "integration-already-connected");
    assert_eq!(forgejo_row_now().await, Some(forgejo_row.clone()));

    // インストールから戻った callback は、409 の JSON ではなく理由付きで設定画面へ戻す（TASK-800）
    let state_token = get_install_state(app, &forgejo).await;
    let conflicted_id = unique_installation_id();
    let location = redirect_location(app, &callback_path(&state_token, conflicted_id)).await;
    assert!(
        location.contains("github_error=integration_already_connected"),
        "unexpected redirect location: {location}"
    );
    assert_eq!(forgejo_row_now().await, Some(forgejo_row.clone()));
    // 連携を解除した後、鮮度が切れていてもやり直せるよう、検証済みのインストールを控える
    assert_eq!(
        github_oauth_state::peek_pending_installation(&app.state.redis_client, forgejo.project_id)
            .await
            .expect("peek pending installation"),
        Some(conflicted_id),
    );

    // 対照: 未連携のプロジェクトへの接続は今までどおり通る
    let token = reuse_token(app, &empty, source_row.id).await;
    assert_eq!(
        connect(app, &empty, &token, "repo-3").await.status(),
        StatusCode::NO_CONTENT
    );
    let first = find_integration(app, &empty).await.expect("connected");

    // 同じリポジトリの選び直しは行を書き換え、id（接続の世代）は変えない
    let token = reuse_token(app, &empty, source_row.id).await;
    assert_eq!(
        connect(app, &empty, &token, "repo-3").await.status(),
        StatusCode::NO_CONTENT
    );
    let same = find_integration(app, &empty).await.expect("reselected");
    assert_eq!(same.id, first.id);

    // 別のリポジトリへの切り替えは行を作り直す。作成者と作成日時は前の行から引き継ぎ、
    // 前のリポジトリの行は残し、Issue のリンクは消す
    crate::common::insert_status(
        &app.state.db,
        Uuid::new_v4(),
        empty.project_id,
        "Todo",
        "#111111",
        0,
        entity::project_statuses::StatusCategory::Todo,
        true,
        false,
    )
    .await
    .expect("insert status");
    let creator = app.insert_user(false, false).await;
    let created_at: sea_orm::prelude::DateTimeWithTimeZone =
        "2026-01-02T03:04:05Z".parse().expect("created_at");
    forge_integrations::ActiveModel {
        id: Set(first.id),
        created_by: Set(creator.id),
        created_at: Set(created_at),
        ..Default::default()
    }
    .update(&app.state.db)
    .await
    .expect("rewrite creator");
    let old = service::forge::integration::Integration::Github(first.clone());
    let import = async |number: i32| {
        service::github::sync::apply_issue(
            &app.state.db,
            &old,
            &service::github::sync::IssueUpdate {
                number,
                content: service::github::sync::SyncedContent {
                    title: format!("issue {number}"),
                    body: String::new(),
                    closed: false,
                },
                updated_at: chrono::Utc::now(),
            },
        )
        .await
        .expect("apply issue");
        entity::github_issue_links::Entity::find()
            .filter(entity::github_issue_links::Column::ProjectId.eq(empty.project_id))
            .all(&app.state.db)
            .await
            .expect("query issue links")
            .len()
    };
    assert_eq!(import(1).await, 1);
    let token = reuse_token(app, &empty, source_row.id).await;
    assert_eq!(
        connect(app, &empty, &token, "repo-2").await.status(),
        StatusCode::NO_CONTENT
    );
    let second = find_integration(app, &empty).await.expect("reconnected");
    assert_ne!(second.id, first.id);
    assert_eq!(second.repo_name, "repo-2");
    assert_eq!(second.created_by, creator.id);
    assert_eq!(second.created_at, created_at);
    // 切り替えの前に連携行を読んだ取り込みは、何も書かない（前のリンクも残っていない）
    assert_eq!(import(2).await, 0);
    let old_repository = entity::forge_repositories::Entity::find()
        .filter(entity::forge_repositories::Column::ProjectId.eq(empty.project_id))
        .filter(entity::forge_repositories::Column::Name.eq("repo-3"))
        .one(&app.state.db)
        .await
        .expect("query repository");
    assert!(old_repository.is_some());

    // インストールのトークンの書き戻しは GitHub の行だけに当たる
    let written = service::forge::integration::update_github(
        &app.state.db,
        forgejo_row.id,
        forgejo_row.project_id,
        shared_id,
        "acme",
        "repo-2",
        "enc".into(),
        chrono::Utc::now().into(),
    )
    .await
    .expect("update github");
    assert_eq!(written, 0);
    assert_eq!(forgejo_row_now().await, Some(forgejo_row));

    app.cleanup_user(user.id).await;
    app.reset_session_client();
}

fn import_path(tp: &TestTenantProject) -> String {
    format!(
        "/v1/tenants/{}/projects/{}/github/import",
        tp.tenant_id, tp.project_id
    )
}

async fn insert_tenant_member(app: &TestApp, tenant_id: Uuid, user_id: Uuid, role: TenantRole) {
    tenant_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        tenant_id: Set(tenant_id),
        user_id: Set(user_id),
        role: Set(role),
        department: Set(None),
        position: Set(None),
        team: Set(None),
    }
    .insert(&app.state.db)
    .await
    .expect("insert tenant member");
}

async fn insert_project_member(app: &TestApp, project_id: Uuid, user_id: Uuid, role: ProjectRole) {
    project_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id),
        user_id: Set(user_id),
        role: Set(role),
    }
    .insert(&app.state.db)
    .await
    .expect("insert project member");
}

async fn remove_tenant_member(app: &TestApp, tenant_id: Uuid, user_id: Uuid) {
    tenant_members::Entity::delete_many()
        .filter(tenant_members::Column::TenantId.eq(tenant_id))
        .filter(tenant_members::Column::UserId.eq(user_id))
        .exec(&app.state.db)
        .await
        .expect("delete tenant member");
}

/// 個人プロジェクト（Inbox）を作る。持ち主はプロジェクト Admin の ACE を持つ。
async fn insert_personal_project(
    app: &TestApp,
    tenant_id: Uuid,
    owner_id: Uuid,
) -> TestTenantProject {
    let project_id = Uuid::new_v4();
    projects::ActiveModel {
        id: Set(project_id),
        name: Set("inbox".into()),
        description: Set(String::new()),
        tenant_id: Set(tenant_id),
        icon_emoji: Set(None),
        icon_url: Set(None),
        icon_storage_key: Set(None),
        key: Set(format!("ME{}", project_id.to_string()[..8].to_uppercase())),
        personal_owner_id: Set(Some(owner_id)),
        inherit_tenant_members: Set(true),
        default_status_id: Set(None),
        default_done_status_id: Set(None),
        is_public: Set(false),
        public_attachments: Set(false),
        public_reviews: Set(false),
        auto_progress_on_done: Set(false),
    }
    .insert(&app.state.db)
    .await
    .expect("insert personal project");
    insert_project_member(app, project_id, owner_id, ProjectRole::Admin).await;
    TestTenantProject {
        tenant_id,
        project_id,
    }
}

/// インストールの callback が、GitHub のユーザー認可へ回したことを確かめて、その state を返す。
/// 選択トークンも連携行も出さずに回すので、フラグメントは付かない。
fn authorize_state_from_redirect(location: &str) -> String {
    assert!(
        location.starts_with("https://github.com/login/oauth/authorize?client_id="),
        "unexpected redirect location: {location}"
    );
    assert!(
        !location.contains("github_select"),
        "unexpected redirect location: {location}"
    );
    state_from_install_url(location)
}

/// セッションを別の利用者に切り替える。
async fn login_as(app: &mut TestApp, user: &TestUser) {
    app.reset_session_client();
    app.login_session(&user.email, &user.password).await;
}

async fn install_status(app: &TestApp, tp: &TestTenantProject) -> StatusCode {
    app.get_with_session(&install_path(tp)).await.status()
}

async fn integration_body(app: &TestApp, tp: &TestTenantProject) -> serde_json::Value {
    let response = app.get_with_session(&integration_path(tp)).await;
    assert_eq!(response.status(), StatusCode::OK);
    response.json().await.expect("integration json")
}

/// シナリオ 17: 連携を変えられるのは Webhook 管理と同じ人（オーナー、プロジェクト Admin、
/// 共有プロジェクトのテナント Admin）。状態はプロジェクトに入れる人が読める（TASK-595）。
///
/// 修正前はテナントのオーナーしか通らず、テナント Admin もプロジェクト Admin も、状態の
/// 取得を含む全部の口で 403 になっていた。
///
/// 連携先を選ぶ根拠は別に決まる。オーナーとテナント Admin はテナントが使っている
/// インストールを再利用できる。プロジェクト Admin の ACE だけで通る人は、インストールが見える
/// 全リポジトリの admin であることを GitHub に確かめる経路でしか選べない。
async fn integration_manager_scenarios(app: &mut TestApp) {
    let owner = app.insert_user(false, false).await;
    let tenant_admin = app.insert_user(false, false).await;
    let project_admin = app.insert_user(false, false).await;
    let member = app.insert_user(false, false).await;
    let outsider = app.insert_user(false, false).await;
    let demoted = app.insert_user(false, false).await;
    let removed = app.insert_user(false, false).await;
    let former = app.insert_user(false, false).await;

    // P: 継承ありの共有プロジェクト。
    let p = app.insert_tenant_project(owner.id).await;
    insert_tenant_member(app, p.tenant_id, tenant_admin.id, TenantRole::Admin).await;
    insert_tenant_member(app, p.tenant_id, project_admin.id, TenantRole::Member).await;
    insert_tenant_member(app, p.tenant_id, member.id, TenantRole::Member).await;
    insert_project_member(app, p.project_id, project_admin.id, ProjectRole::Admin).await;

    // Q: 継承を切った共有プロジェクト。オーナーとテナント Admin だけが入れる。installation X を使う。
    let q = insert_project_in_tenant(app, p.tenant_id).await;
    stop_inheriting(&app.state.db, q.project_id).await;
    let x_id = unique_old_installation_id();
    let x_row = insert_integration(app, &q, owner.id, x_id, "repo-1").await;

    // R: 継承ありの共有プロジェクト。installation Y を使う。
    let r = insert_project_in_tenant(app, p.tenant_id).await;
    let y_id = unique_old_installation_id();
    let y_row = insert_integration(app, &r, owner.id, y_id, "repo-2").await;

    // テナント Admin の Inbox。installation Z を使う。Inbox ではテナント Admin も ACE だけの人。
    let admin_inbox = insert_personal_project(app, p.tenant_id, tenant_admin.id).await;
    let z_id = unique_old_installation_id();
    let z_row = insert_integration(app, &admin_inbox, tenant_admin.id, z_id, "repo-5").await;

    // --- テナント Admin ---
    login_as(app, &tenant_admin).await;
    assert_eq!(install_status(app, &p).await, StatusCode::OK);
    assert_eq!(
        app.get_with_session(&authorize_path(&p)).await.status(),
        StatusCode::OK
    );
    let body = integration_body(app, &p).await;
    assert_eq!(body["connected"], false);
    assert_eq!(body["can_manage"], true);

    // 再利用の候補は、本人がオーナーかテナント Admin として管理するプロジェクトのものだけ。
    // 載っていない閉じた Q の X も出る。ACE だけで管理する自分の Inbox の Z は出ない。
    let candidates: std::collections::BTreeSet<String> = reusable_installations(app, &p)
        .await
        .iter()
        .map(|c| c["source_integration_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        candidates,
        [x_row.id.to_string(), y_row.id.to_string()].into()
    );

    // 自分の Inbox の連携行は、共有プロジェクトへの再利用元にならない。
    assert_eq!(
        post_reuse(app, &p, z_row.id).await.status(),
        StatusCode::NOT_FOUND
    );
    // callback に Z を差し込んでも「使用中」として扱わない。
    let state_token = get_install_state(app, &p).await;
    let location = redirect_location(app, &callback_path_without_code(&state_token, z_id)).await;
    assert!(
        location.contains("github_error=installation_authorization_required"),
        "unexpected redirect location: {location}"
    );
    // Inbox の中では ACE だけの人なので、テナントの信頼による再利用は出ない。
    assert!(reusable_installations(app, &admin_inbox).await.is_empty());

    // 載っていない閉じたプロジェクト Q も、状態を読めて、変えられる。
    assert_eq!(install_status(app, &q).await, StatusCode::OK);
    let body = integration_body(app, &q).await;
    assert_eq!(body["connected"], true);
    assert_eq!(body["can_manage"], true);

    // X と Y は本人が変えられる Q と R が使っているので、オーナーと同じく code なしで先へ進む。
    for installation_id in [x_id, y_id] {
        let state_token = get_install_state(app, &p).await;
        let location = redirect_location(
            app,
            &callback_path_without_code(&state_token, installation_id),
        )
        .await;
        assert!(
            location.contains("github_select="),
            "unexpected redirect location: {location}"
        );
    }
    assert!(find_integration(app, &p).await.is_none());

    // Y を再利用して P を連携する。
    let select_token = reuse_token(app, &p, y_row.id).await;
    assert_eq!(
        get_repositories(app, &p, &select_token).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        connect(app, &p, &select_token, "repo-3").await.status(),
        StatusCode::NO_CONTENT
    );
    let p_row = find_integration(app, &p).await.expect("integration row");
    assert_eq!(p_row.installation_id, y_id);
    assert_eq!(p_row.created_by, tenant_admin.id);

    // GitHub のユーザー認可の経路も、選択トークンの発行まで通る。
    let authorize = authorize_token(app, &p, &owner_code(y_id)).await;
    let candidate_id = only_candidate(app, &p, &authorize).await;
    assert_eq!(
        post_authorized_select(app, &p, &authorize, candidate_id)
            .await
            .status(),
        StatusCode::OK
    );

    // PAT では使えない（セッション専用のまま）。
    let pat = app
        .insert_pat(tenant_admin.id, p.tenant_id, vec![Scope::Api], None)
        .await;
    assert_eq!(
        app.get_with_bearer(&integration_path(&p), &pat)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.get_with_bearer(&install_path(&p), &pat).await.status(),
        StatusCode::FORBIDDEN
    );

    // --- テナント Member（P に入れるが、変えられない）---
    login_as(app, &member).await;
    let body = integration_body(app, &p).await;
    assert_eq!(body["connected"], true);
    assert_eq!(body["repo_owner"], "acme");
    assert_eq!(body["repo_name"], "repo-3");
    assert_eq!(body["can_manage"], false);
    assert!(body.get("installation_id").is_none());

    assert_eq!(install_status(app, &p).await, StatusCode::FORBIDDEN);
    for path in [
        authorize_path(&p),
        installations_path(&p),
        authorized_installations_path(&p),
    ] {
        assert_eq!(
            app.get_with_session(&path).await.status(),
            StatusCode::FORBIDDEN,
            "GET {path}"
        );
    }
    assert_eq!(
        post_reuse(app, &p, y_row.id).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        get_repositories(app, &p, "any-token").await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        connect(app, &p, "any-token", "repo-4").await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.post_json_with_session(
            &authorized_select_path(&p),
            serde_json::json!({ "authorize_token": "any-token", "candidate_id": Uuid::new_v4() }),
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.post_json_with_session(&import_path(&p), serde_json::json!({}))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.delete_with_session(&integration_path(&p))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let unchanged = find_integration(app, &p).await.expect("integration row");
    assert_eq!(unchanged.repo_name, "repo-3");

    // 個人プロジェクト: 持ち主（プロジェクト Admin）は変えられる。
    let inbox = insert_personal_project(app, p.tenant_id, member.id).await;
    insert_project_member(app, inbox.project_id, tenant_admin.id, ProjectRole::Member).await;
    assert_eq!(install_status(app, &inbox).await, StatusCode::OK);

    // --- プロジェクト Admin（テナントロールは Member）---
    // P は、複数のリポジトリが見える Y に連携済み。
    login_as(app, &project_admin).await;
    assert_eq!(install_status(app, &p).await, StatusCode::OK);
    assert_eq!(integration_body(app, &p).await["can_manage"], true);

    // ACE だけでは、テナントの信頼による再利用を使えない。自分が管理する P 自身の行でも、
    // そのインストールが見える全リポジトリを任せる根拠にならない。
    // 入れない Q は変えることも読むこともできず、その連携行 X も、存在しないのと同じ 404。
    assert_eq!(install_status(app, &q).await, StatusCode::FORBIDDEN);
    assert_eq!(
        app.get_with_session(&integration_path(&q)).await.status(),
        StatusCode::FORBIDDEN
    );
    assert!(reusable_installations(app, &p).await.is_empty());
    for source in [p_row.id, y_row.id, x_row.id] {
        let response = post_reuse(app, &p, source).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let body: serde_json::Value = response.json().await.expect("reuse error json");
        assert!(body.get("select_token").is_none());
    }

    // インストール画面から戻っても、クエリの installation_id では先へ進まない。state に
    // 束縛済みの Y でも選択トークンは出ず、GitHub のユーザー認可へ回る。
    let state_token = get_install_state(app, &p).await;
    let location = redirect_location(app, &callback_path_without_code(&state_token, y_id)).await;
    let authorize_state = authorize_state_from_redirect(&location);

    // admin でないリポジトリがある利用者は、連携先を選べない。
    let location = redirect_location(
        app,
        &authorize_callback_path(&authorize_state, &format!("member-{y_id}")),
    )
    .await;
    let authorize = authorize_token_from_location(&location);
    let candidate_id = only_candidate(app, &p, &authorize).await;
    assert_select_rejected(
        post_authorized_select(app, &p, &authorize, candidate_id).await,
        StatusCode::FORBIDDEN,
        "github-installation-admin-required",
    )
    .await;
    let unchanged = find_integration(app, &p).await.expect("integration row");
    assert_eq!(unchanged.repo_name, "repo-3");

    // 連携済みのプロジェクトでは、候補は今のインストールだけ。別のインストールが見えても
    // 出さない（確定できないため）。今のインストールが見えない利用者は先へ進めない。
    let other_id = unique_old_installation_id();
    let authorize = authorize_token(app, &p, &format!("multi-{other_id}-{y_id}")).await;
    let candidate_id = only_candidate(app, &p, &authorize).await;
    let state_token = get_authorize_state(app, &p).await;
    let location = redirect_location(
        app,
        &authorize_callback_path(&state_token, &owner_code(other_id)),
    )
    .await;
    assert!(
        location.contains("github_error=installation_forbidden"),
        "unexpected redirect location: {location}"
    );

    // 全リポジトリの admin なら、GitHub の確認を根拠に連携先を替えられる。
    let response = post_authorized_select(app, &p, &authorize, candidate_id).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value = response.json().await.expect("select json");
    let select_token = body["select_token"].as_str().expect("select_token");
    assert_eq!(
        get_repositories(app, &p, select_token).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        connect(app, &p, select_token, "repo-4").await.status(),
        StatusCode::NO_CONTENT
    );
    let changed = find_integration(app, &p).await.expect("integration row");
    assert_eq!(changed.installation_id, y_id);
    assert_eq!(changed.repo_name, "repo-4");

    // --- テナントを外れたあとも ACE が残る人 ---
    // 自分の Inbox を installation W に連携し、共有プロジェクト S の Admin の ACE を持つ。
    insert_tenant_member(app, p.tenant_id, former.id, TenantRole::Member).await;
    let former_inbox = insert_personal_project(app, p.tenant_id, former.id).await;
    let w_id = unique_old_installation_id();
    let w_row = insert_integration(app, &former_inbox, former.id, w_id, "repo-6").await;
    let s = insert_project_in_tenant(app, p.tenant_id).await;
    insert_project_member(app, s.project_id, former.id, ProjectRole::Admin).await;
    remove_tenant_member(app, p.tenant_id, former.id).await;

    login_as(app, &former).await;
    assert_eq!(install_status(app, &s).await, StatusCode::OK);
    // 残った Inbox の ACE は、W を S へ持ち込む根拠にならない。
    assert!(reusable_installations(app, &s).await.is_empty());
    assert_eq!(
        post_reuse(app, &s, w_row.id).await.status(),
        StatusCode::NOT_FOUND
    );
    let state_token = get_install_state(app, &s).await;
    let location = redirect_location(app, &callback_path_without_code(&state_token, w_id)).await;
    authorize_state_from_redirect(&location);
    assert!(find_integration(app, &s).await.is_none());

    // --- 選択トークンを得たあとで、テナント Admin から外れた人 ---
    insert_tenant_member(app, p.tenant_id, demoted.id, TenantRole::Admin).await;
    login_as(app, &demoted).await;
    let select_token = reuse_token(app, &p, y_row.id).await;
    assert_eq!(
        get_repositories(app, &p, &select_token).await.status(),
        StatusCode::OK
    );
    // テナント Member へ下がり、P の Admin の ACE だけが残る。連携は変えられるが、テナントの
    // 信頼で発行したトークンはもう使えない。
    remove_tenant_member(app, p.tenant_id, demoted.id).await;
    insert_tenant_member(app, p.tenant_id, demoted.id, TenantRole::Member).await;
    insert_project_member(app, p.project_id, demoted.id, ProjectRole::Admin).await;
    assert_eq!(install_status(app, &p).await, StatusCode::OK);
    assert_eq!(
        get_repositories(app, &p, &select_token).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        connect(app, &p, &select_token, "repo-7").await.status(),
        StatusCode::FORBIDDEN
    );
    let unchanged = find_integration(app, &p).await.expect("integration row");
    assert_eq!(unchanged.repo_name, "repo-4");

    // --- state と選択トークンを得たあとで、テナントから外された人 ---
    insert_tenant_member(app, p.tenant_id, removed.id, TenantRole::Admin).await;
    login_as(app, &removed).await;
    let state_token = get_install_state(app, &p).await;
    let select_token = reuse_token(app, &p, y_row.id).await;
    remove_tenant_member(app, p.tenant_id, removed.id).await;
    assert_eq!(
        app.get_with_session(&callback_path_without_code(&state_token, y_id))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        get_repositories(app, &p, &select_token).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        connect(app, &p, &select_token, "repo-7").await.status(),
        StatusCode::FORBIDDEN
    );
    let unchanged = find_integration(app, &p).await.expect("integration row");
    assert_eq!(unchanged.repo_name, "repo-4");

    // --- テナントに居ない人 ---
    login_as(app, &outsider).await;
    assert_eq!(install_status(app, &p).await, StatusCode::FORBIDDEN);
    assert_eq!(
        app.get_with_session(&integration_path(&p)).await.status(),
        StatusCode::FORBIDDEN
    );

    // --- オーナー: 今までどおり全部の連携行を使える（絞り込みが掛からない）---
    login_as(app, &owner).await;
    assert_eq!(integration_body(app, &p).await["can_manage"], true);
    // X（Q）、Y（R と P）、Z と W（個人プロジェクト）の 4 件。
    let candidates = reusable_installations(app, &p).await;
    assert_eq!(candidates.len(), 4, "candidates: {candidates:?}");
    assert_eq!(post_reuse(app, &p, x_row.id).await.status(), StatusCode::OK);

    // --- テナント Admin: 個人プロジェクトはテナントロールでは変えられない ---
    login_as(app, &tenant_admin).await;
    assert_eq!(integration_body(app, &inbox).await["can_manage"], false);
    assert_eq!(install_status(app, &inbox).await, StatusCode::FORBIDDEN);

    // 取り込みと解除。
    assert_eq!(
        app.post_json_with_session(&import_path(&p), serde_json::json!({}))
            .await
            .status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        app.delete_with_session(&integration_path(&p))
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert!(find_integration(app, &p).await.is_none());

    // 2FA の強制は落とさない。2FA の無いテナント Admin はここで止まる。
    execute_sql(
        &app.state.db,
        "UPDATE tenants SET require_2fa = true WHERE id = $1",
        vec![p.tenant_id.into()],
    )
    .await;
    let response = app.get_with_session(&install_path(&p)).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body: serde_json::Value = response.json().await.expect("2fa error json");
    assert_eq!(body["message"], "2fa-setup-required");

    // 未ログインは、状態の取得も 401。
    app.reset_session_client();
    assert_eq!(
        app.get(&integration_path(&p)).await.status(),
        StatusCode::UNAUTHORIZED
    );

    for user in [
        &tenant_admin,
        &project_admin,
        &member,
        &outsider,
        &demoted,
        &removed,
        &former,
        &owner,
    ] {
        app.cleanup_user(user.id).await;
    }
    app.reset_session_client();
}

/// シナリオ 18: 最後の連携行を解除しても、GitHub 側のアンインストールはテナントの信頼で
/// 任せられる人（オーナーと入れるテナント Admin）に限る（TASK-595）。
///
/// アンインストールは GitHub 側の組織の全対象リポジトリから App を外す。修正前は
/// プロジェクト Admin の ACE だけの人が最後の連携を解除すると、App ごと消えていた。
async fn project_admin_disconnect_scenarios(app: &mut TestApp, mock_server: &MockServer) {
    let owner = app.insert_user(false, false).await;
    let tenant_admin = app.insert_user(false, false).await;
    let project_admin = app.insert_user(false, false).await;

    let p = app.insert_tenant_project(owner.id).await;
    insert_tenant_member(app, p.tenant_id, tenant_admin.id, TenantRole::Admin).await;
    insert_tenant_member(app, p.tenant_id, project_admin.id, TenantRole::Member).await;
    insert_project_member(app, p.project_id, project_admin.id, ProjectRole::Admin).await;

    // プロジェクト Admin: 連携行は消えるが、他に使う行が無くても App は残す。
    let p_id = unique_old_installation_id();
    insert_integration(app, &p, owner.id, p_id, "repo-1").await;
    login_as(app, &project_admin).await;
    assert_eq!(
        app.delete_with_session(&integration_path(&p))
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert!(find_integration(app, &p).await.is_none());
    assert_eq!(
        delete_installation_count(mock_server, p_id).await,
        0,
        "プロジェクト Admin の解除で GitHub App をアンインストールしない"
    );

    // 対照: テナント Admin とオーナーの解除は、最後の連携なら今までどおり App も外す。
    for user in [&tenant_admin, &owner] {
        let installation_id = unique_old_installation_id();
        insert_integration(app, &p, owner.id, installation_id, "repo-2").await;
        login_as(app, user).await;
        assert_eq!(
            app.delete_with_session(&integration_path(&p))
                .await
                .status(),
            StatusCode::NO_CONTENT
        );
        assert!(find_integration(app, &p).await.is_none());
        assert_eq!(
            delete_installation_count(mock_server, installation_id).await,
            1,
            "テナントの信頼で任せられる人の解除は GitHub App もアンインストールする"
        );
    }

    for user in [&tenant_admin, &project_admin, &owner] {
        app.cleanup_user(user.id).await;
    }
    app.reset_session_client();
}

/// GitHub App 未設定の環境では 404 ではなく 503 (`feature-disabled`) を返す（TASK-30）。
/// 修正前の main では `require_github_app()` が `AppError::NotFound` (404) を返すため fail する。
#[serial_test::serial]
#[tokio::test]
async fn github_app_disabled_returns_503() {
    async fn assert_disabled(response: reqwest::Response, label: &str, expect_no_store: bool) {
        assert_eq!(
            response.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "{label}: expected 503 Service Unavailable"
        );
        assert!(
            response.headers().get("retry-after").is_none(),
            "{label}: Retry-After must not be set"
        );
        if expect_no_store {
            let cache_control = response
                .headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok());
            assert_eq!(
                cache_control,
                Some("no-store"),
                "{label}: Cache-Control must be no-store"
            );
        }
        let body: serde_json::Value = response.json().await.expect("error json body");
        assert_eq!(
            body,
            serde_json::json!({ "message": "feature-disabled" }),
            "{label}: unexpected response body"
        );
    }

    let mut app = TestApp::new_without_github().await;

    // 署名検証より先に未設定で 503 になる。
    let webhook = app
        .post_json("/v1/github/webhook", serde_json::json!({}))
        .await;
    assert_disabled(webhook, "POST /v1/github/webhook", false).await;

    let user = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(user.id).await;
    app.login_session(&user.email, &user.password).await;

    let integration = app.get_with_session(&integration_path(&tp)).await;
    assert_disabled(integration, "GET /github/integration", false).await;

    let install = app.get_with_session(&install_path(&tp)).await;
    assert_disabled(install, "GET /github/install", false).await;

    let callback = app
        .get_with_session(&callback_path("unused-state", 12345))
        .await;
    assert_disabled(callback, "GET /v1/github/callback", false).await;

    let sha = "a".repeat(40);
    let snippet_url =
        format!("/v1/github/snippet?owner=acme&repo=demo&sha={sha}&path=src/lib.rs&start=1&end=5");
    let snippet = app.get_with_session(&snippet_url).await;
    assert_disabled(snippet, "GET /v1/github/snippet", true).await;

    app.cleanup_user(user.id).await;
}
