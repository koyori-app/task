//! Forgejo 連携の API（TASK-667、docs/dev/features/tasks/9.github-app.md の Forgejo の節）。
//!
//! 認可 → callback → `#forgejo_select` → リポジトリ一覧 → 接続 → 取得 → 解除と、その拒否系・
//! 掃除・繋ぎ直し・別ホストとの競合を、サブパス（`/git`）に置いた Forgejo の mock で確かめる。

use std::time::Duration;

use crate::common::forgejo::{
    FORGEJO_BOT_TOKEN, FORGEJO_USER_TOKEN, FORGEJO_WEBHOOK_URL, ForgejoMock, authorization,
    bot_auth, user_auth,
};
use crate::common::{TestApp, TestTenantProject, TestUser, insert_github_integration};
use crate::forge_commit_links_integration::unique_installation_id;
use entity::forge_integrations;
use entity::scopes::Scope;
use entity::tenant_members::{self, TenantRole};
use reqwest::StatusCode;
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};
use serde_json::json;
use url::Url;
use uuid::Uuid;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, ResponseTemplate};

const OWNER: &str = "me";
const NAME: &str = "app";
const REPO_ID: i64 = 7001;
const HOOK_ID: i64 = 9001;

fn base(tp: &TestTenantProject) -> String {
    format!(
        "/v1/tenants/{}/projects/{}/forgejo",
        tp.tenant_id, tp.project_id
    )
}

struct Setup {
    app: TestApp,
    mock: ForgejoMock,
    owner: TestUser,
    tp: TestTenantProject,
}

/// Forgejo を許可して起こし、プロジェクトの持ち主でログインする。
async fn setup() -> Setup {
    let mock = ForgejoMock::start().await;
    mock.mount_token_exchange().await;
    let mut app = TestApp::new_with_forgejo(&mock.url).await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    Setup {
        app,
        mock,
        owner,
        tp,
    }
}

/// 認可を始めて callback まで進め、選択トークンを返す。
async fn select_token(s: &Setup) -> String {
    let state = authorize_state(s).await;
    let location = callback_location(s, &format!("state={state}&code=the-code")).await;
    let (_, token) = location
        .split_once("#forgejo_select=")
        .unwrap_or_else(|| panic!("選択トークンはフラグメントで渡す: {location}"));
    assert!(!location.contains(FORGEJO_USER_TOKEN));
    token.to_string()
}

/// 認可を始めて、認可画面へ渡した state を返す。
async fn authorize_state(s: &Setup) -> String {
    let res = s
        .app
        .get(&format!(
            "{}/authorize?instance_url={}",
            base(&s.tp),
            urlencoding::encode(&s.mock.url)
        ))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value = res.json().await.expect("authorize json");
    let url = Url::parse(body["url"].as_str().expect("authorize url")).expect("parse url");
    assert_eq!(
        url.as_str().split('?').next(),
        Some(format!("{}/login/oauth/authorize", s.mock.url).as_str()),
        "サブパスを保ったインスタンスの認可画面へ送る"
    );
    url.query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.to_string())
        .expect("state")
}

/// callback を叩き、戻り先の URL を返す。
async fn callback_location(s: &Setup, query: &str) -> String {
    let callback = s.app.get(&format!("/v1/forgejo/callback?{query}")).await;
    assert_eq!(callback.status(), StatusCode::TEMPORARY_REDIRECT);
    callback
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .expect("callback location")
        .to_string()
}

/// 戻り先が決まった後の失敗は、JSON ではなく設定画面へ理由付きで戻す。
#[tokio::test]
async fn a_callback_without_code_returns_to_the_settings() {
    let s = setup().await;
    let state = authorize_state(&s).await;
    let location = callback_location(&s, &format!("state={state}")).await;
    assert!(
        location.ends_with("&forgejo_error=authorization_denied"),
        "{location}"
    );
    // 対照: 新しい state と code なら選択トークンを返す
    assert!(!select_token(&s).await.is_empty());
}

async fn list_repositories(s: &Setup, token: &str) -> reqwest::Response {
    s.app
        .client()
        .get(format!("{}{}/repositories", s.app.base_url(), base(&s.tp)))
        .header("X-Forgejo-Select-Token", token)
        .send()
        .await
        .expect("list repositories")
}

