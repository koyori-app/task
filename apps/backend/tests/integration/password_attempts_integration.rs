//! パスワードを検める入口（ログイン・再認証・パスワードの変更）の試行回数の制限（TASK-553）。
//!
//! 接続元の鍵を試験ごとに分けるため、ログインには必ず別の `x-forwarded-for` を付ける
//! （付けないと `unknown` の鍵を他の試験と分け合う）。

use crate::common::{TestApp, TestUser};
use axum::http::StatusCode;
use entity::users;
use reqwest::Client;
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use service::password_attempts::{
    LOGIN_CLIENT_MAX, LOGIN_EMAIL_MAX, USER_MAX, login_client_key, login_email_key,
};
use uuid::Uuid;

const WRONG: &str = "WrongPassword123!";

fn unique_ip() -> String {
    let b = *Uuid::new_v4().as_bytes();
    format!("10.{}.{}.{}", b[0], b[1], b[2])
}

async fn login(client: &Client, base: &str, ip: &str, email: &str, password: &str) -> StatusCode {
    client
        .post(format!("{base}/v1/auth/login"))
        .header("x-forwarded-for", ip)
        .json(&serde_json::json!({ "email": email, "password": password }))
        .send()
        .await
        .expect("login request")
        .status()
}

async fn assert_too_many(res: reqwest::Response, ctx: &str) {
    assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS, "{ctx}");
    let body = res.text().await.expect("body");
    assert!(body.contains("too-many-requests"), "{ctx}: {body}");
}

async fn login_res(
    client: &Client,
    base: &str,
    ip: &str,
    email: &str,
    password: &str,
) -> reqwest::Response {
    client
        .post(format!("{base}/v1/auth/login"))
        .header("x-forwarded-for", ip)
        .json(&serde_json::json!({ "email": email, "password": password }))
        .send()
        .await
        .expect("login request")
}

async fn redis_query<T: redis::FromRedisValue>(app: &TestApp, cmd: &str, key: &str) -> T {
    let mut conn = app
        .state
        .redis_client
        .conn
        .acquire()
        .await
        .expect("redis acquire");
    redis::cmd(cmd)
        .arg(key)
        .query_async(&mut conn)
        .await
        .expect("redis query")
}

async fn ttl(app: &TestApp, key: &str) -> i64 {
    redis_query(app, "TTL", key).await
}

async fn del(app: &TestApp, key: &str) {
    let _: i64 = redis_query(app, "DEL", key).await;
}

async fn reauth(app: &TestApp, password: &str) -> reqwest::Response {
    app.post_json_with_session(
        "/v1/auth/reauth/password",
        serde_json::json!({ "password": password }),
    )
    .await
}

async fn change(app: &TestApp, current: &str) -> reqwest::Response {
    app.post_json_with_session(
        "/v1/auth/password/change",
        serde_json::json!({ "current_password": current, "new_password": "NewPassword123!" }),
    )
    .await
}

async fn assert_invalid_current(res: reqwest::Response, ctx: &str) {
    assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{ctx}");
    let body = res.text().await.expect("body");
    assert!(body.contains("invalid-current-password"), "{ctx}: {body}");
}

#[tokio::test]
async fn login_locks_email_after_limit_even_for_correct_password() {
    let app = TestApp::new().await;
    let user = app.insert_user_default().await;
    let other = app.insert_user_default().await;
    let client = Client::new();
    let ip = unique_ip();

    for i in 1..=LOGIN_EMAIL_MAX {
        let status = login(&client, &app.base_url, &ip, &user.email, WRONG).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "wrong attempt {i}");
    }
    assert_too_many(
        login_res(&client, &app.base_url, &ip, &user.email, WRONG).await,
        "attempt over the limit",
    )
    .await;
    assert_too_many(
        login_res(&client, &app.base_url, &ip, &user.email, &user.password).await,
        "correct password while locked",
    )
    .await;

    // 同じ接続元からでも、別の利用者は入れる
    let status = login(&client, &app.base_url, &ip, &other.email, &other.password).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "other user is not locked");

    app.cleanup_user(user.id).await;
    app.cleanup_user(other.id).await;
}

