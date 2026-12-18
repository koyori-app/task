//! 入力を読めなかったときの応答を、宣言どおりの `ServerError` の JSON の 400 に揃える。
//!
//! axum の抽出器（`Json` / `Query` / `Path` / `Form` / `Multipart`）と axum-valid の `Valid` は、
//! 拒否を text/plain の文字列で返す。`Json` は型違い・必須の欄の欠落を 422、`Content-Type` の
//! 欠落を 415 にする。ハンドラーと `AppError` は text/plain の 400 / 415 / 422 を返さないので、
//! その組を拒否とみなして書き換える（TASK-799）。
//!
//! 本文の上限を超えた要求も、抽出器（`DefaultBodyLimit`）と `RequestBodyLimitLayer` が text/plain の
//! 413 で返す。これはハンドラーが自前で返す 413 と同じ `AppError::ContentTooLarge` に揃える（TASK-805）。

use axum::{
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use common::error::AppError;

/// 拒否の本文は短い。これを超える本文は読まずに定型の文言にする。
const MAX_REJECTION_BYTES: usize = 64 * 1024;

pub async fn rejection_as_json(response: Response) -> Response {
    let text_plain = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/plain"));
    if !text_plain {
        return response;
    }
    match response.status() {
        StatusCode::BAD_REQUEST
        | StatusCode::UNSUPPORTED_MEDIA_TYPE
        | StatusCode::UNPROCESSABLE_ENTITY => {}
        StatusCode::PAYLOAD_TOO_LARGE => return AppError::ContentTooLarge.into_response(),
        _ => return response,
    }
    let message = match axum::body::to_bytes(response.into_body(), MAX_REJECTION_BYTES).await {
        Ok(bytes) if !bytes.is_empty() => String::from_utf8_lossy(&bytes).into_owned(),
        _ => "bad-request".into(),
    };
    AppError::BadRequestDetail(message).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    async fn convert(
        status: StatusCode,
        content_type: &str,
        body: &str,
    ) -> (StatusCode, String, String) {
        let response = Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, content_type)
            .body(Body::from(body.to_string()))
            .expect("response");
        let out = rejection_as_json(response).await;
        let status = out.status();
        let content_type = out.headers()[header::CONTENT_TYPE]
            .to_str()
            .expect("ct")
            .to_string();
        let bytes = axum::body::to_bytes(out.into_body(), usize::MAX)
            .await
            .expect("body");
        (
            status,
            content_type,
            String::from_utf8(bytes.to_vec()).expect("utf8"),
        )
    }

    #[tokio::test]
    async fn text_rejections_become_json_400() {
        for status in [
            StatusCode::BAD_REQUEST,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            StatusCode::UNPROCESSABLE_ENTITY,
        ] {
            let (out, ct, body) =
                convert(status, "text/plain; charset=utf-8", "missing field `name`").await;
            assert_eq!(out, StatusCode::BAD_REQUEST, "{status}");
            assert_eq!(ct, "application/json", "{status}");
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&body).expect("json"),
                serde_json::json!({"message": "missing field `name`"}),
                "{status}"
            );
        }
    }

    /// 本文の上限超え（axum は "Failed to buffer the request body: length limit exceeded"、
    /// tower-http は "length limit exceeded"）は、ハンドラーの 413 と同じ JSON にする（TASK-805）
    #[tokio::test]
    async fn text_payload_too_large_becomes_json_413() {
        let (out, ct, body) = convert(
            StatusCode::PAYLOAD_TOO_LARGE,
            "text/plain; charset=utf-8",
            "length limit exceeded",
        )
        .await;
        assert_eq!(out, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(ct, "application/json");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&body).expect("json"),
            serde_json::json!({"message": "content-too-large"})
        );
    }

    /// 対照: `AppError` の JSON の 422・413 と、拒否でない text/plain（500 など）はそのまま。
    #[tokio::test]
    async fn other_responses_pass_through() {
        for (status, json) in [
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                r#"{"message":"unprocessable-entity"}"#,
            ),
            (
                StatusCode::PAYLOAD_TOO_LARGE,
                r#"{"message":"content-too-large"}"#,
            ),
        ] {
            assert_eq!(
                convert(status, "application/json", json).await,
                (status, "application/json".into(), json.into())
            );
        }
        assert_eq!(
            convert(
                StatusCode::INTERNAL_SERVER_ERROR,
                "text/plain; charset=utf-8",
                "boom"
            )
            .await,
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "text/plain; charset=utf-8".into(),
                "boom".into()
            )
        );
    }
}
