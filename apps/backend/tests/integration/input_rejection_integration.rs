// テストケースの一覧（TASK-799）
// - 入力を読めない要求（検証の規則に合わない・JSON の構文違い・必須の欄が無い・Content-Type が無い・
//   クエリやパスの形違い）は、どれも 400 の `ServerError`（JSON）で返る。422 / 415 / text/plain にしない
// - 対照: 正しい本文は 201
// - 本文の上限を超えた要求は、抽出器の上限（`DefaultBodyLimit`）でも `RequestBodyLimitLayer` でも、
//   413 の `ServerError`（JSON、`content-too-large`）で返る。text/plain にしない（TASK-805）
// - `RequestBodyLimitLayer` を掛けたルートは、本文を読まない GET でも上限を超える本文に JSON の 413 を返す

use reqwest::{StatusCode, header};
use uuid::Uuid;

use crate::common::TestApp;

/// 400 で、本文が空でない `message` だけを持つ JSON であること。
async fn assert_json_400(res: reqwest::Response, case: &str) {
    assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{case}");
    let content_type = res.headers()[header::CONTENT_TYPE]
        .to_str()
        .expect("content-type")
        .to_string();
    assert_eq!(content_type, "application/json", "{case}");
    let body: serde_json::Value = res.json().await.expect(case);
    let message = body["message"].as_str().unwrap_or_default();
    assert!(!message.is_empty(), "{case}: {body}");
    assert_eq!(body.as_object().map(|o| o.len()), Some(1), "{case}: {body}");
}

#[tokio::test]
async fn unreadable_input_is_a_json_400() {
    let mut app = TestApp::new().await;
    let user = app.insert_user(false, false).await;
    app.reset_session_client();
    app.login_session(&user.email, &user.password).await;
    let url = format!("{}/v1/tenants", app.base_url);
    let display_id = format!("rej-{}", &Uuid::new_v4().to_string()[..8]);

    // `Valid` の検証に落ちる（名前が空）
    let res = app
        .post_json_with_session(
            "/v1/tenants",
            serde_json::json!({"display_id": display_id, "name": ""}),
        )
        .await;
    assert_json_400(res, "検証の失敗").await;

    // 必須の欄が無い（axum の既定は 422）
    let res = app
        .post_json_with_session("/v1/tenants", serde_json::json!({"display_id": display_id}))
        .await;
    assert_json_400(res, "必須の欄が無い").await;

    // JSON として読めない
    let res = app
        .client()
        .post(&url)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{")
        .send()
        .await
        .expect("post");
    assert_json_400(res, "構文違い").await;

    // Content-Type が無い（axum の既定は 415）
    let res = app
        .client()
        .post(&url)
        .body(serde_json::json!({"display_id": display_id, "name": "n"}).to_string())
        .send()
        .await
        .expect("post");
    assert_json_400(res, "Content-Type が無い").await;

    // クエリとパスの形違い
    let res = app
        .get_with_session("/v1/users/me/notifications?unread=maybe")
        .await;
    assert_json_400(res, "クエリの型違い").await;
    let res = app.get_with_session("/v1/tenants/not-a-uuid").await;
    assert_json_400(res, "パスの形違い").await;

    // 対照: 正しい本文は通る
    let res = app
        .post_json_with_session(
            "/v1/tenants",
            serde_json::json!({"display_id": display_id, "name": "ok"}),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);

    app.cleanup_user(user.id).await;
}

/// 413 で、本文が `{"message":"content-too-large"}` の JSON であること。
async fn assert_json_413(res: reqwest::Response, case: &str) {
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE, "{case}");
    assert_eq!(
        res.headers()[header::CONTENT_TYPE],
        "application/json",
        "{case}"
    );
    let body: serde_json::Value = res.json().await.expect(case);
    assert_eq!(
        body,
        serde_json::json!({"message": "content-too-large"}),
        "{case}"
    );
}

#[tokio::test]
async fn oversized_body_is_a_json_413() {
    let mut app = TestApp::new().await;
    let user = app.insert_user(false, false).await;
    app.reset_session_client();
    app.login_session(&user.email, &user.password).await;

    // `Json` の抽出器の上限（axum の既定 2 MB）を超える
    let res = app
        .client()
        .post(format!("{}/v1/tenants", app.base_url))
        .header(header::CONTENT_TYPE, "application/json")
        .body(vec![b' '; 2 * 1024 * 1024 + 1])
        .send()
        .await
        .expect("post");
    assert_json_413(res, "Json の上限").await;

    // `RequestBodyLimitLayer` の上限（アバター）を超える。Content-Length でハンドラーより前に返る
    let res = app
        .client()
        .post(format!("{}/v1/auth/me/avatar", app.base_url))
        .header(header::CONTENT_TYPE, "multipart/form-data; boundary=x")
        .body(vec![0u8; handler::handlers::auth::AVATAR_BODY_LIMIT + 1])
        .send()
        .await
        .expect("post");
    assert_json_413(res, "RequestBodyLimitLayer の上限").await;

    // 本文を読まない操作（共同編集の状態の GET）にも、上限（12 MiB）を超える本文が付けば 413 になる
    let res = app
        .client()
        .get(format!(
            "{}/v1/tenants/{}/drive/files/{}/collab",
            app.base_url,
            Uuid::new_v4(),
            Uuid::new_v4()
        ))
        .body(vec![0u8; (12 << 20) + 1])
        .send()
        .await
        .expect("get");
    assert_json_413(res, "本文を読まない操作の上限").await;

    app.cleanup_user(user.id).await;
}
