//! HTTP ハンドラー層: axum ハンドラー・ルーティング・抽出器・ミドルウェア
//! （旧 backend 直下、#151 Phase 4）。

use std::sync::Arc;

use common::cache::redis::RedisConnection;
use common::settings::Settings;
use job::{
    AlreadyRegisteredEmailStorage, GithubIssueSyncStorage, GithubWebhookStorage, JobPool,
    PasswordResetEmailStorage, ReviewSummaryStorage, TenantInvitationEmailStorage,
    VerificationEmailStorage,
};
use service::{
    DbHandle, drive::DriveConfig, oauth::OAuthSettings, smtp::SmtpClient, storage::StorageBackend,
};
use webauthn_rs::prelude::Webauthn;

// 旧 crate::error / crate::settings パス互換のための再公開。
pub use common::{error, settings};

pub mod auth_helpers;
pub mod client_ip;
#[cfg(test)]
mod db_guard;
pub mod extractors;
pub mod handlers;
pub mod mcp;
pub mod middlewares;
pub mod openapi;
pub mod routes;

#[derive(Clone)]
pub struct AppState {
    pub settings: Settings,
    /// service / job へ渡すだけの不透明な接続。handler から SQL は発行できない
    pub db: DbHandle,
    pub pg_pool: JobPool,
    pub redis_client: RedisConnection,
    pub smtp_client: SmtpClient,
    pub verification_email_storage: Arc<VerificationEmailStorage>,
    pub github_webhook_storage: Arc<GithubWebhookStorage>,
    pub github_issue_sync_storage: Arc<GithubIssueSyncStorage>,
    pub password_reset_email_storage: Arc<PasswordResetEmailStorage>,
    pub already_registered_email_storage: Arc<AlreadyRegisteredEmailStorage>,
    pub tenant_invitation_email_storage: Arc<TenantInvitationEmailStorage>,
    pub review_summary_storage: Arc<ReviewSummaryStorage>,
    pub storage: Arc<dyn StorageBackend>,
    pub drive_config: DriveConfig,
    pub oauth_settings: OAuthSettings,
    pub http_client: reqwest::Client,
    pub webauthn: Arc<Webauthn>,
    /// SSE の Redis の購読を process で共有する口
    pub sse_hub: service::sse::SseHub,
    /// 利用者ごとの SSE の同時接続の上限
    pub sse_limiter: service::sse::SseLimiter,
}
