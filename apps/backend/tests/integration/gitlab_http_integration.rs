//! GitLab 連携の API（TASK-211、docs/dev/design/gitlab-integration.md）。
//!
//! 認可 → callback → `#gitlab_select` → プロジェクト一覧 → 接続（Webhook の登録）→ 取得 → 解除と、
//! その拒否系・繋ぎ直し・別ホストとの競合・秘密を出さないことを、サブパス（`/gitlab`）に置いた
//! 偽の GitLab（wiremock）で確かめる。本物の GitLab には通信しない。

use crate::common::gitlab::{
    GITLAB_BOT_TOKEN, GITLAB_CLIENT_ID, GITLAB_CLIENT_SECRET, GITLAB_USER_TOKEN,
    GITLAB_WEBHOOK_BASE_URL, GitlabMock, header_of, user_auth,
};
use crate::common::{TEST_OAUTH_ENCRYPTION_KEY, TestApp, TestTenantProject, TestUser};
use crate::common::{insert_forgejo_integration, insert_github_integration};
use crate::forge_commit_links_integration::unique_installation_id;
use entity::forge_integrations;
use entity::scopes::Scope;
use entity::tenant_members::{self, TenantRole};
use reqwest::StatusCode;
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{Value, json};
use service::gitlab::client::AccessLevel;
use url::Url;
use uuid::Uuid;

const PROJECT_ID: i64 = 4242;
const HOOK_ID: i64 = 9001;
const PATH: &str = "group/sub/app";

fn base(tp: &TestTenantProject) -> String {
    format!(
        "/v1/tenants/{}/projects/{}/gitlab",
        tp.tenant_id, tp.project_id
    )
}

struct Setup {
    app: TestApp,
    mock: GitlabMock,
    owner: TestUser,
    tp: TestTenantProject,
}

/// GitLab を許可して起こし、プロジェクトの持ち主でログインする。
async fn setup() -> Setup {
    let mock = GitlabMock::start().await;
    mock.mount_token_exchange().await;
    let mut app = TestApp::new_with_gitlab(&mock.url).await;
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
    select_token_for(s, &s.tp).await
}

async fn select_token_for(s: &Setup, tp: &TestTenantProject) -> String {
    let state = authorize_state(s, tp).await;
    let location = callback_location(s, &format!("state={state}&code=the-code")).await;
    let (_, token) = location
        .split_once("#gitlab_select=")
        .unwrap_or_else(|| panic!("選択トークンはフラグメントで渡す: {location}"));
    assert!(!location.contains(GITLAB_USER_TOKEN));
    token.to_string()
}

/// 認可を始めて、認可画面へ渡した state を返す。
async fn authorize_state(s: &Setup, tp: &TestTenantProject) -> String {
    let res = s
        .app
        .get(&format!(
            "{}/authorize?instance_url={}",
            base(tp),
            urlencoding::encode(&s.mock.url)
        ))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = res.json().await.expect("authorize json");
    let url = Url::parse(body["url"].as_str().expect("authorize url")).expect("parse url");
    assert_eq!(
        url.as_str().split('?').next(),
        Some(format!("{}/oauth/authorize", s.mock.url).as_str()),
        "サブパスを保ったインスタンスの認可画面へ送る"
    );
    let query = |key: &str| {
        url.query_pairs()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.to_string())
    };
    assert_eq!(query("client_id").as_deref(), Some(GITLAB_CLIENT_ID));
    // 連携の OAuth は scope `api`（ログインの `read_user` とは別）
    assert_eq!(query("scope").as_deref(), Some("api"));
    assert_eq!(query("code_challenge_method").as_deref(), Some("S256"));
    assert!(query("code_challenge").is_some());
    assert!(
        query("redirect_uri")
            .expect("redirect_uri")
            .ends_with("/v1/gitlab/callback")
    );
    query("state").expect("state")
}

/// callback を叩き、戻り先の URL を返す。
async fn callback_location(s: &Setup, query: &str) -> String {
    let callback = s.app.get(&format!("/v1/gitlab/callback?{query}")).await;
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
    let state = authorize_state(&s, &s.tp).await;
    let location = callback_location(&s, &format!("state={state}")).await;
    assert!(
        location.ends_with("&gitlab_error=authorization_denied"),
        "{location}"
    );
    // 対照: 新しい state と code なら選択トークンを返す
    assert!(!select_token(&s).await.is_empty());
}

