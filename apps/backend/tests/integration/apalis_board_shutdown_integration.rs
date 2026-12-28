//! ジョブ管理画面（apalis-board）のログの SSE（`/api/v1/events`）が、停止の合図と寿命で終わることを
//! 確かめる（TASK-946）。
//!
//! この応答は終わらないストリームなので、1 本でも残ると graceful shutdown が完了しない。
//! 本番と同じ `backend::server::board_router` を、別のポートで graceful shutdown つきで動かす。

use std::net::SocketAddr;
use std::time::Duration;

use apalis_board::axum::{
    framework::{ApiBuilder, RegisterRoute},
    sse::TracingBroadcaster,
};
use axum::Router;
use axum_session::SessionStore;
use axum_session_redispool::SessionRedisPool;
use handler::AppState;
use handler::middlewares::event_stream_shutdown::EventStreamLimit;
use reqwest::StatusCode;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use uuid::Uuid;

use crate::common::TestApp;

const DEADLINE: Duration = Duration::from_secs(5);
/// 試験の間は満了しない寿命
const LONG_LIFETIME: Duration = Duration::from_secs(60 * 60);

struct Board {
    app: TestApp,
    admin_id: Uuid,
    url: String,
    shutdown: watch::Sender<bool>,
    server: JoinHandle<()>,
}

/// 管理者でログインした `TestApp` と、その cookie が通る board のサーバーを起こす
async fn start_board(max_lifetime: Duration) -> Board {
    let config = backend::server::session_config(false);
    let mut app = TestApp::new_with_session_config(config.clone()).await;
    let admin = app.insert_user(true, false).await;
    app.reset_session_client();
    app.login_session_no_content(&admin.email, &admin.password)
        .await;

    let session_store = SessionStore::<SessionRedisPool>::new(
        Some(app.state.redis_client.conn.clone().into()),
        config,
    )
    .await
    .expect("session store");
    let board_api = ApiBuilder::new(Router::new())
        .register(
            job::QUEUE_NAME,
            job::verification_email::build_storage(&app.pg_pool, &app.state.settings),
        )
        .build();
    let (shutdown, shutdown_rx) = watch::channel(false);
    let router = backend::server::board_router(
        board_api,
        TracingBroadcaster::create(),
        AppState::clone(&app.state),
        session_store,
        EventStreamLimit {
            shutdown: shutdown_rx.clone(),
            max_lifetime,
        },
    );

    // cookie は host で決まり port を見ないので、API と同じ host の別のポートで待ち受ける
    let host = reqwest::Url::parse(&app.base_url)
        .expect("base url")
        .host_str()
        .expect("host")
        .to_owned();
    let listener = tokio::net::TcpListener::bind((host.as_str(), 0))
        .await
        .expect("bind");
    let url = format!(
        "http://{host}:{}",
        listener.local_addr().expect("addr").port()
    );
    let mut stop = shutdown_rx;
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = stop.wait_for(|stop| *stop).await;
        })
        .await
        .expect("serve");
    });
    Board {
        app,
        admin_id: admin.id,
        url,
        shutdown,
        server,
    }
}

impl Board {
    async fn events(&self) -> reqwest::Response {
        self.app
            .client()
            .get(format!("{}/api/v1/events", self.url))
            .send()
            .await
            .expect("connect events")
    }
}

/// 修正前は、SSE が 1 本繋がっているとサーバーの future が終わらない
#[tokio::test]
async fn board_event_stream_ends_on_shutdown() {
    let board = start_board(LONG_LIFETIME).await;
    let mut response = board.events().await;
    assert_eq!(response.status(), StatusCode::OK);
    // 応答が流れ始めてから止める
    let first = timeout(DEADLINE, response.chunk())
        .await
        .expect("first chunk in time")
        .expect("first chunk");
    assert!(first.is_some(), "stream ended before shutdown");

    board.shutdown.send(true).expect("send shutdown");
    timeout(DEADLINE, board.server)
        .await
        .expect("server did not finish while an event stream was open")
        .expect("server join");
}

/// 寿命で切れた後の繋ぎ直しは、管理者かどうかをもう一度見る
#[tokio::test]
async fn board_event_stream_ends_at_max_lifetime() {
    let board = start_board(Duration::from_millis(300)).await;
    let mut response = board.events().await;
    assert_eq!(response.status(), StatusCode::OK);
    timeout(DEADLINE, async {
        while response.chunk().await.expect("chunk").is_some() {}
    })
    .await
    .expect("event stream did not end at its lifetime");

    // 対照: 管理者のままなら繋ぎ直せる
    assert_eq!(board.events().await.status(), StatusCode::OK);

    board
        .app
        .state
        .db
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "UPDATE users SET is_admin = false WHERE id = $1",
            [board.admin_id.into()],
        ))
        .await
        .expect("revoke admin");
    assert_eq!(board.events().await.status(), StatusCode::FORBIDDEN);
}

/// 認証の層は変えず、SSE でない応答の本文は包まない
#[tokio::test]
async fn board_requires_admin_and_keeps_other_responses() {
    let board = start_board(Duration::from_millis(300)).await;

    let anonymous = reqwest::Client::new()
        .get(format!("{}/api/v1/events", board.url))
        .send()
        .await
        .expect("anonymous events");
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);

    let page = board
        .app
        .client()
        .get(format!("{}/", board.url))
        .send()
        .await
        .expect("board page");
    assert_eq!(page.status(), StatusCode::OK);
    let declared = page.content_length();
    // 寿命（300 ms）を過ぎてから読んでも、本文は最後まで届く
    tokio::time::sleep(Duration::from_millis(500)).await;
    let body = page.bytes().await.expect("board page body");
    assert!(!body.is_empty());
    if let Some(declared) = declared {
        assert_eq!(body.len() as u64, declared);
    }
}