async fn connect(s: &Setup, token: &str, owner: &str, name: &str) -> reqwest::Response {
    s.app
        .post_json_with_session(
            &format!("{}/connect", base(&s.tp)),
            json!({ "select_token": token, "repo_owner": owner, "repo_name": name }),
        )
        .await
}

async fn error_of(res: reqwest::Response) -> String {
    res.text().await.unwrap_or_default()
}

async fn rows(app: &TestApp, project_id: Uuid) -> Vec<forge_integrations::Model> {
    forge_integrations::Entity::find()
        .filter(forge_integrations::Column::ProjectId.eq(project_id))
        .all(&app.state.db)
        .await
        .expect("query integrations")
}

/// 接続に要る口（利用者 admin・Bot に書き込み・hook の一覧と作成と削除）を張る。
async fn mount_connectable(mock: &ForgejoMock, owner: &str, name: &str, id: i64, hook: i64) {
    mock.mount_user_repo(owner, name, id, true).await;
    mock.mount_bot_repo(owner, name, id, true).await;
    mock.mount_hooks(owner, name, json!([])).await;
    mock.mount_create_hook(owner, name, hook).await;
    mock.mount_delete_hook(owner, name, hook, 204).await;
}

#[tokio::test]
async fn connect_flow_registers_a_hook_and_disconnect_deletes_it() {
    let s = setup().await;
    s.mock.mount_user_repos(55).await;
    mount_connectable(&s.mock, OWNER, NAME, REPO_ID, HOOK_ID).await;

    let token = select_token(&s).await;

    // 一覧: 2 ページ目まで読み、admin でないものを除き、組織のリポジトリも入る
    let res = list_repositories(&s, &token).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value = res.json().await.expect("repositories json");
    let names: Vec<(String, String)> = body["repositories"]
        .as_array()
        .expect("repositories")
        .iter()
        .map(|r| {
            (
                r["owner"].as_str().unwrap().to_string(),
                r["name"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let expected: Vec<(String, String)> = (1..=55)
        .filter(|id| id % 3 != 0)
        .map(|id| {
            let owner = if id % 5 == 0 { "org" } else { "me" };
            (owner.to_string(), format!("repo-{id}"))
        })
        .collect();
    assert_eq!(names, expected);
    assert!(names.iter().any(|(o, n)| o == "org" && n == "repo-55"));
    assert_eq!(
        s.mock
            .requests("GET", &s.mock.api("/user/repos"))
            .await
            .len(),
        2
    );

    let res = connect(&s, &token, OWNER, NAME).await;
    assert_eq!(
        res.status(),
        StatusCode::NO_CONTENT,
        "{}",
        error_of(res).await
    );

    // hook の作成は利用者のトークンで、6 個の event と設定の URL を載せる
    let created = s
        .mock
        .requests("POST", &s.mock.api(&format!("/repos/{OWNER}/{NAME}/hooks")))
        .await;
    assert_eq!(created.len(), 1);
    assert_eq!(authorization(&created[0]), user_auth());
    let hook: serde_json::Value = created[0].body_json().expect("hook body");
    assert_eq!(hook["type"], "forgejo");
    assert_eq!(hook["config"]["content_type"], "json");
    assert_eq!(hook["config"]["url"], FORGEJO_WEBHOOK_URL);
    assert_eq!(
        hook["events"],
        json!([
            "push",
            "create",
            "delete",
            "issues_only",
            "pull_request_only",
            "pull_request_sync"
        ])
    );
    // Bot の書き込み権限の確認は Bot のトークンで
    let repo_reads = s
        .mock
        .requests("GET", &s.mock.api(&format!("/repos/{OWNER}/{NAME}")))
        .await;
    assert!(
        repo_reads
            .iter()
            .any(|r| authorization(r) == format!("token {FORGEJO_BOT_TOKEN}"))
    );

    let row = rows(&s.app, s.tp.project_id).await.pop().expect("row");
    assert_eq!(row.host, "forgejo");
    assert_eq!(row.host_url, s.mock.url);
    assert_eq!(row.repo_id, Some(REPO_ID));
    assert_eq!(row.webhook_id, Some(HOOK_ID));
    let secret = row.webhook_secret_enc.expect("secret");
    assert!(!hook["config"]["secret"].as_str().unwrap().is_empty());
    assert_ne!(
        secret,
        hook["config"]["secret"].as_str().unwrap(),
        "暗号化して持つ"
    );

    let res = s.app.get(&format!("{}/integration", base(&s.tp))).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value = res.json().await.expect("integration json");
    assert_eq!(body["connected"], true);
    assert_eq!(body["host_url"], s.mock.url.as_str());
    assert_eq!(body["repo_owner"], OWNER);
    assert_eq!(body["can_manage"], true);
    assert_eq!(body["instances"], json!([s.mock.url]));

    // 確定に使ったトークンはもう使えない
    assert_eq!(
        list_repositories(&s, &token).await.status(),
        StatusCode::BAD_REQUEST
    );

    let res = s
        .app
        .delete_with_session(&format!("{}/integration", base(&s.tp)))
        .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert!(rows(&s.app, s.tp.project_id).await.is_empty());
    let deleted = s
        .mock
        .requests(
            "DELETE",
            &s.mock
                .api(&format!("/repos/{OWNER}/{NAME}/hooks/{HOOK_ID}")),
        )
        .await;
    assert_eq!(deleted.len(), 1);
    // 解除者は Forgejo を連携していないので Bot で消す
    assert_eq!(authorization(&deleted[0]), bot_auth());
}

#[tokio::test]
async fn rejections_leave_the_select_token_usable() {
    let s = setup().await;
    s.mock.mount_user_repos(1).await;
    // admin でないリポジトリ
    s.mock.mount_user_repo(OWNER, "not-admin", 1, false).await;
    // Bot が読み取りだけ
    s.mock.mount_user_repo(OWNER, "read-only", 2, true).await;
    s.mock.mount_bot_repo(OWNER, "read-only", 2, false).await;
    // Bot が招待されていない（Bot の要求は 404）
    s.mock.mount_user_repo(OWNER, "no-bot", 3, true).await;
    Mock::given(method("GET"))
        .and(path(s.mock.api(&format!("/repos/{OWNER}/no-bot"))))
        .and(header("authorization", bot_auth().as_str()))
        .respond_with(ResponseTemplate::new(404))
        .mount(&s.mock.server)
        .await;

    let token = select_token(&s).await;

    let res = connect(&s, &token, OWNER, "not-admin").await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert!(error_of(res).await.contains("forgejo-repo-admin-required"));
    for name in ["read-only", "no-bot"] {
        let res = connect(&s, &token, OWNER, name).await;
        assert_eq!(res.status(), StatusCode::CONFLICT, "{name}");
        assert!(error_of(res).await.contains("forgejo-bot-access-missing"));
    }
    assert!(
        s.mock
            .requests(
                "POST",
                &s.mock.api(&format!("/repos/{OWNER}/read-only/hooks"))
            )
            .await
            .is_empty(),
        "hook は作らない"
    );
    assert!(rows(&s.app, s.tp.project_id).await.is_empty());
    // 同じトークンでやり直せる
    assert_eq!(list_repositories(&s, &token).await.status(), StatusCode::OK);

    // GitHub と連携中のプロジェクトへは繋がない。Forgejo の解除は 404 で GitHub の行は残る
    insert_github_integration(
        &s.app.state.db,
        s.tp.project_id,
        unique_installation_id(),
        "o",
        "n",
        s.owner.id,
    )
    .await;
    mount_connectable(&s.mock, OWNER, NAME, REPO_ID, HOOK_ID).await;
    let res = connect(&s, &token, OWNER, NAME).await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert!(
        error_of(res)
            .await
            .contains("integration-already-connected")
    );
    let res = s
        .app
        .delete_with_session(&format!("{}/integration", base(&s.tp)))
        .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let left = rows(&s.app, s.tp.project_id).await;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].host, "github");
    // GitHub 連携中は Forgejo の取得は未連携と答える
    let body: serde_json::Value = s
        .app
        .get(&format!("{}/integration", base(&s.tp)))
        .await
        .json()
        .await
        .expect("integration json");
    assert_eq!(body["connected"], false);
}

#[tokio::test]
async fn only_session_project_admins_can_manage() {
    let mut s = setup().await;
    // 一覧に無いインスタンスは外へ要求を出さずに断る
    let res = s
        .app
        .get(&format!(
            "{}/authorize?instance_url={}",
            base(&s.tp),
            urlencoding::encode("https://elsewhere.example.org")
        ))
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert!(error_of(res).await.contains("oauth-instance-not-allowed"));

    let authorize = format!(
        "{}/authorize?instance_url={}",
        base(&s.tp),
        urlencoding::encode(&s.mock.url)
    );
    let pat = s
        .app
        .insert_pat(s.owner.id, s.tp.tenant_id, vec![Scope::Api], None)
        .await;
    assert_eq!(
        s.app.get_with_bearer(&authorize, &pat).await.status(),
        StatusCode::FORBIDDEN
    );

    // テナントの一般メンバーは見られるが管理できない
    let member = s.app.insert_user(false, false).await;
    tenant_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        tenant_id: Set(s.tp.tenant_id),
        user_id: Set(member.id),
        role: Set(TenantRole::Member),
        department: Set(None),
        position: Set(None),
        team: Set(None),
    }
    .insert(&s.app.state.db)
    .await
    .expect("insert member");
    s.app.reset_session_client();
    s.app
        .login_session_no_content(&member.email, &member.password)
        .await;
    assert_eq!(s.app.get(&authorize).await.status(), StatusCode::FORBIDDEN);
    let res = s.app.get(&format!("{}/integration", base(&s.tp))).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value = res.json().await.expect("integration json");
    assert_eq!(body["can_manage"], false);
    assert_eq!(
        s.app
            .delete_with_session(&format!("{}/integration", base(&s.tp)))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn forgejo_routes_are_404_but_disconnect_works_when_forgejo_is_not_configured() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    assert_eq!(
        app.get(&format!("{}/integration", base(&tp)))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );

    // 設定を外す前に繋いだ連携は、解除できる（hook の削除だけを省く）
    crate::common::insert_forgejo_integration(
        &app.state.db,
        tp.project_id,
        "https://code.example.com",
        OWNER,
        NAME,
        REPO_ID,
        owner.id,
    )
    .await;
    assert_eq!(
        app.delete_with_session(&format!("{}/integration", base(&tp)))
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert!(rows(&app, tp.project_id).await.is_empty());
}

#[tokio::test]
async fn concurrent_connects_with_one_token_let_only_one_through() {
    let s = setup().await;
    mount_connectable(&s.mock, OWNER, NAME, REPO_ID, HOOK_ID).await;
    let token = select_token(&s).await;

    let (a, b) = tokio::join!(
        connect(&s, &token, OWNER, NAME),
        connect(&s, &token, OWNER, NAME)
    );
    let mut statuses = [a.status(), b.status()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::NO_CONTENT, StatusCode::BAD_REQUEST]);
    assert_eq!(rows(&s.app, s.tp.project_id).await.len(), 1);
    assert_eq!(
        s.mock
            .requests("POST", &s.mock.api(&format!("/repos/{OWNER}/{NAME}/hooks")))
            .await
            .len(),
        1
    );
}

/// GitHub の接続が、Forgejo の事前確認の後・行の再確認の前に確定する。
/// 作った hook を消し（消せなくても）、選択トークンを戻して 409 にする。
async fn github_wins_the_race(compensating_delete: u16) {
    let s = setup().await;
    s.mock.mount_user_repo(OWNER, NAME, REPO_ID, true).await;
    s.mock.mount_bot_repo(OWNER, NAME, REPO_ID, true).await;
    s.mock.mount_hooks(OWNER, NAME, json!([])).await;
    s.mock.mount_user_repos(1).await;
    // hook の作成の応答を遅らせ、その間に GitHub の行を入れる
    Mock::given(method("POST"))
        .and(path(s.mock.api(&format!("/repos/{OWNER}/{NAME}/hooks"))))
        .and(header("authorization", user_auth().as_str()))
        .respond_with(
            ResponseTemplate::new(201)
                .set_body_json(json!({
                    "id": HOOK_ID,
                    "config": { "url": FORGEJO_WEBHOOK_URL },
                    "created_at": chrono::Utc::now(),
                }))
                .set_delay(Duration::from_millis(1500)),
        )
        .mount(&s.mock.server)
        .await;
    s.mock
        .mount_delete_hook(OWNER, NAME, HOOK_ID, compensating_delete)
        .await;
    let token = select_token(&s).await;

    let db = s.app.state.db.clone();
    let (project_id, owner_id) = (s.tp.project_id, s.owner.id);
    let github = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        insert_github_integration(
            &db,
            project_id,
            unique_installation_id(),
            "o",
            "n",
            owner_id,
        )
        .await;
    });
    let res = connect(&s, &token, OWNER, NAME).await;
    github.await.expect("github insert");

    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert!(
        error_of(res)
            .await
            .contains("integration-already-connected")
    );
    let deleted = s
        .mock
        .requests(
            "DELETE",
            &s.mock
                .api(&format!("/repos/{OWNER}/{NAME}/hooks/{HOOK_ID}")),
        )
        .await;
    assert_eq!(deleted.len(), 1, "作った hook を消しに行く");
    // 戻したトークンの期限は延びない（hook の作成で待った 1.5 秒ぶん短い）
    let mut conn = s
        .app
        .state
        .redis_client
        .conn
        .acquire()
        .await
        .expect("redis");
    let pttl: i64 = redis::cmd("PTTL")
        .arg(format!("forgejo_select:{token}"))
        .query_async(&mut conn)
        .await
        .expect("pttl");
    drop(conn);
    let issued_ttl = service::forgejo::install_state::TTL_SECS as i64 * 1000;
    assert!(pttl > 0 && pttl <= issued_ttl - 1500, "{pttl}");
    // 選択トークンは戻り、同じトークンで一覧が読める
    assert_eq!(list_repositories(&s, &token).await.status(), StatusCode::OK);
    let left = rows(&s.app, s.tp.project_id).await;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].host, "github");
}