#[tokio::test]
async fn concurrent_takes_of_one_select_token_let_only_one_through() {
    use service::gitlab::install_state::{restore_select_token, take_select_token};

    let s = setup().await;
    let token = select_token(&s).await;
    let redis = &s.app.state.redis_client;
    let (a, b, c, d) = tokio::join!(
        take_select_token(redis, &token),
        take_select_token(redis, &token),
        take_select_token(redis, &token),
        take_select_token(redis, &token),
    );
    let mut taken: Vec<_> = [a, b, c, d]
        .into_iter()
        .filter_map(|r| r.expect("take"))
        .collect();
    assert_eq!(taken.len(), 1, "権利を取れるのは 1 本だけ");
    let (payload, expires_at) = taken.remove(0);
    assert_eq!(payload.project_id, s.tp.project_id);
    let ttl = expires_at - chrono::Utc::now().timestamp_millis();
    assert!(
        (500_000..=600_000).contains(&ttl),
        "失効時刻は Unix ミリ秒で返す: {expires_at}"
    );

    // 時間を置いて戻しても、失効時刻は元のまま
    let key = format!("gitlab_select:{token}");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    restore_select_token(redis, &token, &payload, expires_at)
        .await
        .expect("restore");
    let mut conn = redis.conn.acquire().await.unwrap();
    let restored: i64 = redis::cmd("PEXPIRETIME")
        .arg(&key)
        .query_async(&mut conn)
        .await
        .unwrap();
    assert_eq!(restored, expires_at);

    // 確定の処理中に失効時刻を過ぎたら、戻してもキーは残らない
    let _: () = redis::cmd("PEXPIRE")
        .arg(&key)
        .arg(300)
        .query_async(&mut conn)
        .await
        .unwrap();
    let (payload, expires_at) = take_select_token(redis, &token)
        .await
        .expect("take")
        .expect("期限の前なら取れる");
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    restore_select_token(redis, &token, &payload, expires_at)
        .await
        .expect("restore");
    let exists: bool = redis::cmd("EXISTS")
        .arg(&key)
        .query_async(&mut conn)
        .await
        .unwrap();
    assert!(!exists, "元の期限を過ぎたトークンは戻さない");
}

async fn list_projects(s: &Setup, token: &str) -> reqwest::Response {
    s.app
        .client()
        .get(format!("{}{}/projects", s.app.base_url(), base(&s.tp)))
        .header("X-Gitlab-Select-Token", token)
        .send()
        .await
        .expect("list projects")
}

