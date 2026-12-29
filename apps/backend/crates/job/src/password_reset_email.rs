use std::sync::Arc;
use std::time::Duration;

use apalis::prelude::{BoxDynError, Data, TaskId, TaskSink};
use apalis_postgres::{Config, PgPool, PostgresStorage};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use common::settings::Settings;
use service::auth::generate_email_verification_token;
use service::{password_reset, password_reset_email_delivery, password_reset_log};

use crate::JobState;

pub const QUEUE_NAME: &str = "password_reset_email";

/// パスワードリセットメール送信ジョブ（トークンは Redis のみに保持）。
#[derive(Clone, Serialize, Deserialize)]
pub struct PasswordResetEmailJob {
    pub user_id: Uuid,
    pub email: String,
}

impl PasswordResetEmailJob {
    pub fn new(user_id: Uuid, email: String) -> Self {
        Self { user_id, email }
    }
}

pub type PasswordResetEmailStorage = crate::JobStorage<PasswordResetEmailJob>;

pub fn build_storage(
    pool: &PgPool,
    _settings: &Settings,
) -> PostgresStorage<PasswordResetEmailJob> {
    PostgresStorage::new(pool).with_config(Config::default().queue(QUEUE_NAME))
}

/// ワーカーが使う backend。INSERT の通知（LISTEN）と、取りこぼしを拾う定期の poll を併用する。
/// ワーカーの世代ごとに作り直す（通知の接続は世代ごとに張る）。
pub fn worker_backend(
    storage: &PostgresStorage<PasswordResetEmailJob>,
) -> crate::WorkerBackend<PasswordResetEmailJob> {
    crate::worker_backend(storage, Duration::from_secs(2))
}

pub async fn setup(
    pool: &PgPool,
    settings: &Settings,
) -> Result<Arc<PasswordResetEmailStorage>, anyhow::Error> {
    PostgresStorage::setup(pool).await?;
    Ok(Arc::new(crate::JobStorage(build_storage(pool, settings))))
}

pub async fn enqueue(
    storage: &PasswordResetEmailStorage,
    job: PasswordResetEmailJob,
) -> Result<(), anyhow::Error> {
    let mut storage = storage.0.clone();
    storage
        .push_task(crate::new_task(job))
        .await
        .map_err(|e| anyhow::anyhow!("push password reset job: {e}"))
}

/// リセットメールのジョブを処理する（トークン生成 → Redis に保存 → SMTP 送信）。
///
/// 世代はタスク ID から取る、ジョブを積んだ時刻（[`crate::verification_email::process`] と同じ）。
/// より新しいジョブか管理者の発行のトークンが既にあれば、保存も送信もせずに成功で終える。
pub async fn process(
    job: PasswordResetEmailJob,
    task_id: TaskId,
    state: Data<JobState>,
) -> Result<(), BoxDynError> {
    let token = generate_email_verification_token();
    let stored = password_reset::store_token_at(
        &state.redis_client,
        job.user_id,
        &token,
        crate::enqueued_at_ms(&task_id)?,
        &task_id.to_string(),
    )
    .await?;
    if !stored {
        return Ok(());
    }
    password_reset_email_delivery::send_password_reset_email(
        &state.smtp_client,
        &job.email,
        &state.settings,
        &token,
    )
    .await?;
    password_reset_log::email_sent(job.user_id);
    Ok(())
}

pub fn worker_concurrency(settings: &Settings) -> usize {
    settings.password_reset_worker_concurrency.max(1)
}
