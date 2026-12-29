use apalis::layers::WorkerBuilderExt;
use apalis::prelude::WorkerBuilder;
use apalis_board::axum::{
    framework::{ApiBuilder, RegisterRoute},
    sse::{TracingBroadcaster, TracingSubscriber},
    ui::ServeUI,
};
use axum::{
    Extension, Router,
    http::{HeaderName, HeaderValue, Method},
    middleware,
    response::Redirect,
    routing::get,
};
use axum_session::{SameSite, SessionConfig, SessionLayer, SessionStore};
use axum_session_redispool::SessionRedisPool;
use sea_orm::{DatabaseConnection, sqlx::PgPool};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use tower_http::cors::{AllowHeaders, CorsLayer};
use tracing::{info, warn};
use tracing_subscriber::{Layer, layer::SubscriberExt, util::SubscriberInitExt};
use utoipa_scalar::{Scalar, Servable};

use crate::observability;
use handler::AppState;
use handler::middlewares::event_stream_shutdown::EventStreamLimit;
use handler::middlewares::logging::logging_middleware;
use job::{
    JobState,
    already_registered_email::{self, QUEUE_NAME as ALREADY_REGISTERED_QUEUE},
    apalis_job_retention, deadline_soon, forge_webhook_retention,
    github_issue_sync::{self, QUEUE_NAME as GITHUB_ISSUE_SYNC_QUEUE},
    github_webhook::{self, QUEUE_NAME as GITHUB_WEBHOOK_QUEUE},
    notification_email, notification_retention,
    password_reset_email::{self, QUEUE_NAME as PW_RESET_QUEUE},
    review_summary::{self, QUEUE_NAME as REVIEW_SUMMARY_QUEUE},
    supervise::supervise,
    tenant_invitation_email::{self, QUEUE_NAME as TENANT_INVITATION_QUEUE},
    tenant_invitation_retention,
    verification_email::{self, QUEUE_NAME},
    webhook_delivery,
};

/// ログインのセッションの設定。本番だけ Secure と SameSite=None にする。署名の鍵と DB の暗号の鍵は
/// 据えない（既定のまま）ので、cookie は素の id で、Redis の値は素の JSON になる。
pub fn session_config(is_prod: bool) -> SessionConfig {
    SessionConfig::default()
        .with_secure(is_prod)
        .with_cookie_same_site(if is_prod {
            SameSite::None
        } else {
            SameSite::Lax
        })
}

/// ジョブ管理画面の `/events` を繋ぎ続けられる長さ。切れた後の繋ぎ直しで管理者かどうかを見直す
pub const BOARD_EVENT_STREAM_LIFETIME: Duration = Duration::from_secs(5 * 60);

/// ジョブ管理画面（apalis-board）の Router を組む。
///
/// apalis-board の UI はビルド時に API=/api/v1・静的ファイル=/ 直下を前提とする。
/// /jobs にネストすると JS/WASM が 404 になり真っ白になる。
/// ジョブペイロード（メール認証トークン・メールアドレス）と SSE ログを露出するため、
/// board 系ルートはすべて管理者セッション必須。board API は再試行等の状態変更を持ち
/// 公開 API と同じ SameSite=None セッション Cookie で認証するため、CSRF 検査も api と同様に通す。
/// ログの SSE は終わらない応答なので、停止の合図と寿命で閉じる（`event_streams`）。
pub fn board_router(
    board_api: Router,
    broadcaster: Arc<Mutex<TracingBroadcaster>>,
    state: AppState,
    session_store: SessionStore<SessionRedisPool>,
    event_streams: EventStreamLimit,
) -> Router {
    Router::new()
        .nest("/api/v1", board_api)
        .route("/jobs", get(|| async { Redirect::permanent("/") }))
        .route("/jobs/", get(|| async { Redirect::permanent("/") }))
        .fallback_service(ServeUI::new())
        .layer(Extension(broadcaster))
        .layer(middleware::from_fn_with_state(
            event_streams,
            handler::middlewares::event_stream_shutdown::end_event_streams,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            handler::middlewares::admin_gate::require_admin_session,
        ))
        .layer(middleware::from_fn_with_state(
            state,
            handler::middlewares::csrf::csrf_origin_check,
        ))
        .layer(SessionLayer::new(session_store))
}