#[tokio::test]
async fn a_github_connect_racing_ahead_rolls_the_forgejo_hook_back() {
    github_wins_the_race(204).await;
}

#[tokio::test]
async fn a_failed_compensating_delete_still_answers_409_and_restores_the_token() {
    github_wins_the_race(503).await;
}

#[tokio::test]
async fn reconnect_changes_the_generation_and_sweeps_only_stale_own_hooks() {
    let s = setup().await;
    mount_connectable(&s.mock, OWNER, NAME, REPO_ID, HOOK_ID).await;
    let token = select_token(&s).await;
    assert_eq!(
        connect(&s, &token, OWNER, NAME).await.status(),
        StatusCode::NO_CONTENT
    );
    let first = rows(&s.app, s.tp.project_id)
        .await
        .pop()
        .expect("first row");

    // 別プロジェクトが同じリポジトリを連携している（その hook は消さない）
    let other = s.app.insert_tenant_project(s.owner.id).await;
    let mut other_row: forge_integrations::ActiveModel = crate::common::insert_forgejo_integration(
        &s.app.state.db,
        other.project_id,
        &s.mock.url,
        OWNER,
        NAME,
        REPO_ID,
        s.owner.id,
    )
    .await
    .into();
    other_row.webhook_id = Set(Some(5002));
    other_row
        .update(&s.app.state.db)
        .await
        .expect("other hook id");

    let old = chrono::Utc::now() - chrono::Duration::minutes(11);
    let recent = chrono::Utc::now() - chrono::Duration::minutes(5);
    let hook = |id: i64, url: &str, at: chrono::DateTime<chrono::Utc>| json!({ "id": id, "config": { "url": url }, "created_at": at });
    // 優先度を上げて、空の一覧より先に当てる
    Mock::given(method("GET"))
        .and(path(s.mock.api(&format!("/repos/{OWNER}/{NAME}/hooks"))))
        .and(header("authorization", user_auth().as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            hook(HOOK_ID, FORGEJO_WEBHOOK_URL, old), // 今の連携の hook（繋ぎ直しで別に消す）
            hook(5001, FORGEJO_WEBHOOK_URL, old),    // 残骸 → 消す
            hook(5002, FORGEJO_WEBHOOK_URL, old),    // 別プロジェクトの連携中
            hook(5003, FORGEJO_WEBHOOK_URL, recent), // 10 分以内
            hook(5004, "https://other.example/hook", old), // 別の URL
        ])))
        .with_priority(1)
        .mount(&s.mock.server)
        .await;
    for id in [5001, 5002, 5003, 5004] {
        s.mock.mount_delete_hook(OWNER, NAME, id, 204).await;
    }
    // 繋ぎ直しで作る hook
    Mock::given(method("POST"))
        .and(path(s.mock.api(&format!("/repos/{OWNER}/{NAME}/hooks"))))
        .and(header("authorization", user_auth().as_str()))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 9002,
            "config": { "url": FORGEJO_WEBHOOK_URL },
            "created_at": chrono::Utc::now(),
        })))
        .with_priority(1)
        .mount(&s.mock.server)
        .await;

    let token = select_token(&s).await;
    let res = connect(&s, &token, OWNER, NAME).await;
    assert_eq!(
        res.status(),
        StatusCode::NO_CONTENT,
        "{}",
        error_of(res).await
    );
    let second = rows(&s.app, s.tp.project_id)
        .await
        .pop()
        .expect("second row");
    assert_ne!(second.id, first.id, "繋ぎ直すと世代（行の id）が変わる");
    assert_eq!(second.webhook_id, Some(9002));

    let deleted: Vec<i64> = s
        .mock
        .server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|r| r.method.as_str() == "DELETE")
        .filter_map(|r| r.url.path().rsplit('/').next()?.parse().ok())
        .collect();
    assert!(deleted.contains(&5001), "残骸を消す: {deleted:?}");
    assert!(
        deleted.contains(&HOOK_ID),
        "旧い世代の hook を消す: {deleted:?}"
    );
    for kept in [5002, 5003, 5004] {
        assert!(!deleted.contains(&kept), "{kept} は残す: {deleted:?}");
    }
}

