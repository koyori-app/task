//! Forgejo の OAuth（サインイン・連携・再認証・解除）と、self-hosted の instance としての扱い
//! （許可の一覧・`bootstrap_admin`・パスワード再設定での切り離し）。TASK-667。

use crate::common::forgejo::ForgejoMock;
use crate::common::{TEST_OAUTH_ENCRYPTION_KEY, TestApp, is_redirect};
use auth_core::crypto::decrypt_token;
use entity::{oauth_connections, users};
use reqwest::StatusCode;
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};
use url::Url;
use uuid::Uuid;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

fn unique_forgejo_id() -> i64 {
    (Uuid::new_v4().as_u128() % 1_000_000_000) as i64 + 1
}

async fn setup() -> (TestApp, ForgejoMock) {
    let mock = ForgejoMock::start().await;
    let app = TestApp::new_with_forgejo(&mock.url).await;
    (app, mock)
}

/// 開始から callback まで進める（mock の認可画面は飛ばし、`redirect_uri` へ直に戻る）。
async fn run_oauth(app: &TestApp, instance_url: &str, extra: &str) -> reqwest::Response {
    let start = app
        .get(&format!(
            "/v1/auth/oauth/forgejo?instance_url={}{extra}",
            urlencoding::encode(instance_url)
        ))
        .await;
    assert!(is_redirect(start.status()), "start: {}", start.status());
    let authorize = Url::parse(
        start
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .expect("authorize location"),
    )
    .expect("authorize url");
    assert_eq!(
        authorize.as_str().split('?').next(),
        Some(format!("{instance_url}/login/oauth/authorize").as_str())
    );
    let param = |name: &str| {
        authorize
            .query_pairs()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.to_string())
            .unwrap_or_else(|| panic!("{name} query param"))
    };
    let mut callback = Url::parse(&param("redirect_uri")).expect("redirect_uri");
    callback
        .query_pairs_mut()
        .append_pair("code", "the-code")
        .append_pair("state", &param("state"));
    app.client()
        .get(callback.as_str())
        .send()
        .await
        .expect("callback")
}