#[tokio::test]
async fn login_locks_unknown_email_the_same_way() {
    let app = TestApp::new().await;
    let client = Client::new();
    let ip = unique_ip();
    let email = format!("nobody-{}@example.com", Uuid::new_v4());

    for i in 1..=LOGIN_EMAIL_MAX {
        let status = login(&client, &app.base_url, &ip, &email, WRONG).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "unknown email attempt {i}"
        );
    }
    assert_too_many(
        login_res(&client, &app.base_url, &ip, &email, WRONG).await,
        "unknown email over the limit",
    )
    .await;
}

#[tokio::test]
async fn parallel_login_attempts_do_not_exceed_limit() {
    let app = TestApp::new().await;
    let user = app.insert_user_default().await;
    let ip = unique_ip();

    let requests: Vec<_> = (0..20)
        .map(|_| {
            let base = app.base_url.clone();
            let ip = ip.clone();
            let email = user.email.clone();
            tokio::spawn(async move { login(&Client::new(), &base, &ip, &email, WRONG).await })
        })
        .collect();
    let statuses: Vec<StatusCode> = futures::future::join_all(requests)
        .await
        .into_iter()
        .map(|r| r.expect("login task"))
        .collect();
    let checked = statuses
        .iter()
        .filter(|s| **s == StatusCode::UNAUTHORIZED)
        .count();
    assert!(
        checked as i64 <= LOGIN_EMAIL_MAX,
        "only {LOGIN_EMAIL_MAX} attempts may be checked, got {statuses:?}"
    );
    assert!(
        statuses
            .iter()
            .all(|s| *s == StatusCode::UNAUTHORIZED || *s == StatusCode::TOO_MANY_REQUESTS),
        "attempts beyond the limit must be 429, got {statuses:?}"
    );

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn login_client_limit_refunds_only_the_successful_attempt() {
    let app = TestApp::new().await;
    let user = app.insert_user_default().await;
    let client = Client::new();
    let ip = unique_ip();

    for i in 1..LOGIN_CLIENT_MAX {
        let email = format!("spray-{i}-{}@example.com", Uuid::new_v4());
        let status = login(&client, &app.base_url, &ip, &email, WRONG).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "spray attempt {i}");
    }
    // 成功は自分の 1 回分だけ戻し、接続元の数を 0 に戻さない
    let status = login(&client, &app.base_url, &ip, &user.email, &user.password).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "correct login");
    let email = format!("spray-last-{}@example.com", Uuid::new_v4());
    let status = login(&client, &app.base_url, &ip, &email, WRONG).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "last allowed attempt");
    let email = format!("spray-over-{}@example.com", Uuid::new_v4());
    assert_too_many(
        login_res(&client, &app.base_url, &ip, &email, WRONG).await,
        "client over the limit",
    )
    .await;

    // 別の接続元は止まらない
    let status = login(&client, &app.base_url, &unique_ip(), &email, WRONG).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "other client");

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn reauth_and_change_share_user_limit_but_login_is_separate() {
    let mut app = TestApp::new().await;
    let user = app.insert_user_default().await;
    app.login_session_no_content(&user.email, &user.password)
        .await;

    for i in 1..=USER_MAX {
        assert_invalid_current(reauth(&app, WRONG).await, &format!("reauth attempt {i}")).await;
    }
    assert_too_many(
        reauth(&app, &user.password).await,
        "correct reauth while locked",
    )
    .await;
    assert_too_many(change(&app, &user.password).await, "change shares the key").await;

    // ログインの鍵は別なので、本人のログインは止まらない
    app.reset_session_client();
    app.login_session_no_content(&user.email, &user.password)
        .await;

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn success_resets_the_counters() {
    let mut app = TestApp::new().await;
    let user = app.insert_user_default().await;
    let client = Client::new();
    let ip = unique_ip();

    for _ in 1..LOGIN_EMAIL_MAX {
        login(&client, &app.base_url, &ip, &user.email, WRONG).await;
    }
    let status = login(&client, &app.base_url, &ip, &user.email, &user.password).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "correct login");
    for i in 1..=LOGIN_EMAIL_MAX {
        let status = login(&client, &app.base_url, &ip, &user.email, WRONG).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "after success, attempt {i}"
        );
    }
    del(&app, &login_email_key(&user.email)).await;

    app.login_session_no_content(&user.email, &user.password)
        .await;
    for _ in 1..USER_MAX {
        assert_invalid_current(reauth(&app, WRONG).await, "reauth before success").await;
    }
    let res = reauth(&app, &user.password).await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT, "correct reauth");
    for i in 1..=USER_MAX {
        assert_invalid_current(
            reauth(&app, WRONG).await,
            &format!("after success, reauth {i}"),
        )
        .await;
    }

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn window_is_fixed_and_expiry_restores_login() {
    let app = TestApp::new().await;
    let user = app.insert_user_default().await;
    let client = Client::new();
    let ip = unique_ip();
    let key = login_email_key(&user.email);

    for _ in 1..=LOGIN_EMAIL_MAX {
        login(&client, &app.base_url, &ip, &user.email, WRONG).await;
    }
    let first = ttl(&app, &key).await;
    assert!((1..=900).contains(&first), "ttl after lock: {first}");
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    assert_too_many(
        login_res(&client, &app.base_url, &ip, &user.email, WRONG).await,
        "locked",
    )
    .await;
    let second = ttl(&app, &key).await;
    assert!(
        second < first,
        "window must not be extended: {first} -> {second}"
    );

    // 窓の経過の代わりに鍵を消す
    del(&app, &key).await;
    let status = login(&client, &app.base_url, &ip, &user.email, WRONG).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "after the window");

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn reauth_without_password_is_not_counted() {
    let mut app = TestApp::new().await;
    let user: TestUser = app.insert_user_default().await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let mut active: users::ActiveModel = users::Entity::find_by_id(user.id)
        .one(&app.state.db)
        .await
        .expect("find user")
        .expect("user row")
        .into();
    active.password_hash = Set(None);
    active.update(&app.state.db).await.expect("drop password");

    for i in 1..=USER_MAX + 1 {
        let res = reauth(&app, WRONG).await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "attempt {i}");
        let body = res.text().await.expect("body");
        assert!(body.contains("password-not-set"), "attempt {i}: {body}");
    }

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn locked_email_does_not_consume_client_budget() {
    let app = TestApp::new().await;
    let client = Client::new();
    let victim = format!("victim-{}@example.com", Uuid::new_v4());
    let ip = unique_ip();

    for _ in 0..LOGIN_EMAIL_MAX {
        login(&client, &app.base_url, &unique_ip(), &victim, WRONG).await;
    }
    // メールの上限で止められた試行は、接続元の数を減らさない
    for i in 0..LOGIN_CLIENT_MAX {
        assert_too_many(
            login_res(&client, &app.base_url, &ip, &victim, WRONG).await,
            &format!("locked email attempt {i}"),
        )
        .await;
    }
    let other = format!("other-{}@example.com", Uuid::new_v4());
    let status = login(&client, &app.base_url, &ip, &other, WRONG).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "client budget is intact");
}

