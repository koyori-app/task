use backend::{AppState, server::run, utils::smtp::SmtpClient};

// 起動時の panic も伏せるため、ランタイムを作る前にフックを置く（`#[tokio::main]` は本体より先にランタイムを作る）
fn main() -> Result<(), Box<dyn std::error::Error>> {
    backend::observability::install_panic_hook();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run_server())
}

async fn run_server() -> Result<(), Box<dyn std::error::Error>> {
    let settings = backend::settings::load_settings()?;
    backend::utils::drive::reject_legacy_quota_env().map_err(std::io::Error::other)?;
    let _guard = backend::observability::client_options(&settings)?.map(sentry::init);
    let db = sea_orm::Database::connect(&settings.database_url).await?;

    let smtp_client = SmtpClient::new(
        &settings.smtp_host,
        settings.smtp_port,
        &settings.smtp_username,
        &settings.smtp_password,
        &settings.smtp_from,
    )
     .map_err(|err| {
         std::io::Error::other(format!(
             "SMTP client initialization failed. If email is required in this environment, check smtp_host/smtp_port/smtp_username/smtp_password. Underlying error: {err}"
         ))
     })?;
    let redis_client = common::cache::redis::RedisConnection::new(&settings.redis_url);
    redis_client.ping().await?;

    let pg_pool = backend::server::setup_pool(&settings.database_url).await?;
    let verification_email_storage =
        backend::jobs::setup_verification_email_storage(&pg_pool, &settings).await?;
    let github_webhook_storage =
        backend::jobs::setup_github_webhook_storage(&pg_pool, &settings).await?;
    let github_issue_sync_storage =
        backend::jobs::setup_github_issue_sync_storage(&pg_pool, &settings).await?;
    let password_reset_email_storage =
        backend::jobs::setup_password_reset_email_storage(&pg_pool, &settings).await?;
    let already_registered_email_storage =
        backend::jobs::setup_already_registered_email_storage(&pg_pool, &settings).await?;
    let tenant_invitation_email_storage =
        backend::jobs::setup_tenant_invitation_email_storage(&pg_pool, &settings).await?;
    let review_summary_storage =
        backend::jobs::setup_review_summary_storage(&pg_pool, &settings).await?;

    let storage = backend::utils::storage::setup_storage().await.map_err(|e| {
        std::io::Error::other(format!(
            "storage backend initialization failed (STORAGE_BACKEND / S3_* / LOCAL_UPLOAD_DIR): {e}"
        ))
    })?;

    let drive_config = backend::utils::drive::DriveConfig::from_env();
    let oauth_settings = backend::utils::oauth::OAuthSettings::from_env()?
        .with_forgejo(settings.forgejo.as_ref())?;
    let http_client = backend::utils::http::create_http_client().map_err(|err| {
        std::io::Error::other(format!("HTTP client initialization failed: {err}"))
    })?;
    let webauthn = backend::utils::webauthn::build_webauthn(&settings).map_err(|e| {
        std::io::Error::other(format!(
            "WebAuthn initialization failed (email_verification_app_url / WEBAUTHN_RP_ID): {e}"
        ))
    })?;

    // 起動時: システム上限を超過しているテナントを警告ログに出力
    if let Some(system_max) = drive_config.system_max_bytes_opt() {
        use entity::tenants;
        use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
        let violators = tenants::Entity::find()
            .filter(tenants::Column::DriveQuotaBytes.gt(system_max))
            .all(&db)
            .await?;
        for t in violators {
            tracing::warn!(
                tenant_id = %t.id,
                quota_bytes = ?t.drive_quota_bytes,
                system_max_bytes = system_max,
                "tenant drive quota exceeds system_max — update tenant quota or raise DRIVE_SYSTEM_MAX_QUOTA_BYTES"
            );
        }
    }

    if let Some(ref email) = settings.bootstrap_admin_email {
        backend::utils::bootstrap_admin::bootstrap_admin_email(&db, email).await?;
    }

    let sse_hub = service::sse::SseHub::new(
        redis_client.clone(),
        service::sse::SseHubConfig::from_secs(
            settings.sse_pubsub_ping_interval_secs,
            settings.sse_pubsub_ping_timeout_secs,
        ),
    );
    let sse_limiter = service::sse::SseLimiter::new(settings.sse_max_connections_per_user);
    let state = AppState {
        settings,
        db: db.clone().into(),
        pg_pool: pg_pool.clone().into(),
        redis_client,
        smtp_client,
        verification_email_storage,
        github_webhook_storage,
        github_issue_sync_storage,
        password_reset_email_storage,
        already_registered_email_storage,
        tenant_invitation_email_storage,
        review_summary_storage,
        storage,
        drive_config,
        oauth_settings,
        http_client,
        webauthn,
        sse_hub,
        sse_limiter,
    };
    run(state, db, pg_pool).await?;

    Ok(())
}