fn location(res: &reqwest::Response) -> String {
    res.headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

async fn connection(app: &TestApp, user_id: Uuid) -> oauth_connections::Model {
    oauth_connections::Entity::find()
        .filter(oauth_connections::Column::UserId.eq(user_id))
        .filter(oauth_connections::Column::Provider.eq("forgejo"))
        .one(&app.state.db)
        .await
        .expect("query connection")
        .expect("forgejo connection")
}

/// 保存したトークン（アクセス・リフレッシュ）を復号する。列に平文が無いことも確かめる。
fn tokens(row: &oauth_connections::Model) -> (String, String) {
    let decrypt = |enc: &Option<String>, what: &str| {
        let enc = enc.as_deref().unwrap_or_else(|| panic!("{what} is stored"));
        let plain = decrypt_token(TEST_OAUTH_ENCRYPTION_KEY, enc).expect("decrypt");
        assert_ne!(enc, plain, "{what} は暗号化して持つ");
        plain
    };
    (
        decrypt(&row.access_token_enc, "access token"),
        decrypt(&row.refresh_token_enc, "refresh token"),
    )
}

async fn me_id(app: &TestApp) -> Uuid {
    let me: serde_json::Value = app.get_me().await.json().await.expect("me json");
    me["id"].as_str().expect("id").parse().expect("uuid")
}

#[tokio::test]
async fn sign_in_creates_an_unverified_user_and_reauth_stores_the_new_tokens() {
    let (mut app, mock) = setup().await;
    let forgejo_id = unique_forgejo_id();
    let login = format!("fj{forgejo_id}");
    mock.mount_oauth(forgejo_id, &login, "access-1", "refresh-1")
        .await;

    let callback = run_oauth(&app, &mock.url, "").await;
    assert!(is_redirect(callback.status()));
    assert!(
        !location(&callback).contains("oauth_error"),
        "{}",
        location(&callback)
    );
    let user_id = me_id(&app).await;
    let user = users::Entity::find_by_id(user_id)
        .one(&app.state.db)
        .await
        .expect("query user")
        .expect("user");
    assert!(
        !user.email_verified,
        "外の instance の email は確かめたことにしない"
    );
    let row = connection(&app, user_id).await;
    assert_eq!(row.instance_url.as_deref(), Some(mock.url.as_str()));
    assert_eq!(row.provider_login.as_deref(), Some(login.as_str()));
    assert_eq!(tokens(&row), ("access-1".into(), "refresh-1".into()));

    // 再認証: 新しいトークンに入れ替わる
    mock.reset().await;
    mock.mount_oauth(forgejo_id, &login, "access-2", "refresh-2")
        .await;
    let callback = run_oauth(&app, &mock.url, "&reauth=true&redirect_after=/settings").await;
    assert!(is_redirect(callback.status()));
    assert!(
        !location(&callback).contains("oauth_error"),
        "{}",
        location(&callback)
    );
    assert_eq!(
        tokens(&connection(&app, user_id).await),
        ("access-2".into(), "refresh-2".into())
    );

    // 別の Forgejo アカウントでの再認証は断り、保存したトークンは触らない
    mock.reset().await;
    mock.mount_oauth(unique_forgejo_id(), "someone-else", "access-3", "refresh-3")
        .await;
    let callback = run_oauth(&app, &mock.url, "&reauth=true&redirect_after=/settings").await;
    assert!(
        location(&callback).contains("oauth_error"),
        "{}",
        location(&callback)
    );
    assert_eq!(
        tokens(&connection(&app, user_id).await),
        ("access-2".into(), "refresh-2".into())
    );

    app.reset_session_client();
    app.cleanup_user(user_id).await;
}

#[tokio::test]
async fn link_then_disconnect() {
    let (mut app, mock) = setup().await;
    let user = app.insert_user(false, false).await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let forgejo_id = unique_forgejo_id();
    mock.mount_oauth(
        forgejo_id,
        &format!("fj{forgejo_id}"),
        "access-l",
        "refresh-l",
    )
    .await;

    let callback = run_oauth(&app, &mock.url, "&redirect_after=/settings").await;
    assert!(is_redirect(callback.status()));
    assert!(
        !location(&callback).contains("oauth_error"),
        "{}",
        location(&callback)
    );
    assert_eq!(
        tokens(&connection(&app, user.id).await),
        ("access-l".into(), "refresh-l".into())
    );

    // self-hosted なので解除には instance_url が要る
    let res = app
        .delete_with_session("/v1/auth/oauth/connections/forgejo")
        .await;
    assert!(res.status().is_client_error(), "{}", res.status());
    let res = app
        .delete_with_session(&format!(
            "/v1/auth/oauth/connections/forgejo?instance_url={}",
            urlencoding::encode(&mock.url)
        ))
        .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert_eq!(app.count_connections_for_user(user.id).await, 0);
    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn an_instance_outside_the_allowlist_is_never_contacted() {
    let (app, _mock) = setup().await;
    let unlisted = ForgejoMock::start().await;
    let res = app
        .get(&format!(
            "/v1/auth/oauth/forgejo?instance_url={}",
            urlencoding::encode(&unlisted.url)
        ))
        .await;
    assert!(!is_redirect(res.status()), "{}", res.status());
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert!(
        res.text()
            .await
            .unwrap_or_default()
            .contains("oauth-instance-not-allowed")
    );
    assert!(
        unlisted
            .server
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty()
    );
}

#[tokio::test]
async fn a_redirect_from_the_allowed_instance_is_not_followed() {
    let (app, mock) = setup().await;
    let elsewhere = ForgejoMock::start().await;
    Mock::given(method("POST"))
        .and(path("/git/login/oauth/access_token"))
        .respond_with(ResponseTemplate::new(307).insert_header(
            "location",
            format!("{}/login/oauth/access_token", elsewhere.url),
        ))
        .mount(&mock.server)
        .await;
    let callback = run_oauth(&app, &mock.url, "").await;
    assert_eq!(callback.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(
        elsewhere
            .server
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty(),
        "転送先へ client secret を送らない"
    );
}

async fn insert_connection(app: &TestApp, user_id: Uuid, instance_url: &str) {
    let now = chrono::Utc::now();
    oauth_connections::ActiveModel {
        id: Set(Uuid::new_v4()),
        user_id: Set(user_id),
        provider: Set("forgejo".into()),
        provider_user_id: Set(Uuid::new_v4().to_string()),
        provider_email: Set(None),
        instance_url: Set(Some(instance_url.into())),
        access_token_enc: Set(None),
        refresh_token_enc: Set(None),
        token_expires_at: Set(None),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        provider_login: Set(None),
    }
    .insert(&app.state.db)
    .await
    .expect("insert connection");
}

#[tokio::test]
async fn a_forgejo_connection_blocks_bootstrap_admin_promotion() {
    use backend::utils::bootstrap_admin::bootstrap_ineligibility;
    let (app, mock) = setup().await;
    let user = app.insert_user(false, false).await;
    let model = || async {
        users::Entity::find_by_id(user.id)
            .one(&app.state.db)
            .await
            .expect("query user")
            .expect("user")
    };
    assert_eq!(
        bootstrap_ineligibility(&app.state.db, &model().await)
            .await
            .unwrap(),
        None
    );
    insert_connection(&app, user.id, &mock.url).await;
    assert!(
        bootstrap_ineligibility(&app.state.db, &model().await)
            .await
            .unwrap()
            .is_some()
    );
    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn password_reset_detaches_forgejo_connections_outside_the_allowlist() {
    let (app, mock) = setup().await;
    let user = app.insert_user(false, false).await;
    insert_connection(&app, user.id, &mock.url).await;
    insert_connection(&app, user.id, "https://forgejo.unlisted.example").await;

    let token = format!("test-token-{}", Uuid::new_v4());
    backend::utils::password_reset::store_token(&app.state.redis_client, user.id, &token)
        .await
        .expect("store token");
    let res = app
        .post_json(
            "/v1/auth/password-reset/complete",
            serde_json::json!({ "token": token, "new_password": "NewPassword123!" }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    let left: Vec<Option<String>> = oauth_connections::Entity::find()
        .filter(oauth_connections::Column::UserId.eq(user.id))
        .all(&app.state.db)
        .await
        .expect("connections")
        .into_iter()
        .map(|row| row.instance_url)
        .collect();
    assert_eq!(left, [Some(mock.url.clone())]);
    app.cleanup_user(user.id).await;
}