/// apalis 用の接続プールを作る。
pub async fn setup_pool(database_url: &str) -> Result<PgPool, sea_orm::sqlx::Error> {
    // 通常時の予算: ワーカー 7 本の LISTEN が 1 本ずつ常時占有し、残り 9 本を heartbeat・poll・
    // 孤児回収・ハンドラーからの投入が共有する。世代交代中は旧リスナーの接続が UNLISTEN まで残る
    sea_orm::sqlx::postgres::PgPoolOptions::new()
        .max_connections(16)
        .connect(database_url)
        .await
}

/// `db` と `pg_pool` は `state` が包んで持つものと同じ接続。ワーカーと apalis-board は生の接続で組む
/// （`AppState` からは取り出せない）。
pub async fn run(
    state: AppState,
    db: DatabaseConnection,
    pg_pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let log_filter = tracing_subscriber::EnvFilter::new(
        std::env::var("RUST_LOG").unwrap_or_else(|_| "info,sqlx=warn".into()),
    );

    let broadcaster = TracingBroadcaster::create();
    let board_tracing = TracingSubscriber::new(&broadcaster)
        .layer()
        .with_filter(log_filter.clone());

    tracing_subscriber::registry()
        .with(log_filter)
        .with(tracing_subscriber::fmt::layer())
        .with(board_tracing)
        .with(observability::tracing_layer())
        .init();

    let is_prod = std::env::var("RUST_ENV").unwrap_or_default() == "production";
    let settings = &state.settings;
    let addr = settings.listen_addr.clone();

    let session_store = SessionStore::<SessionRedisPool>::new(
        Some(state.redis_client.conn.clone().into()),
        session_config(is_prod),
    )
    .await?;

    let (router, mut openapi) = utoipa_axum::router::OpenApiRouter::new()
        .merge(handler::routes::create_routes())
        .split_for_parts();

    handler::openapi::register_schemas(&mut openapi);

    let cors = CorsLayer::new()
        .allow_origin(settings.allow_origin.parse::<HeaderValue>()?)
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
        ])
        .allow_headers(AllowHeaders::mirror_request())
        .expose_headers([
            HeaderName::from_static("x-next-cursor"),
            HeaderName::from_static("x-public-attachments"),
            HeaderName::from_static("x-public-reviews"),
            HeaderName::from_static("retry-after"),
        ])
        .allow_credentials(true);

    let email_storage = verification_email::build_storage(&pg_pool, settings);
    let board_api = ApiBuilder::new(Router::new())
        .register(QUEUE_NAME, email_storage)
        .build();

    // ワーカーには AppState 全体ではなく、実際に使う依存だけを渡す（job → handler の循環回避）。
    let job_state = JobState {
        settings: state.settings.clone(),
        db: db.clone(),
        redis_client: state.redis_client.clone(),
        smtp_client: state.smtp_client.clone(),
        http_client: state.http_client.clone(),
        review_summary_storage: state.review_summary_storage.clone(),
        github_issue_sync_storage: state.github_issue_sync_storage.clone(),
        pg_pool: state.pg_pool.clone(),
        oauth_settings: state.oauth_settings.clone(),
    };

    // 各ワーカーは監督ループの下で動かし、heartbeat の失敗などで終了したら世代を作り直す
    // （job::supervise）。
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let email_worker_storage = verification_email::build_storage(&pg_pool, settings);
    let email_worker_state = job_state.clone();
    let email_worker_concurrency = verification_email::worker_concurrency(settings);
    let retry_pool = pg_pool.clone();
    let email_worker = tokio::spawn(supervise(
        format!("{QUEUE_NAME}-worker"),
        move |ctx| {
            let worker = job::worker::with_job_layers(
                WorkerBuilder::new(ctx)
                    .backend(verification_email::worker_backend(&email_worker_storage))
                    .concurrency(email_worker_concurrency),
                QUEUE_NAME,
                job::RetryDelayLayer::new(retry_pool.clone()),
                email_worker_state.clone(),
            )
            .build(verification_email::process);
            Box::pin(async move { worker.run().await })
        },
        shutdown_rx.clone(),
    ));

    let pw_reset_worker_storage = password_reset_email::build_storage(&pg_pool, settings);
    let pw_reset_worker_state = job_state.clone();
    let pw_reset_worker_concurrency = password_reset_email::worker_concurrency(settings);
    let retry_pool = pg_pool.clone();
    let pw_reset_worker = tokio::spawn(supervise(
        format!("{PW_RESET_QUEUE}-worker"),
        move |ctx| {
            let worker = job::worker::with_job_layers(
                WorkerBuilder::new(ctx)
                    .backend(password_reset_email::worker_backend(
                        &pw_reset_worker_storage,
                    ))
                    .concurrency(pw_reset_worker_concurrency),
                PW_RESET_QUEUE,
                job::RetryDelayLayer::new(retry_pool.clone()),
                pw_reset_worker_state.clone(),
            )
            .build(password_reset_email::process);
            Box::pin(async move { worker.run().await })
        },
        shutdown_rx.clone(),
    ));

    let already_registered_worker_storage =
        already_registered_email::build_storage(&pg_pool, settings);
    let already_registered_worker_state = job_state.clone();
    let already_registered_worker_concurrency =
        already_registered_email::worker_concurrency(settings);
    let retry_pool = pg_pool.clone();
    let already_registered_worker = tokio::spawn(supervise(
        format!("{ALREADY_REGISTERED_QUEUE}-worker"),
        move |ctx| {
            let worker = job::worker::with_job_layers(
                WorkerBuilder::new(ctx)
                    .backend(already_registered_email::worker_backend(
                        &already_registered_worker_storage,
                    ))
                    .concurrency(already_registered_worker_concurrency),
                ALREADY_REGISTERED_QUEUE,
                job::RetryDelayLayer::new(retry_pool.clone()),
                already_registered_worker_state.clone(),
            )
            .build(already_registered_email::process);
            Box::pin(async move { worker.run().await })
        },
        shutdown_rx.clone(),
    ));

    let tenant_invitation_worker_storage =
        tenant_invitation_email::build_storage(&pg_pool, settings);
    let tenant_invitation_worker_state = job_state.clone();
    let retry_pool = pg_pool.clone();
    let tenant_invitation_worker = tokio::spawn(supervise(
        format!("{TENANT_INVITATION_QUEUE}-worker"),
        move |ctx| {
            let worker = job::worker::with_job_layers(
                WorkerBuilder::new(ctx).backend(tenant_invitation_email::worker_backend(
                    &tenant_invitation_worker_storage,
                )),
                TENANT_INVITATION_QUEUE,
                job::RetryDelayLayer::new(retry_pool.clone()),
                tenant_invitation_worker_state.clone(),
            )
            .build(tenant_invitation_email::process);
            Box::pin(async move { worker.run().await })
        },
        shutdown_rx.clone(),
    ));

    let github_worker_storage = github_webhook::build_storage(&pg_pool, settings);
    let github_worker_state = job_state.clone();
    let github_worker_concurrency = github_webhook::worker_concurrency(settings);
    let retry_pool = pg_pool.clone();
    let github_worker = tokio::spawn(supervise(
        format!("{GITHUB_WEBHOOK_QUEUE}-worker"),
        move |ctx| {
            let worker = job::worker::with_job_layers(
                WorkerBuilder::new(ctx)
                    .backend(github_webhook::worker_backend(&github_worker_storage))
                    .concurrency(github_worker_concurrency),
                GITHUB_WEBHOOK_QUEUE,
                job::RetryDelayLayer::new(retry_pool.clone()),
                github_worker_state.clone(),
            )
            .build(github_webhook::process);
            Box::pin(async move { worker.run().await })
        },
        shutdown_rx.clone(),
    ));

    let review_summary_worker_storage = review_summary::build_storage(&pg_pool, settings);
    let review_summary_worker_state = job_state.clone();
    let review_summary_worker_concurrency = review_summary::worker_concurrency(settings);
    let retry_pool = pg_pool.clone();
    let review_summary_worker = tokio::spawn(supervise(
        format!("{REVIEW_SUMMARY_QUEUE}-worker"),
        move |ctx| {
            let worker = job::worker::with_job_layers(
                WorkerBuilder::new(ctx)
                    .backend(review_summary::worker_backend(
                        &review_summary_worker_storage,
                    ))
                    .concurrency(review_summary_worker_concurrency),
                REVIEW_SUMMARY_QUEUE,
                job::RetryDelayLayer::new(retry_pool.clone()),
                review_summary_worker_state.clone(),
            )
            .build(review_summary::process);
            Box::pin(async move { worker.run().await })
        },
        shutdown_rx.clone(),
    ));

    let job_state_for_sweeper = job_state.clone();
    let issue_sync_worker_storage = github_issue_sync::build_storage(&pg_pool, settings);
    let issue_sync_worker_state = job_state;
    let issue_sync_worker_concurrency = github_issue_sync::worker_concurrency(settings);
    let retry_pool = pg_pool.clone();
    let issue_sync_worker = tokio::spawn(supervise(
        format!("{GITHUB_ISSUE_SYNC_QUEUE}-worker"),
        move |ctx| {
            let worker = job::worker::with_job_layers(
                WorkerBuilder::new(ctx)
                    .backend(github_issue_sync::worker_backend(
                        &issue_sync_worker_storage,
                    ))
                    .concurrency(issue_sync_worker_concurrency),
                GITHUB_ISSUE_SYNC_QUEUE,
                job::RetryDelayLayer::new(retry_pool.clone()),
                issue_sync_worker_state.clone(),
            )
            .build(github_issue_sync::process);
            Box::pin(async move { worker.run().await })
        },
        shutdown_rx.clone(),
    ));

    // 書き戻し要求（pending_push）の取りこぼしを定期的に拾い直す。
    // タスク更新後のジョブ登録が失敗しても、要求は DB に残っているのでここで回収する。
    let sweep_db = db.clone();
    let sweep_storage = state.github_issue_sync_storage.clone();
    let sweep_settings = state.settings.clone();
    let mut sweep_shutdown = shutdown_rx.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(
            github_issue_sync::SWEEP_INTERVAL_SECS,
        ));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = interval.tick() => {
                    let tick = github_issue_sync::sweep_pending(&sweep_db, &sweep_storage, &sweep_settings);
                    match job::supervise::catch_tick("github_issue_push_sweep", tick).await {
                        Some(Ok(0)) | None => {}
                        Some(Ok(n)) => info!(count = n, "github issue push sweep re-enqueued"),
                        Some(Err(e)) => warn!(error = %e, "github issue push sweep failed"),
                    }
                }
                _ = sweep_shutdown.changed() => break,
            }
        }
    });

    // 通知メールの掃き出し。通知の行が outbox なので、ジョブの投入ではなく
    // 定期的に「メール待ち」の行を拾って送る（job::notification_email）。
    tokio::spawn(notification_email::run_sweeper(
        job_state_for_sweeper.clone(),
        shutdown_rx.clone(),
    ));

    // 索引の無い Markdown ファイルの本文を読んで節の索引を作る（service::drive_sections）。起動時に 1 回
    let backfill_db = db;
    let backfill_storage = state.storage.clone();
    let mut backfill_shutdown = shutdown_rx.clone();
    tokio::spawn(async move {
        tokio::select! {
            result = service::drive_sections::backfill_missing(&backfill_db, backfill_storage.as_ref()) => match result {
                Ok(report) if report.indexed == 0 && report.failed == 0 => {}
                Ok(report) => info!(
                    indexed = report.indexed,
                    skipped = report.skipped,
                    failed = report.failed,
                    "drive section index backfilled"
                ),
                Err(e) => warn!(error = %e, "drive section index backfill failed"),
            },
            _ = backfill_shutdown.changed() => {}
        }
    });

    // 保持期間を過ぎた通知の掃除（job::notification_retention）。1 日 1 回、起動直後にも走る
    tokio::spawn(notification_retention::run_sweeper(
        job_state_for_sweeper.clone(),
        shutdown_rx.clone(),
    ));

    // 保持期間（30 日）を過ぎた Forge Webhook 受信記録の掃除（job::forge_webhook_retention）。
    // 1 日 1 回、起動直後にも走る
    tokio::spawn(forge_webhook_retention::run_sweeper(
        job_state_for_sweeper.clone(),
        shutdown_rx.clone(),
    ));

    // 期限切れから 30 日を過ぎた招待とメンバー宛ての招待の掃除（job::tenant_invitation_retention）。
    // 1 日 1 回、起動直後にも走る
    tokio::spawn(tenant_invitation_retention::run_sweeper(
        job_state_for_sweeper.clone(),
        shutdown_rx.clone(),
    ));

    // 保持期間（完了 7 日、打ち切りと失敗 30 日）を過ぎたジョブの行の掃除（job::apalis_job_retention）。
    // 1 日 1 回、起動直後にも走る
    tokio::spawn(apalis_job_retention::run_sweeper(
        job_state_for_sweeper.clone(),
        shutdown_rx.clone(),
    ));

    // 期限の近いタスクの通知（job::deadline_soon）。15 分ごと、起動直後にも走る
    tokio::spawn(deadline_soon::run_sweeper(
        job_state_for_sweeper.clone(),
        shutdown_rx.clone(),
    ));

    // Webhook の配信。配信の行が outbox なので、同じく定期的に期限の来た行を拾って送る
    // （job::webhook_delivery）。90 日より古い履歴の掃除もこのループが行う。
    tokio::spawn(webhook_delivery::run_sweeper(
        job_state_for_sweeper,
        shutdown_rx.clone(),
    ));

    let api_inner = router
        .merge(Scalar::with_url("/scalar", openapi.clone()))
        .with_state(state.clone())
        // タスク変更の発行レイヤーと SSE の終了に使う
        .layer(Extension(state.redis_client.clone()))
        .layer(Extension(shutdown_rx.clone()))
        .layer(cors)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            handler::middlewares::csrf::csrf_origin_check,
        ))
        .layer(middleware::from_fn(logging_middleware))
        .layer(SessionLayer::new(session_store.clone()));
    // `/mcp` は Bearer 必須で Cookie を見ないので、CORS・CSRF・セッションの外に足す。
    // ツールは `api_inner` を内向きに呼び直すので、Sentry の追跡は外側の 1 回だけになる
    let api = observability::with_request_tracking(handler::mcp::mount(api_inner, state.clone()));

    let board = board_router(
        board_api,
        broadcaster,
        state,
        session_store,
        EventStreamLimit {
            shutdown: shutdown_rx.clone(),
            max_lifetime: BOARD_EVENT_STREAM_LIFETIME,
        },
    );

    let app = Router::new().merge(api).merge(board);

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    info!("Listening on http://{addr}");
    info!("Apalis board: http://{addr}/");

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown_signal_inner().await;
        let _ = shutdown_tx.send(true);
        info!("shutting down HTTP server; Apalis workers finishing in-flight jobs");
    })
    .await?;

    for handle in [
        email_worker,
        pw_reset_worker,
        already_registered_worker,
        tenant_invitation_worker,
        github_worker,
        review_summary_worker,
        issue_sync_worker,
    ] {
        if let Err(e) = handle.await {
            // `JoinError` を書式化すると panic の文言が出る
            warn!(
                "apalis worker supervisor join error: {}",
                service::join_error::join_error_cause(&e)
            );
        }
    }
    info!("apalis workers stopped");

    Ok(())
}

async fn shutdown_signal_inner() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};

        let mut sigterm =
            signal(SignalKind::terminate()).expect("failed to install SIGTERM handler");
        sigterm.recv().await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => warn!("received Ctrl+C"),
        () = terminate => warn!("received SIGTERM"),
    }
}