#[tokio::test]
async fn disconnect_succeeds_whatever_the_hook_delete_answers() {
    for status in [500, 401, 403, 404] {
        let s = setup().await;
        crate::common::insert_forgejo_integration(
            &s.app.state.db,
            s.tp.project_id,
            &s.mock.url,
            OWNER,
            NAME,
            REPO_ID,
            s.owner.id,
        )
        .await;
        s.mock
            .mount_delete_hook(OWNER, NAME, REPO_ID + 1, status)
            .await;
        let res = s
            .app
            .delete_with_session(&format!("{}/integration", base(&s.tp)))
            .await;
        assert_eq!(res.status(), StatusCode::NO_CONTENT, "{status}");
        assert!(rows(&s.app, s.tp.project_id).await.is_empty(), "{status}");
        assert_eq!(
            s.mock
                .requests(
                    "DELETE",
                    &s.mock
                        .api(&format!("/repos/{OWNER}/{NAME}/hooks/{}", REPO_ID + 1)),
                )
                .await
                .len(),
            1,
            "{status}"
        );
    }
}

#[tokio::test]
async fn deleting_the_project_deletes_the_hook() {
    let s = setup().await;
    crate::common::insert_forgejo_integration(
        &s.app.state.db,
        s.tp.project_id,
        &s.mock.url,
        OWNER,
        NAME,
        REPO_ID,
        s.owner.id,
    )
    .await;
    s.mock
        .mount_delete_hook(OWNER, NAME, REPO_ID + 1, 500)
        .await;
    let res = s
        .app
        .delete_with_session(&format!(
            "/v1/tenants/{}/projects/{}",
            s.tp.tenant_id, s.tp.project_id
        ))
        .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        s.mock
            .requests(
                "DELETE",
                &s.mock
                    .api(&format!("/repos/{OWNER}/{NAME}/hooks/{}", REPO_ID + 1)),
            )
            .await
            .len(),
        1
    );

    // 対照: GitHub 連携のプロジェクトの削除では Forgejo へ要求が出ない
    let gh = s.app.insert_tenant_project(s.owner.id).await;
    insert_github_integration(
        &s.app.state.db,
        gh.project_id,
        unique_installation_id(),
        OWNER,
        NAME,
        s.owner.id,
    )
    .await;
    let before = s
        .mock
        .server
        .received_requests()
        .await
        .unwrap_or_default()
        .len();
    let res = s
        .app
        .delete_with_session(&format!(
            "/v1/tenants/{}/projects/{}",
            gh.tenant_id, gh.project_id
        ))
        .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        s.mock
            .server
            .received_requests()
            .await
            .unwrap_or_default()
            .len(),
        before
    );
}
