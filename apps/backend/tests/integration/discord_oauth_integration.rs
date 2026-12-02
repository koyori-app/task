//! Discord アカウントの連携（連携専用。ログイン・再認証には使わない）。

use crate::common::{TestApp, TestUser, is_redirect};
use axum::http::StatusCode;
use chrono::{Duration, Utc};
use entity::{oauth_connections, users};
use reqwest::{Client, Response};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseBackend, EntityTrait,
    QueryFilter, QuerySelect, Statement, TransactionTrait,
};
use serde_json::{Value, json};
use service::oauth::{consume_state, store_state};
use std::collections::HashMap;
use url::Url;
use uuid::Uuid;
use wiremock::matchers::{body_string_contains, header, method, path};
use wiremock::{Mock, ResponseTemplate};

const START: &str = "/v1/auth/oauth/discord";
const ACCESS_TOKEN: &str = "discord-access-token";

/// テストごとに別の snowflake（i64 に収まらない大きさ）。
fn snowflake() -> String {
    let low = u64::from_be_bytes(Uuid::new_v4().as_bytes()[..8].try_into().expect("8 bytes"));
    (low | (1 << 63)).to_string()
}

async fn mock_token(app: &TestApp, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(response)
        .mount(&app.discord)
        .await;
}

async fn mock_userinfo(app: &TestApp, response: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path("/users/@me"))
        .and(header("authorization", format!("Bearer {ACCESS_TOKEN}")))
        .respond_with(response)
        .mount(&app.discord)
        .await;
}

fn token_ok() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "access_token": ACCESS_TOKEN,
        "refresh_token": "discord-refresh-token",
        "token_type": "Bearer",
        "expires_in": 604800,
        "scope": "identify",
    }))
}

fn user_ok(id: &str, username: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({ "id": id, "username": username }))
}

/// Discord の応答を差し替える。
async fn set_discord(app: &TestApp, id: &str, username: &str) {
    app.discord.reset().await;
    mock_token(app, token_ok()).await;
    mock_userinfo(app, user_ok(id, username)).await;
}

async fn signed_in_user(app: &mut TestApp) -> TestUser {
    let user = app.insert_user_default().await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    user
}

/// 別のセッションのクライアントでログインする。
async fn sign_in_elsewhere(app: &mut TestApp, user: &TestUser) -> Client {
    let current = app.session_client();
    app.reset_session_client();
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let other = app.session_client();
    app.use_session_client(current);
    other
}

async fn get(app: &TestApp, client: &Client, path: &str) -> Response {
    client
        .get(format!("{}{path}", app.base_url()))
        .send()
        .await
        .expect("request")
}

fn location(response: &Response) -> Url {
    assert!(
        is_redirect(response.status()),
        "status: {}",
        response.status()
    );
    Url::parse(response.headers()["location"].to_str().expect("location")).expect("location url")
}

async fn start(app: &TestApp, client: &Client) -> (Url, String) {
    let url = location(&get(app, client, &format!("{START}?redirect_after=/settings")).await);
    let state = url
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.to_string())
        .expect("state");
    (url, state)
}

async fn callback(app: &TestApp, client: &Client, state: &str) -> Response {
    get(
        app,
        client,
        &format!("{START}/callback?code=discord-code&state={state}"),
    )
    .await
}

async fn link(app: &TestApp, client: &Client) -> Response {
    let (_, state) = start(app, client).await;
    callback(app, client, &state).await
}

async fn assert_error(response: Response, status: StatusCode, message: &str) {
    assert_eq!(response.status(), status);
    let body = response.text().await.expect("body");
    assert!(body.contains(message), "{body}");
}

async fn owners_of(app: &TestApp, discord_id: &str) -> Vec<Uuid> {
    oauth_connections::Entity::find()
        .filter(oauth_connections::Column::Provider.eq("discord"))
        .filter(oauth_connections::Column::ProviderUserId.eq(discord_id))
        .all(&app.state.db)
        .await
        .expect("load connections")
        .into_iter()
        .map(|row| row.user_id)
        .collect()
}

