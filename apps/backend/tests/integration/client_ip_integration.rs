//! 監査ログとレート制限の接続元（TASK-418）。`TestApp` は既定で手前のプロキシ 1 段を信用する。

use crate::common::{TestApp, random_test_ip};
use axum::http::StatusCode;
use backend::utils::desktop_auth::TOKEN_RATE_LIMIT;
use entity::audit_logs;
use reqwest::Client;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::json;
use uuid::Uuid;

/// 管理者で利用者を作り、その `user.create` の監査ログの `ip_address` を返す。
async fn create_user_and_audit_ip(app: &mut TestApp, xff: &str) -> Option<String> {
    let admin = app.insert_user(true, false).await;
    app.reset_session_client();
    app.login_session(&admin.email, &admin.password).await;
    let response = app
        .post_json_with_session_and_headers(
            "/v1/admin/users",
            json!({
                "username": "client_ip_user",
                "email": format!("client-ip-{}@example.com", Uuid::new_v4()),
                "password": "TestPassword123!",
                "is_admin": false,
                "email_verified": true
            }),
            xff,
            "ClientIpTest/1.0",
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let log = audit_logs::Entity::find()
        .filter(audit_logs::Column::Action.eq("user.create"))
        .filter(audit_logs::Column::ActorId.eq(Some(admin.id)))
        .one(&app.state.db)
        .await
        .expect("query audit log")
        .expect("audit log row");
    log.ip_address
}

/// 監査ログの列（VARCHAR(45)）を超える値でも、操作は成功し接続元は NULL になる。
#[tokio::test]
async fn long_forwarded_for_does_not_fail_audit_insert() {
    let mut app = TestApp::new().await;
    assert_eq!(
        create_user_and_audit_ip(&mut app, &"a".repeat(100)).await,
        None
    );
}

/// 先頭（クライアントが書ける値）ではなく、プロキシが足した右端を記録する。
#[tokio::test]
async fn audit_records_rightmost_forwarded_for() {
    let mut app = TestApp::new().await;
    assert_eq!(
        create_user_and_audit_ip(&mut app, "1.2.3.4, 203.0.113.42")
            .await
            .as_deref(),
        Some("203.0.113.42")
    );
}

/// 段数 0 はヘッダーを見ず、TCP の接続元を記録する。
#[tokio::test]
async fn hops_zero_ignores_forwarded_for() {
    let mut app = TestApp::new_with_trusted_proxy_hops(0).await;
    assert_eq!(
        create_user_and_audit_ip(&mut app, "203.0.113.42")
            .await
            .as_deref(),
        Some("127.0.0.1")
    );
}

async fn exchange(app: &TestApp, xff: &str) -> StatusCode {
    Client::new()
        .post(format!("{}/v1/desktop/auth/token", app.base_url()))
        .header("x-forwarded-for", xff)
        .json(&json!({ "code": "no-such-code", "code_verifier": "a".repeat(43) }))
        .send()
        .await
        .expect("token request")
        .status()
}

/// 先頭を毎回変えても、右端が同じなら同じ枠で数える。右端が違う接続元は巻き込まない。
#[tokio::test]
async fn spoofed_leftmost_does_not_bypass_rate_limit() {
    let app = TestApp::new().await;
    let real = random_test_ip();
    for _ in 0..TOKEN_RATE_LIMIT {
        let xff = format!("{}, {real}", random_test_ip());
        assert_eq!(exchange(&app, &xff).await, StatusCode::UNAUTHORIZED);
    }
    let xff = format!("{}, {real}", random_test_ip());
    assert_eq!(exchange(&app, &xff).await, StatusCode::TOO_MANY_REQUESTS);

    let xff = format!("{real}, {}", random_test_ip());
    assert_eq!(exchange(&app, &xff).await, StatusCode::UNAUTHORIZED);
}
