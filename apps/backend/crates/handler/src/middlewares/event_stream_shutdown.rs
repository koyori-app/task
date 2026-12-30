//! 自前でない SSE（ジョブ管理画面の `/api/v1/events`）の応答を、停止の合図と寿命で終える層。

use std::time::Duration;

use axum::{
    body::Body,
    extract::{Request, State},
    http::header::CONTENT_TYPE,
    middleware::Next,
    response::Response,
};
use futures::StreamExt;
use tokio::sync::watch;

#[derive(Clone)]
pub struct EventStreamLimit {
    /// 停止の合図。送り手が落ちた場合も応答を終える
    pub shutdown: watch::Receiver<bool>,
    /// 1 本の応答を繋ぎ続けられる長さ。切れた後の繋ぎ直しは、認可の層をもう一度通る
    pub max_lifetime: Duration,
}

/// `text/event-stream` の応答の本文を、停止の合図か寿命で終える。
/// 終わらない応答が残ると graceful shutdown が完了せず、ワーカーの停止まで進まない。
/// SSE でない応答は包まない（途中で切ると `Content-Length` と食い違う）
pub async fn end_event_streams(
    State(mut limit): State<EventStreamLimit>,
    req: Request,
    next: Next,
) -> Response {
    let response = next.run(req).await;
    let is_event_stream = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/event-stream"));
    if !is_event_stream {
        return response;
    }
    let (parts, body) = response.into_parts();
    let stream = body.into_data_stream().take_until(async move {
        tokio::select! {
            // 送り手が落ちたときの Err でも終える（残る方へ倒さない）
            _ = limit.shutdown.wait_for(|stop| *stop) => {}
            () = tokio::time::sleep(limit.max_lifetime) => {}
        }
    });
    Response::from_parts(parts, Body::from_stream(stream))
}