async fn connect(s: &Setup, token: &str, project_id: i64) -> reqwest::Response {
    s.app
        .post_json_with_session(
            &format!("{}/connect", base(&s.tp)),
            json!({ "select_token": token, "project_id": project_id }),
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

/// 接続に要る口（版・利用者 Maintainer・bot Developer・hook の作成と削除）を張る。
async fn mount_connectable(mock: &GitlabMock, id: i64, path: &str, hook: i64) {
    mock.mount_metadata("19.1.0").await;
    mock.mount_user_project(id, path, 40).await;
    mock.mount_bot_project(id, path, 30).await;
    mock.mount_create_hook(id, hook, true).await;
    mock.mount_delete_hook(id, hook, 204).await;
}

fn hooks_path(mock: &GitlabMock, id: i64) -> String {
    mock.api(&format!("/projects/{id}/hooks"))
}

#[tokio::test]
async fn connect_flow_registers_a_signed_hook_and_disconnect_deletes_it() {
    let s = setup().await;
    s.mock.mount_member_projects(130).await;
    mount_connectable(&s.mock, PROJECT_ID, PATH, HOOK_ID).await;

    let token = select_token(&s).await;

    // トークンの交換は連携用の app の資格情報で、PKCE の verifier を付ける
    let exchanged = s.mock.requests("POST", "/gitlab/oauth/token").await;
    assert_eq!(exchanged.len(), 1);
    let form = String::from_utf8_lossy(&exchanged[0].body).to_string();
    assert!(
        form.contains(&format!("client_id={GITLAB_CLIENT_ID}")),
        "{form}"
    );
    assert!(form.contains("code_verifier="));
    assert!(form.contains("grant_type=authorization_code"));

    // 一覧: 2 ページ目まで読み、入れ子の group も `owner = group/sub` で並ぶ
    let res = list_projects(&s, &token).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = res.json().await.expect("projects json");
    let projects = body["projects"].as_array().expect("projects");
    assert_eq!(projects.len(), 130);
    let nested = projects
        .iter()
        .find(|p| p["id"] == 130)
        .expect("project 130");
    assert_eq!(nested["owner"], "team/sub");
    assert_eq!(nested["name"], "repo-130");
    assert_eq!(
        s.mock.requests("GET", &s.mock.api("/projects")).await.len(),
        2
    );

    let res = connect(&s, &token, PROJECT_ID).await;
    assert_eq!(
        res.status(),
        StatusCode::NO_CONTENT,
        "{}",
        error_of(res).await
    );

    // 版は bot の token で引く
    let metadata = s.mock.requests("GET", &s.mock.api("/metadata")).await;
    assert_eq!(metadata.len(), 1);
    assert_eq!(header_of(&metadata[0], "private-token"), GITLAB_BOT_TOKEN);

    // 連携の行: owner は名前空間の全体、host_url はサブパスのまま
    let row = rows(&s.app, s.tp.project_id).await.pop().expect("row");
    assert_eq!(row.host, "gitlab");
    assert_eq!(row.host_url, s.mock.url);
    let repository = crate::common::forge_repository(&s.app.state.db, row.repository_id).await;
    assert_eq!(repository.owner, "group/sub");
    assert_eq!(repository.name, "app");
    assert_eq!(row.repo_id, Some(PROJECT_ID));
    assert_eq!(row.webhook_id, Some(HOOK_ID));
    assert!(row.installation_id.is_none());
    assert!(row.access_token_enc.is_none());

    // hook の登録: 利用者のトークンで、連携ごとの URL・署名の token・event を送る
    let created = s
        .mock
        .requests("POST", &hooks_path(&s.mock, PROJECT_ID))
        .await;
    assert_eq!(created.len(), 1);
    assert_eq!(header_of(&created[0], "authorization"), user_auth());
    let hook: Value = created[0].body_json().expect("hook body");
    assert_eq!(
        hook["url"],
        format!("{GITLAB_WEBHOOK_BASE_URL}/{}", row.id).as_str()
    );
    assert_eq!(hook["enable_ssl_verification"], true);
    for on in [
        "push_events",
        "merge_requests_events",
        "note_events",
        "issues_events",
    ] {
        assert_eq!(hook[on], true, "{on}");
    }
    for off in [
        "confidential_issues_events",
        "confidential_note_events",
        "tag_push_events",
        "job_events",
        "pipeline_events",
        "wiki_page_events",
        "deployment_events",
        "releases_events",
    ] {
        assert_eq!(hook[off], false, "{off}");
    }
    // 旧い `token`（X-Gitlab-Token）は渡さない
    assert!(hook.get("token").is_none(), "{hook}");
    let signing = hook["signing_token"].as_str().expect("signing_token");
    assert!(signing.starts_with("whsec_"));
    // 保存するのは暗号文で、復号すると登録した token と一致する
    let stored = row.webhook_secret_enc.clone().expect("secret");
    assert_ne!(stored, signing);
    assert_eq!(
        auth_core::crypto::decrypt_token(TEST_OAUTH_ENCRYPTION_KEY, &stored).expect("decrypt"),
        signing
    );

    let res = s.app.get(&format!("{}/integration", base(&s.tp))).await;
    assert_eq!(res.status(), StatusCode::OK);
    let text = res.text().await.expect("integration body");
    // 応答に秘密を載せない
    for secret in [
        signing,
        GITLAB_USER_TOKEN,
        GITLAB_BOT_TOKEN,
        GITLAB_CLIENT_SECRET,
    ] {
        assert!(!text.contains(secret), "秘密が応答に出た: {secret}");
    }
    let body: Value = serde_json::from_str(&text).expect("integration json");
    assert_eq!(body["connected"], true);
    assert_eq!(body["host_url"], s.mock.url.as_str());
    assert_eq!(body["repo_owner"], "group/sub");
    assert_eq!(body["repo_name"], "app");
    assert_eq!(body["can_manage"], true);
    assert_eq!(body["instances"], json!([s.mock.url]));

    // 確定に使ったトークンはもう使えない
    assert_eq!(
        list_projects(&s, &token).await.status(),
        StatusCode::BAD_REQUEST
    );

    let res = s
        .app
        .delete_with_session(&format!("{}/integration", base(&s.tp)))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = res.json().await.expect("disconnect json");
    assert_eq!(body["webhook_removed"], true);
    assert!(rows(&s.app, s.tp.project_id).await.is_empty());
    let deleted = s
        .mock
        .requests(
            "DELETE",
            &s.mock
                .api(&format!("/projects/{PROJECT_ID}/hooks/{HOOK_ID}")),
        )
        .await;
    assert_eq!(deleted.len(), 1);
    // 解除では利用者のトークンを持たないので bot で消す
    assert_eq!(header_of(&deleted[0], "private-token"), GITLAB_BOT_TOKEN);
}

#[tokio::test]
async fn owner_and_name_follow_the_api_spelling_not_the_request() {
    let s = setup().await;
    // GitLab が返す表記（大文字を含む）を行へ入れる
    mount_connectable(&s.mock, PROJECT_ID, "Group/Sub/App", HOOK_ID).await;
    let token = select_token(&s).await;
    assert_eq!(
        connect(&s, &token, PROJECT_ID).await.status(),
        StatusCode::NO_CONTENT
    );
    let row = rows(&s.app, s.tp.project_id).await.pop().expect("row");
    let repository = crate::common::forge_repository(&s.app.state.db, row.repository_id).await;
    assert_eq!(repository.owner, "Group/Sub");
    assert_eq!(repository.name, "App");
}

#[tokio::test]
async fn an_instance_outside_the_allowlist_gets_no_traffic() {
    let s = setup().await;
    let before = s.mock.request_count().await;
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
    // scheme が違う URL は、host と port が同じでも別物として断る
    let http_form = s.mock.url.replacen("http://", "https://", 1);
    let res = s
        .app
        .get(&format!(
            "{}/authorize?instance_url={}",
            base(&s.tp),
            urlencoding::encode(&http_form)
        ))
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(s.mock.request_count().await, before, "外へ要求を出さない");
}

#[tokio::test]
async fn a_gitlab_older_than_19_1_is_refused_before_any_hook_is_made() {
    let s = setup().await;
    s.mock.mount_metadata("19.0.9").await;
    s.mock.mount_user_project(PROJECT_ID, PATH, 40).await;
    s.mock.mount_bot_project(PROJECT_ID, PATH, 30).await;
    s.mock.mount_create_hook(PROJECT_ID, HOOK_ID, true).await;
    let token = select_token(&s).await;

    let res = connect(&s, &token, PROJECT_ID).await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert!(error_of(res).await.contains("gitlab-version-unsupported"));
    assert!(
        s.mock
            .requests("POST", &hooks_path(&s.mock, PROJECT_ID))
            .await
            .is_empty()
    );
    assert!(rows(&s.app, s.tp.project_id).await.is_empty());

    // 下限ちょうどの版は通る（同じトークンでやり直せる）
    s.mock.reset().await;
    s.mock.mount_token_exchange().await;
    mount_connectable(&s.mock, PROJECT_ID, PATH, HOOK_ID).await;
    assert_eq!(
        connect(&s, &token, PROJECT_ID).await.status(),
        StatusCode::NO_CONTENT
    );
}

#[tokio::test]
async fn rejections_leave_the_select_token_usable_and_make_no_hook() {
    let s = setup().await;
    s.mock.mount_metadata("19.6.2-ee").await;
    s.mock.mount_member_projects(1).await;
    // 利用者が Developer のプロジェクト
    s.mock.mount_user_project(1, "g/dev-only", 30).await;
    // bot が Reporter（20）のプロジェクト
    s.mock.mount_user_project(2, "g/no-bot-write", 40).await;
    s.mock.mount_bot_project(2, "g/no-bot-write", 20).await;
    // bot が見えない（404）プロジェクト
    s.mock.mount_user_project(3, "g/no-bot", 40).await;
    // 入れ子でない（名前空間の無い）パス
    s.mock.mount_user_project(4, "solo", 40).await;
    s.mock.mount_bot_project(4, "solo", 30).await;
    for id in 1..=4 {
        s.mock.mount_create_hook(id, HOOK_ID, true).await;
    }

    let token = select_token(&s).await;

    let res = connect(&s, &token, 1).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert!(
        error_of(res)
            .await
            .contains("gitlab-project-maintainer-required")
    );
    for id in [2, 3] {
        let res = connect(&s, &token, id).await;
        assert_eq!(res.status(), StatusCode::CONFLICT, "project {id}");
        assert!(error_of(res).await.contains("gitlab-bot-access-missing"));
    }
    let res = connect(&s, &token, 4).await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert!(
        error_of(res)
            .await
            .contains("gitlab-project-path-unsupported")
    );
    for id in 1..=4 {
        assert!(
            s.mock
                .requests("POST", &hooks_path(&s.mock, id))
                .await
                .is_empty(),
            "project {id}: hook は作らない"
        );
    }
    assert!(rows(&s.app, s.tp.project_id).await.is_empty());
    // 同じトークンでやり直せる
    assert_eq!(list_projects(&s, &token).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_hook_without_the_signing_token_mark_is_deleted_and_refused() {
    let s = setup().await;
    s.mock.mount_metadata("19.1.0").await;
    s.mock.mount_user_project(PROJECT_ID, PATH, 40).await;
    s.mock.mount_bot_project(PROJECT_ID, PATH, 30).await;
    s.mock.mount_create_hook(PROJECT_ID, HOOK_ID, false).await;
    s.mock.mount_delete_hook(PROJECT_ID, HOOK_ID, 204).await;
    let token = select_token(&s).await;

    let res = connect(&s, &token, PROJECT_ID).await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert!(
        error_of(res)
            .await
            .contains("gitlab-signing-token-unsupported")
    );
    assert!(rows(&s.app, s.tp.project_id).await.is_empty());
    assert_eq!(
        s.mock
            .requests(
                "DELETE",
                &s.mock
                    .api(&format!("/projects/{PROJECT_ID}/hooks/{HOOK_ID}"))
            )
            .await
            .len(),
        1,
        "作ってしまった hook は消す"
    );
    // トークンは戻る（一覧が開ける）
    s.mock.mount_member_projects(1).await;
    assert_eq!(list_projects(&s, &token).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn gitlab_errors_become_fixed_messages_and_never_echo_secrets() {
    let s = setup().await;
    s.mock.mount_metadata("19.1.0").await;
    s.mock.mount_user_project(PROJECT_ID, PATH, 40).await;
    s.mock.mount_bot_project(PROJECT_ID, PATH, 30).await;
    // GitLab の誤りの文が、渡した秘密（token）をそのまま含む想定
    s.mock
        .mount_create_hook_error(
            PROJECT_ID,
            422,
            &format!("Invalid url: {GITLAB_USER_TOKEN} whsec_leak {GITLAB_BOT_TOKEN}"),
        )
        .await;
    let token = select_token(&s).await;

    // 422: private の address への配信を断られた等
    let res = connect(&s, &token, PROJECT_ID).await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    let text = error_of(res).await;
    assert!(text.contains("gitlab-webhook-rejected"));
    for secret in [GITLAB_USER_TOKEN, "whsec_", GITLAB_BOT_TOKEN] {
        assert!(!text.contains(secret), "誤りの応答に秘密が出た: {secret}");
    }
    assert!(rows(&s.app, s.tp.project_id).await.is_empty());

    // 500: 内部の誤りにも、GitLab の応答の中身を出さない
    s.mock.reset().await;
    s.mock.mount_metadata("19.1.0").await;
    s.mock.mount_user_project(PROJECT_ID, PATH, 40).await;
    s.mock.mount_bot_project(PROJECT_ID, PATH, 30).await;
    s.mock
        .mount_create_hook_error(
            PROJECT_ID,
            500,
            &format!("boom {GITLAB_USER_TOKEN} {GITLAB_BOT_TOKEN}"),
        )
        .await;
    let res = connect(&s, &token, PROJECT_ID).await;
    assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let text = error_of(res).await;
    for secret in [GITLAB_USER_TOKEN, GITLAB_BOT_TOKEN] {
        assert!(
            !text.contains(secret),
            "内部の誤りの応答に秘密が出た: {secret}"
        );
    }
}

#[tokio::test]
async fn another_host_blocks_connect_and_keeps_its_row() {
    let s = setup().await;
    mount_connectable(&s.mock, PROJECT_ID, PATH, HOOK_ID).await;
    let token = select_token(&s).await;

    // GitHub と連携中
    insert_github_integration(
        &s.app.state.db,
        s.tp.project_id,
        unique_installation_id(),
        "o",
        "n",
        s.owner.id,
    )
    .await;
    let res = connect(&s, &token, PROJECT_ID).await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert!(
        error_of(res)
            .await
            .contains("integration-already-connected")
    );
    assert!(
        s.mock
            .requests("POST", &hooks_path(&s.mock, PROJECT_ID))
            .await
            .is_empty(),
        "hook を作る前に断る"
    );
    // GitLab の解除は 404 で、GitHub の行は残る。取得は未連携と答える
    let res = s
        .app
        .delete_with_session(&format!("{}/integration", base(&s.tp)))
        .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let left = rows(&s.app, s.tp.project_id).await;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].host, "github");
    let body: Value = s
        .app
        .get(&format!("{}/integration", base(&s.tp)))
        .await
        .json()
        .await
        .expect("integration json");
    assert_eq!(body["connected"], false);

    // Forgejo と連携中のプロジェクトへも繋がない
    let other = s.app.insert_tenant_project(s.owner.id).await;
    let other_token = select_token_for(&s, &other).await;
    insert_forgejo_integration(
        &s.app.state.db,
        other.project_id,
        "https://code.example.com",
        "o",
        "n",
        1,
        s.owner.id,
    )
    .await;
    let res = s
        .app
        .post_json_with_session(
            &format!("{}/connect", base(&other)),
            json!({ "select_token": other_token, "project_id": PROJECT_ID }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert!(
        error_of(res)
            .await
            .contains("integration-already-connected")
    );
    assert!(
        s.mock
            .requests("POST", &hooks_path(&s.mock, PROJECT_ID))
            .await
            .is_empty()
    );
    let left = rows(&s.app, other.project_id).await;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].host, "forgejo");
}

#[tokio::test]
async fn reconnect_replaces_the_row_and_removes_the_old_hook() {
    let s = setup().await;
    mount_connectable(&s.mock, PROJECT_ID, PATH, HOOK_ID).await;
    let token = select_token(&s).await;
    assert_eq!(
        connect(&s, &token, PROJECT_ID).await.status(),
        StatusCode::NO_CONTENT
    );
    let first = rows(&s.app, s.tp.project_id).await.pop().expect("row");

    // 別のプロジェクトへ繋ぎ直す
    mount_connectable(&s.mock, 777, "group/other", 9777).await;
    let token = select_token(&s).await;
    assert_eq!(
        connect(&s, &token, 777).await.status(),
        StatusCode::NO_CONTENT
    );
    let second = rows(&s.app, s.tp.project_id).await;
    assert_eq!(second.len(), 1);
    assert_ne!(second[0].id, first.id, "世代（行の id）が変わる");
    assert_eq!(second[0].repo_id, Some(777));
    let repository =
        crate::common::forge_repository(&s.app.state.db, second[0].repository_id).await;
    assert_eq!(repository.name, "other");
    // 旧い hook は bot で消える
    let deleted = s
        .mock
        .requests(
            "DELETE",
            &s.mock
                .api(&format!("/projects/{PROJECT_ID}/hooks/{HOOK_ID}")),
        )
        .await;
    assert_eq!(deleted.len(), 1);
    assert_eq!(header_of(&deleted[0], "private-token"), GITLAB_BOT_TOKEN);
}

#[tokio::test]
async fn disconnect_succeeds_whatever_the_hook_delete_answers() {
    // 404 は、bot がプロジェクトを Maintainer 以上で読めたときだけ消せたと同じ（Developer の bot では言えない）
    for (status, bot_level, removed) in [
        (204u16, None, true),
        (404, Some(AccessLevel::MAINTAINER), true),
        (404, Some(AccessLevel::DEVELOPER), false),
        (404, None, false),
        (500, None, false),
        (401, None, false),
    ] {
        let s = setup().await;
        if let Some(level) = bot_level {
            s.mock
                .mount_bot_project(PROJECT_ID, "group/sub/app", level)
                .await;
        }
        let row = crate::common::insert_gitlab_integration(
            &s.app.state.db,
            s.tp.project_id,
            &s.mock.url,
            "group/sub",
            "app",
            PROJECT_ID,
            s.owner.id,
        )
        .await;
        s.mock
            .mount_delete_hook(PROJECT_ID, PROJECT_ID + 1, status)
            .await;
        let res = s
            .app
            .delete_with_session(&format!("{}/integration", base(&s.tp)))
            .await;
        assert_eq!(res.status(), StatusCode::OK, "status {status}");
        let body: Value = res.json().await.expect("json");
        assert_eq!(body["webhook_removed"], removed, "status {status}");
        assert!(
            rows(&s.app, s.tp.project_id)
                .await
                .iter()
                .all(|r| r.id != row.id),
            "status {status}: 連携の行は消える"
        );
    }
}

#[tokio::test]
async fn only_session_project_admins_can_manage() {
    let mut s = setup().await;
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
    let body: Value = res.json().await.expect("integration json");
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
async fn a_select_token_is_bound_to_its_user() {
    let mut s = setup().await;
    s.mock.mount_member_projects(1).await;
    let token = select_token(&s).await;

    // 同じプロジェクトの別の管理者が、人の選択トークンを使っても通らない
    let other = s.app.insert_user(false, false).await;
    tenant_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        tenant_id: Set(s.tp.tenant_id),
        user_id: Set(other.id),
        role: Set(TenantRole::Admin),
        department: Set(None),
        position: Set(None),
        team: Set(None),
    }
    .insert(&s.app.state.db)
    .await
    .expect("insert admin");
    s.app.reset_session_client();
    s.app
        .login_session_no_content(&other.email, &other.password)
        .await;
    assert_eq!(
        list_projects(&s, &token).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        connect(&s, &token, PROJECT_ID).await.status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn gitlab_routes_are_404_but_disconnect_works_when_gitlab_is_not_configured() {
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
    assert_eq!(
        app.get(&format!(
            "{}/authorize?instance_url={}",
            base(&tp),
            urlencoding::encode("https://gitlab.example.com")
        ))
        .await
        .status(),
        StatusCode::NOT_FOUND
    );

    // 設定を外す前に繋いだ連携は、解除できる（hook の削除だけを省く）
    crate::common::insert_gitlab_integration(
        &app.state.db,
        tp.project_id,
        "https://gitlab.example.com",
        "group/sub",
        "app",
        PROJECT_ID,
        owner.id,
    )
    .await;
    let res = app
        .delete_with_session(&format!("{}/integration", base(&tp)))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = res.json().await.expect("json");
    assert_eq!(body["webhook_removed"], false);
    assert!(rows(&app, tp.project_id).await.is_empty());
}

#[tokio::test]
async fn deleting_the_project_deletes_the_hook() {
    let s = setup().await;
    crate::common::insert_gitlab_integration(
        &s.app.state.db,
        s.tp.project_id,
        &s.mock.url,
        "group/sub",
        "app",
        PROJECT_ID,
        s.owner.id,
    )
    .await;
    // 削除が 500 でも、プロジェクトの削除は通る
    s.mock
        .mount_delete_hook(PROJECT_ID, PROJECT_ID + 1, 500)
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
                    .api(&format!("/projects/{PROJECT_ID}/hooks/{}", PROJECT_ID + 1)),
            )
            .await
            .len(),
        1
    );

    // 対照: GitHub 連携のプロジェクトの削除では GitLab へ要求が出ない
    let gh = s.app.insert_tenant_project(s.owner.id).await;
    insert_github_integration(
        &s.app.state.db,
        gh.project_id,
        unique_installation_id(),
        "o",
        "n",
        s.owner.id,
    )
    .await;
    let before = s.mock.request_count().await;
    let res = s
        .app
        .delete_with_session(&format!(
            "/v1/tenants/{}/projects/{}",
            gh.tenant_id, gh.project_id
        ))
        .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert_eq!(s.mock.request_count().await, before);
}
