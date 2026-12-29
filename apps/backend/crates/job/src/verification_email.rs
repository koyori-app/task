//! 認証メール送信ジョブ（Apalis + PostgreSQL）

use std::sync::Arc;
use std::time::Duration;

use apalis::prelude::{BoxDynError, Data, TaskId, TaskSink};
use apalis_postgres::{Config, PgPool, PostgresStorage};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use common::settings::Settings;
use service::auth::generate_email_verification_token;
use service::{email_verification, verification_email_delivery};

use crate::JobState;

pub const QUEUE_NAME: &str = "verification_email";

/// 認証メール送信ワーカーが処理する Apalis ジョブペイロード（トークンは Redis のみに保持）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationEmailJob {
    /// 認証対象ユーザーの ID。
    pub user_id: Uuid,
    /// 送信先メールアドレス（正規化済みを想定）。
    pub email: String,
}

impl VerificationEmailJob {
    pub fn new(user_id: Uuid, email: String) -> Self {
        Self { user_id, email }
    }
}

pub type VerificationEmailStorage = crate::JobStorage<VerificationEmailJob>;

pub fn build_storage(pool: &PgPool, _settings: &Settings) -> PostgresStorage<VerificationEmailJob> {
    PostgresStorage::new(pool).with_config(Config::default().queue(QUEUE_NAME))
}

/// ワーカーが使う backend。INSERT の通知（LISTEN）と、取りこぼしを拾う定期の poll を併用する。
/// ワーカーの世代ごとに作り直す（通知の接続は世代ごとに張る）。
pub fn worker_backend(
    storage: &PostgresStorage<VerificationEmailJob>,
) -> crate::WorkerBackend<VerificationEmailJob> {
    crate::worker_backend(storage, Duration::from_secs(2))
}

pub async fn setup(
    pool: &PgPool,
    settings: &Settings,
) -> Result<Arc<VerificationEmailStorage>, anyhow::Error> {
    PostgresStorage::setup(pool).await?;
    Ok(Arc::new(crate::JobStorage(build_storage(pool, settings))))
}

pub async fn enqueue(
    storage: &VerificationEmailStorage,
    job: VerificationEmailJob,
) -> Result<(), anyhow::Error> {
    let mut storage = storage.0.clone();
    storage
        .push_task(crate::new_task(job))
        .await
        .map_err(|e| anyhow::anyhow!("push verification email job: {e}"))?;
    Ok(())
}

/// 認証メールジョブを処理する（トークン生成 → Redis に保存 → SMTP 送信）。
///
/// トークンはワーカー内で生成し、Redis のみに保持する。世代はタスク ID（ULID）から取る、
/// ジョブを積んだ時刻で、試行をまたいで変わらない。再送などでより新しい世代が既に Redis にある
/// 場合はトークン保存と送信をスキップし、古いジョブの遅れた試行が最新リンクを無効化しないようにする。
///
/// # Arguments
/// * `job` - 送信対象のユーザー ID・メールアドレス
/// * `task_id` - ジョブのタスク ID
/// * `state` - DB / Redis / SMTP などを含むアプリ状態
///
/// # Returns
/// * `Ok(())` - 送信成功、または世代が古くてスキップした場合（いずれもジョブ成功扱い）
///
/// # Errors
/// * Redis・SMTP など下位処理の失敗（Apalis がリトライする）
pub async fn process(
    job: VerificationEmailJob,
    task_id: TaskId,
    state: Data<JobState>,
) -> Result<(), BoxDynError> {
    let token = generate_email_verification_token();
    let issued_at = crate::enqueued_at_ms(&task_id)?;
    let stored = email_verification::store_token(
        &state.redis_client,
        job.user_id,
        &token,
        issued_at,
        &task_id.to_string(),
    )
    .await?;
    if !stored {
        // 再送などでより新しい世代が既に Redis にある。旧ジョブの試行は送信しない。
        return Ok(());
    }
    verification_email_delivery::send_verification_email(
        &state.smtp_client,
        &job.email,
        &state.settings,
        &token,
    )
    .await?;
    Ok(())
}

pub fn worker_concurrency(settings: &Settings) -> usize {
    settings.verification_email_worker_concurrency.max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ジョブペイロードは Postgres の apalis.jobs に平文で永続化されるため、
    /// 認証トークン等の機微情報を含めてはならない。型定義から `token` /
    /// `issued_at` を排除したこと（トークンは Redis のみに保持）の回帰ガード。
    /// フィールド追加でこのテストが落ちた場合は、機微情報でないことを
    /// 確認したうえで期待キー集合を更新すること。
    #[test]
    fn payload_contains_no_sensitive_fields() {
        let job = VerificationEmailJob::new(Uuid::new_v4(), "user@example.com".into());
        let value = serde_json::to_value(&job).expect("serialize job");
        let mut keys: Vec<&str> = value
            .as_object()
            .expect("payload is a JSON object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["email", "user_id"]);
    }
}