#[tokio::test]
async fn locked_client_does_not_consume_email_budget() {
    let app = TestApp::new().await;
    let user = app.insert_user_default().await;
    let client = Client::new();
    let ip = unique_ip();

    for i in 0..LOGIN_CLIENT_MAX {
        let email = format!("spray-{i}-{}@example.com", Uuid::new_v4());
        login(&client, &app.base_url, &ip, &email, WRONG).await;
    }
    // 接続元の上限で止められた試行は、被害者のメールの数を増やさない
    for i in 0..LOGIN_EMAIL_MAX {
        assert_too_many(
            login_res(&client, &app.base_url, &ip, &user.email, WRONG).await,
            &format!("locked client attempt {i}"),
        )
        .await;
    }
    let status = login(
        &client,
        &app.base_url,
        &unique_ip(),
        &user.email,
        &user.password,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "victim can still log in");

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn refund_does_not_go_negative() {
    let app = TestApp::new().await;
    let user = app.insert_user_default().await;
    let client = Client::new();
    let ip = unique_ip();
    let key = login_client_key(&ip);

    // 窓が切り替わり、他の要求の成功で 0 まで戻された新しい窓の鍵を真似る
    let mut conn = app
        .state
        .redis_client
        .conn
        .acquire()
        .await
        .expect("redis acquire");
    let _: () = redis::cmd("SET")
        .arg(&key)
        .arg(-1)
        .arg("EX")
        .arg(900)
        .query_async(&mut conn)
        .await
        .expect("redis set");
    drop(conn);

    let status = login(&client, &app.base_url, &ip, &user.email, &user.password).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "correct login");
    let count: i64 = redis_query(&app, "GET", &key).await;
    assert_eq!(count, 0, "refund must not push the count below zero");

    app.cleanup_user(user.id).await;
}