#[tokio::test]
async fn a_signed_in_user_links_lists_and_unlinks_discord() {
    let mut app = TestApp::new().await;
    let user = signed_in_user(&mut app).await;
    let id = snowflake();
    set_discord(&app, &id, "Nelly").await;

    let providers: Value = app
        .get("/v1/auth/oauth/providers")
        .await
        .json()
        .await
        .expect("providers");
    let listed = providers["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .find(|p| p["provider"] == "discord")
        .expect("discord listed");
    assert_eq!(listed["sign_in"], json!(false));
    assert_eq!(listed["connection_provider"], json!("discord"));

    let client = app.session_client();
    let (authorize, state) = start(&app, &client).await;
    let query: HashMap<_, _> = authorize.query_pairs().into_owned().collect();
    assert_eq!(query["scope"], "identify");
    assert_eq!(query["code_challenge_method"], "S256");
    let redirect_uri = format!("{}{START}/callback", app.base_url());
    assert_eq!(query["redirect_uri"], redirect_uri);

    let landed = location(&callback(&app, &client, &state).await);
    assert_eq!(landed.path(), "/settings");
    assert!(landed.query().is_none(), "{landed}");

    let requests = app.discord.received_requests().await.expect("requests");
    let token_form: HashMap<String, String> = url::form_urlencoded::parse(&requests[0].body)
        .into_owned()
        .collect();
    assert_eq!(requests[0].url.path(), "/token");
    assert_eq!(token_form["code"], "discord-code");
    assert_eq!(token_form["redirect_uri"], redirect_uri);
    assert!(!token_form["code_verifier"].is_empty());

    let row = oauth_connections::Entity::find()
        .filter(oauth_connections::Column::UserId.eq(user.id))
        .one(&app.state.db)
        .await
        .expect("load")
        .expect("connection");
    assert_eq!(row.provider, "discord");
    assert_eq!(row.provider_user_id, id);
    assert_eq!(row.provider_email, None);
    for stored in [&row.access_token_enc, &row.refresh_token_enc] {
        let stored = stored.as_deref().expect("stored token");
        assert!(!stored.contains("discord-"), "token must be encrypted");
    }

    let body = app
        .get_with_session("/v1/auth/oauth/connections")
        .await
        .text()
        .await
        .expect("connections");
    assert!(!body.contains(ACCESS_TOKEN));
    let connections: Value = serde_json::from_str(&body).expect("json");
    let connection = &connections["connections"][0];
    assert_eq!(connection["provider"], json!("discord"));
    assert_eq!(connection["provider_login"], json!("nelly"));
    assert_eq!(connection["sign_in"], json!(false));

    // 改名しても同じ ID の連携として更新し、行は増えない
    set_discord(&app, &id, "renamed").await;
    location(&link(&app, &client).await);
    assert_eq!(owners_of(&app, &id).await, [user.id]);

    let unlinked = app
        .delete_with_session("/v1/auth/oauth/connections/discord")
        .await;
    assert_eq!(unlinked.status(), StatusCode::NO_CONTENT);
    assert_eq!(app.count_connections_for_user(user.id).await, 0);

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn discord_starts_only_for_a_fully_signed_in_user_and_never_for_reauth() {
    let mut app = TestApp::new().await;
    assert_eq!(app.get(START).await.status(), StatusCode::UNAUTHORIZED);

    let user = signed_in_user(&mut app).await;
    let reauth = app.get(&format!("{START}?reauth=true")).await;
    assert_eq!(reauth.status(), StatusCode::UNAUTHORIZED);
    // 対照: ログイン済みなら認可画面へ送る
    location(&app.get(START).await);

    app.reset_session_client();
    app.enable_2fa(&user).await;
    app.login_half_authed(&user).await;
    assert_eq!(app.get(START).await.status(), StatusCode::UNAUTHORIZED);

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn discord_callback_rejects_a_state_that_is_not_this_sessions() {
    let mut app = TestApp::new().await;
    let user = signed_in_user(&mut app).await;
    set_discord(&app, &snowflake(), "nelly").await;
    let client = app.session_client();

    // 期限切れ（Redis から消えている）
    let (_, expired) = start(&app, &client).await;
    consume_state(&app.state.redis_client, &expired)
        .await
        .expect("consume");
    let expired = callback(&app, &client, &expired).await;
    assert_error(expired, StatusCode::BAD_REQUEST, "invalid-oauth-state").await;

    // 別のプロバイダーで始めた state
    let gitlab = location(&app.oauth_start(true).await);
    let gitlab_state = gitlab
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.to_string())
        .expect("state");
    let other_provider = callback(&app, &client, &gitlab_state).await;
    assert_error(
        other_provider,
        StatusCode::BAD_REQUEST,
        "invalid-oauth-state",
    )
    .await;

    // 控えた payload のプロバイダーだけが違う state
    let (_, swapped) = start(&app, &client).await;
    let mut payload = consume_state(&app.state.redis_client, &swapped)
        .await
        .expect("consume")
        .expect("payload");
    payload.provider = "gitlab_selfhosted".into();
    store_state(&app.state.redis_client, &swapped, &payload)
        .await
        .expect("store");
    let swapped = callback(&app, &client, &swapped).await;
    assert_error(swapped, StatusCode::BAD_REQUEST, "invalid-oauth-state").await;

    // 別のセッション（同じ利用者でも）
    let (_, stolen) = start(&app, &client).await;
    let elsewhere = sign_in_elsewhere(&mut app, &user).await;
    let stolen_callback = callback(&app, &elsewhere, &stolen).await;
    assert_error(
        stolen_callback,
        StatusCode::BAD_REQUEST,
        "invalid-oauth-state",
    )
    .await;

    // 開始した利用者を持たない state
    let (_, unowned) = start(&app, &client).await;
    let mut payload = consume_state(&app.state.redis_client, &unowned)
        .await
        .expect("consume")
        .expect("payload");
    payload.link_user_id = None;
    store_state(&app.state.redis_client, &unowned, &payload)
        .await
        .expect("store");
    let unowned = callback(&app, &client, &unowned).await;
    assert_error(unowned, StatusCode::BAD_REQUEST, "invalid-oauth-state").await;

    // 開始した後のログアウト
    let (_, logged_out) = start(&app, &client).await;
    let logout = app
        .post_json_with_session("/v1/auth/logout", json!({}))
        .await;
    assert!(
        logout.status().is_success(),
        "logout status: {}",
        logout.status()
    );
    let logged_out = callback(&app, &client, &logged_out).await;
    assert_error(logged_out, StatusCode::BAD_REQUEST, "invalid-oauth-state").await;

    // どれもトークンを交換しておらず、連携も無い
    let requests = app.discord.received_requests().await.expect("requests");
    assert!(requests.is_empty(), "{requests:?}");
    assert_eq!(app.count_connections_for_user(user.id).await, 0);

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn discord_callback_rejects_a_session_that_became_half_authenticated() {
    let mut app = TestApp::new().await;
    let user = signed_in_user(&mut app).await;
    set_discord(&app, &snowflake(), "nelly").await;
    let client = app.session_client();
    let (_, state) = start(&app, &client).await;

    // 別の端末で 2FA を有効にした後、同じブラウザーでログインし直して半認証に戻る
    app.reset_session_client();
    app.enable_2fa(&user).await;
    app.use_session_client(client.clone());
    app.login_half_authed(&user).await;

    let response = callback(&app, &client, &state).await;
    assert_error(response, StatusCode::BAD_REQUEST, "invalid-oauth-state").await;
    assert_eq!(app.count_connections_for_user(user.id).await, 0);

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn discord_callback_rejects_a_revoked_session_and_a_suspended_user() {
    let mut app = TestApp::new().await;
    let user = signed_in_user(&mut app).await;
    let id = snowflake();
    set_discord(&app, &id, "nelly").await;
    let client = app.session_client();

    // 開始した後に凍結された
    let (_, state) = start(&app, &client).await;
    set_suspended(&app, &user, true).await;
    let suspended = callback(&app, &client, &state).await;
    assert_error(suspended, StatusCode::FORBIDDEN, "account-suspended").await;
    set_suspended(&app, &user, false).await;

    // 対照: 凍結が解ければ、同じセッションで認可画面から進める
    let (_, state) = start(&app, &client).await;

    // 開始した後に、パスワードの変更などでほかのセッションを失効させた
    users::ActiveModel {
        id: Set(user.id),
        sessions_revoked_at: Set(Some((Utc::now() + Duration::seconds(1)).into())),
        ..Default::default()
    }
    .update(&app.state.db)
    .await
    .expect("revoke sessions");
    let revoked = callback(&app, &client, &state).await;
    assert_error(revoked, StatusCode::UNAUTHORIZED, "unauthorized").await;

    // トークンを交換しておらず、連携も無く、セッションも有効に戻っていない
    let requests = app.discord.received_requests().await.expect("requests");
    assert!(requests.is_empty(), "{requests:?}");
    assert_eq!(app.count_connections_for_user(user.id).await, 0);
    assert_eq!(
        get(&app, &client, "/v1/auth/oauth/connections")
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );

    app.cleanup_user(user.id).await;
}

async fn set_suspended(app: &TestApp, user: &TestUser, suspended: bool) {
    users::ActiveModel {
        id: Set(user.id),
        is_suspended: Set(suspended),
        ..Default::default()
    }
    .update(&app.state.db)
    .await
    .expect("set suspended");
}

#[tokio::test]
async fn a_discord_state_is_used_only_once() {
    let mut app = TestApp::new().await;
    let user = signed_in_user(&mut app).await;
    let id = snowflake();
    set_discord(&app, &id, "nelly").await;
    let client = app.session_client();

    let (_, state) = start(&app, &client).await;
    let (first, second) = tokio::join!(
        callback(&app, &client, &state),
        callback(&app, &client, &state)
    );
    let statuses = [first.status(), second.status()];
    assert_eq!(
        statuses.iter().filter(|s| is_redirect(**s)).count(),
        1,
        "{statuses:?}"
    );
    let replayed = callback(&app, &client, &state).await;
    assert_error(replayed, StatusCode::BAD_REQUEST, "invalid-oauth-state").await;
    assert_eq!(owners_of(&app, &id).await, [user.id]);

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn a_refused_or_failed_authorization_links_nothing() {
    let mut app = TestApp::new().await;
    let user = signed_in_user(&mut app).await;
    let client = app.session_client();

    // 利用者が Discord で断った
    let (_, state) = start(&app, &client).await;
    let refused = get(
        &app,
        &client,
        &format!("{START}/callback?error=access_denied&state={state}"),
    )
    .await;
    let landed = location(&refused);
    assert!(
        landed.query_pairs().any(|(k, _)| k == "oauth_error"),
        "{landed}"
    );

    // トークンの交換、利用者情報のどちらが失敗しても連携しない
    let id = snowflake();
    for (token, user_info) in [
        (
            ResponseTemplate::new(400).set_body_json(json!({ "error": "invalid_grant" })),
            user_ok(&id, "nelly"),
        ),
        (ResponseTemplate::new(503), user_ok(&id, "nelly")),
        (token_ok(), ResponseTemplate::new(401)),
        (token_ok(), ResponseTemplate::new(429)),
        (token_ok(), user_ok("", "nelly")),
        (
            token_ok(),
            ResponseTemplate::new(200).set_body_string("<html>"),
        ),
    ] {
        app.discord.reset().await;
        mock_token(&app, token).await;
        mock_userinfo(&app, user_info).await;
        let failed = link(&app, &client).await;
        assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = failed.text().await.expect("body");
        assert!(!body.contains(ACCESS_TOKEN), "{body}");
        assert_eq!(app.count_connections_for_user(user.id).await, 0);
    }

    // 対照: 同じセッションのまま、応答が正しければ連携できる
    set_discord(&app, &id, "nelly").await;
    location(&link(&app, &client).await);
    assert_eq!(owners_of(&app, &id).await, [user.id]);

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn a_discord_account_belongs_to_one_user_and_a_user_links_one() {
    let mut app = TestApp::new().await;
    let owner = signed_in_user(&mut app).await;
    let owner_client = app.session_client();
    let other = app.insert_user_default().await;
    let other_client = sign_in_elsewhere(&mut app, &other).await;

    let id = snowflake();
    set_discord(&app, &id, "nelly").await;
    location(&link(&app, &owner_client).await);

    // 別の利用者は、名前が同じでも違っても、その Discord アカウントを結べない
    let taken = link(&app, &other_client).await;
    assert_error(taken, StatusCode::CONFLICT, "oauth-connection-exists").await;
    assert_eq!(owners_of(&app, &id).await, [owner.id]);

    // 同じ利用者は、2 つ目の Discord アカウントを結べない
    let second = snowflake();
    set_discord(&app, &second, "second").await;
    let second_link = link(&app, &owner_client).await;
    assert_error(second_link, StatusCode::CONFLICT, "oauth-connection-exists").await;
    assert!(owners_of(&app, &second).await.is_empty());

    // 他人は解除できない（自分の連携が無い）
    let stranger = other_client
        .delete(format!(
            "{}/v1/auth/oauth/connections/discord",
            app.base_url()
        ))
        .send()
        .await
        .expect("delete");
    assert_error(
        stranger,
        StatusCode::NOT_FOUND,
        "oauth-connection-not-found",
    )
    .await;
    assert_eq!(owners_of(&app, &id).await, [owner.id]);

    app.cleanup_user(owner.id).await;
    app.cleanup_user(other.id).await;
}

#[tokio::test]
async fn concurrent_links_of_one_discord_account_leave_one_owner() {
    let mut app = TestApp::new().await;
    let a = signed_in_user(&mut app).await;
    let a_client = app.session_client();
    let b = app.insert_user_default().await;
    let b_client = sign_in_elsewhere(&mut app, &b).await;
    let id = snowflake();
    set_discord(&app, &id, "nelly").await;

    let (_, a_state) = start(&app, &a_client).await;
    let (_, b_state) = start(&app, &b_client).await;
    let (a_done, b_done) = tokio::join!(
        callback(&app, &a_client, &a_state),
        callback(&app, &b_client, &b_state)
    );

    let owners = owners_of(&app, &id).await;
    let (winner, loser) = if is_redirect(a_done.status()) {
        (a.id, b_done)
    } else {
        location(&b_done);
        (b.id, a_done)
    };
    assert_eq!(owners, [winner]);
    assert_error(loser, StatusCode::CONFLICT, "oauth-connection-exists").await;

    app.cleanup_user(a.id).await;
    app.cleanup_user(b.id).await;
}

#[tokio::test]
async fn concurrent_links_of_two_discord_accounts_leave_one_for_the_user() {
    let mut app = TestApp::new().await;
    let user = signed_in_user(&mut app).await;
    let a_client = app.session_client();
    let b_client = sign_in_elsewhere(&mut app, &user).await;
    let ids = [snowflake(), snowflake()];

    // code ごとに別の Discord アカウントを返す
    app.discord.reset().await;
    for id in &ids {
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains(format!("code=code-{id}&")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": format!("token-{id}"),
                "token_type": "Bearer",
                "expires_in": 604800,
            })))
            .mount(&app.discord)
            .await;
        Mock::given(method("GET"))
            .and(path("/users/@me"))
            .and(header("authorization", format!("Bearer token-{id}")))
            .respond_with(user_ok(id, &format!("name-{id}")))
            .mount(&app.discord)
            .await;
    }

    // 利用者の行を押さえ、両方の callback が保存の手前で待つまで放さない
    let lock = app.state.db.begin().await.expect("begin");
    users::Entity::find_by_id(user.id)
        .lock_exclusive()
        .one(&lock)
        .await
        .expect("lock user");
    let pid: i32 = lock
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT pg_backend_pid() AS pid",
        ))
        .await
        .expect("backend pid")
        .expect("row")
        .try_get("", "pid")
        .expect("pid");
    let (_, a_state) = start(&app, &a_client).await;
    let (_, b_state) = start(&app, &b_client).await;
    let path = |id: &str, state: &str| format!("{START}/callback?code=code-{id}&state={state}");
    let (a_path, b_path) = (path(&ids[0], &a_state), path(&ids[1], &b_state));
    let (a_done, b_done, ()) = tokio::join!(
        get(&app, &a_client, &a_path),
        get(&app, &b_client, &b_path),
        async {
            let mut waiting = 0;
            for _ in 0..500 {
                waiting = waiting_for(&app, pid).await;
                if waiting == 2 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            lock.commit().await.expect("release lock");
            assert_eq!(waiting, 2, "both callbacks must reach the lock");
        }
    );

    let mut statuses = [a_done.status(), b_done.status()];
    statuses.sort_by_key(|status| status.as_u16());
    assert!(is_redirect(statuses[0]), "{statuses:?}");
    assert_eq!(statuses[1], StatusCode::CONFLICT);
    assert_eq!(app.count_connections_for_user(user.id).await, 1);

    app.cleanup_user(user.id).await;
}

/// `pid` の接続が放すのを、直接または列の後ろで待っている接続の数。
/// `pg_stat_activity` はトランザクションの中では値が変わらないので、ロックの外の接続で数える。
async fn waiting_for(app: &TestApp, pid: i32) -> i64 {
    app.state
        .db
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "WITH RECURSIVE waiting AS (
                 SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))
                 UNION
                 SELECT a.pid FROM pg_stat_activity a
                 JOIN waiting w ON w.pid = ANY(pg_blocking_pids(a.pid))
             ) SELECT count(*) AS n FROM waiting",
            [pid.into()],
        ))
        .await
        .expect("count waiters")
        .expect("row")
        .try_get("", "n")
        .expect("count")
}
