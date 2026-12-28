//! Apalis バックグラウンドジョブ

pub mod already_registered_email;
pub mod apalis_job_retention;
pub mod deadline_soon;
pub mod failure_report;
pub mod forge_webhook_retention;
pub mod github_issue_sync;
pub mod github_webhook;
pub mod notification_email;
pub mod notification_retention;
pub mod password_reset_email;
pub mod review_summary;
pub mod supervise;
pub mod tenant_invitation_email;
pub mod verification_email;
pub mod webhook_delivery;
pub mod worker;

use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use apalis::layers::retry::{Policy, RetryPolicy};
use apalis::prelude::{
    Backend, BackendExt, BackoffConfig, PollWith, Strategy, Task, TaskBuilder, WorkerContext,
};
use apalis_core::backend::{BackendConfig, WireFormatBackend};
use apalis_postgres::{Config, PgPool, PostgresStorage, Pubsub};

use common::settings::Settings;

pub use already_registered_email::{AlreadyRegisteredEmailJob, AlreadyRegisteredEmailStorage};
pub use github_issue_sync::{GithubIssueSyncJob, GithubIssueSyncStorage};
pub use github_webhook::{GithubWebhookJob, GithubWebhookStorage};
pub use password_reset_email::{PasswordResetEmailJob, PasswordResetEmailStorage};
pub use review_summary::{ReviewSummaryJob, ReviewSummaryStorage};
pub use tenant_invitation_email::{TenantInvitationEmailJob, TenantInvitationEmailStorage};
pub use verification_email::{QUEUE_NAME, VerificationEmailJob, VerificationEmailStorage};

/// `AppState` が持つ apalis 用の接続プール。job の関数へ渡すことだけができる。
///
/// `PgPool` は `begin_with` で任意の SQL を発行できるので、中のプールを取り出す口は作らない。
///
/// ```
/// fn wrap(pool: apalis_postgres::PgPool) -> job::JobPool {
///     pool.into()
/// }
/// ```
///
/// ```compile_fail
/// fn raw(pool: &job::JobPool) -> &apalis_postgres::PgPool {
///     pool
/// }
/// ```
///
/// ```compile_fail
/// fn raw(pool: &job::JobPool) -> &apalis_postgres::PgPool {
///     &pool.0
/// }
/// ```
#[derive(Clone)]
pub struct JobPool(pub(crate) PgPool);

impl From<PgPool> for JobPool {
    fn from(pool: PgPool) -> Self {
        Self(pool)
    }
}

/// `AppState` が持つジョブの投入先。job の `enqueue` へ渡すことだけができる。
///
/// `PostgresStorage` は `pool()` で [`JobPool`] の中身と同じプールを返すので、同じく包む。
/// ワーカーと apalis-board には、生のプールから `build_storage` で組んだものを渡す。
///
/// ```
/// fn same(storage: &job::JobStorage<job::VerificationEmailJob>) -> &job::VerificationEmailStorage {
///     storage
/// }
/// ```
///
/// ```compile_fail
/// type Raw = apalis_postgres::PostgresStorage<job::VerificationEmailJob>;
/// fn raw(storage: &job::VerificationEmailStorage) -> &Raw {
///     storage
/// }
/// ```
///
/// ```compile_fail
/// type Raw = apalis_postgres::PostgresStorage<job::VerificationEmailJob>;
/// fn raw(storage: &job::VerificationEmailStorage) -> &Raw {
///     &storage.0
/// }
/// ```
pub struct JobStorage<T>(pub(crate) PostgresStorage<T>);

/// ワーカーが必要とする依存の束。
/// AppState（handler クレート）を受け取ると job → handler の循環になるため、
/// ワーカーは実際に使う要素だけをここから受け取る。
#[derive(Clone)]
pub struct JobState {
    pub settings: Settings,
    pub db: sea_orm::DatabaseConnection,
    pub redis_client: common::cache::redis::RedisConnection,
    pub smtp_client: service::smtp::SmtpClient,
    pub http_client: reqwest::Client,
    /// 要約更新ジョブが、自分の番でなかったときに積み直すために持つ。
    /// ワーカーへ `AppState` を渡すと job → handler の循環になるので、
    /// 必要な依存はここに足す
    pub review_summary_storage: Arc<review_summary::ReviewSummaryStorage>,
    /// マージでタスクを自動完了したとき、取り込み元 Issue への書き戻しを積むために持つ
    pub github_issue_sync_storage: Arc<github_issue_sync::GithubIssueSyncStorage>,
    /// 切り詰められた push の続きのジョブを、投入の鍵（受信記録）と同じトランザクションで
    /// 積むために持つ。storage 経由では別接続になり、鍵とジョブが一緒に確定しない。
    pub pg_pool: JobPool,
    /// 利用者の連携トークン（`oauth_connections`）を復号・更新するための設定。
    /// 要約ジョブがレビュワー本人の名義で PR を Approve するのに使う
    pub oauth_settings: service::oauth::OAuthSettings,
}

/// 積むジョブの最大試行回数。apalis-postgres 1.0.0-rc.8 までの既定（5）に合わせる。
/// 1.0.0-rc.9 以降の既定は 25 で、積む側が決めなければ、リトライの上限が 5 倍になる。
/// 使い切った後の行は `Failed` のまま残る（rc.8 までは `Killed`）。
pub const DEFAULT_MAX_ATTEMPTS: usize = 5;

/// ジョブを積む `Task`。最大試行回数を [`DEFAULT_MAX_ATTEMPTS`] に決める。
pub fn new_task<Args>(args: Args) -> Task<Args> {
    TaskBuilder::new(args)
        .max_attempts(DEFAULT_MAX_ATTEMPTS)
        .build()
}

/// [`new_task`] の、実行を `delay` だけ後ろへずらす版。
pub fn new_task_after<Args>(args: Args, delay: Duration) -> Task<Args> {
    TaskBuilder::new(args)
        .max_attempts(DEFAULT_MAX_ATTEMPTS)
        .run_after(delay)
        .build()
}

/// `max_attempts` を試行の上限として守る再試行の方針。
///
/// apalis 1.x の `max_attempts` は、DB から行を取り直す条件にしか使われない。`RetryPolicy` は
/// これを見ず、1.0.0-rc.8 までの「各試行の後に上限へ達した行を Killed にして止める」処理も無い。
/// 包まなければ、`retries(n)` の n が許す回数（n + 1 回）まで、上限を越えて走る。
/// 失敗した試行の番号が `max_attempts` に達したら、内側の方針に関わらず再試行しない。
#[derive(Clone, Debug)]
pub struct AttemptLimit<P>(P);

impl<P, T, Res, Err> Policy<Task<T>, Res, Err> for AttemptLimit<P>
where
    P: Policy<Task<T>, Res, Err>,
{
    type Future = P::Future;

    fn retry(&mut self, req: &mut Task<T>, result: &mut Result<Res, Err>) -> Option<Self::Future> {
        let max_attempts = req.ctx().max_attempts().unwrap_or(DEFAULT_MAX_ATTEMPTS);
        if result.is_err() && max_attempts <= req.attempt() {
            return None;
        }
        self.0.retry(req, result)
    }

    fn clone_request(&mut self, req: &Task<T>) -> Option<Task<T>> {
        self.0.clone_request(req)
    }
}

/// 失敗した試行を、`max_attempts` に達するまで続けて再試行する。
pub fn retry_policy() -> AttemptLimit<RetryPolicy> {
    retry_policy_within(usize::MAX)
}

/// [`retry_policy`] のうち、1 回の取得で再試行する回数を `max_retries` 以下に絞ったもの。
/// 使い切っていなければ、行は取り直されて続きが走る（それでも `max_attempts` は越えない。
/// プロセスの強制終了で取り直された行は、[`worker::CatchJobPanic`] が実行の前に打ち切る）。
pub fn retry_policy_within(max_retries: usize) -> AttemptLimit<RetryPolicy> {
    AttemptLimit(RetryPolicy::retries(max_retries))
}

/// 7 本のキューに共通の storage の設定。
///
/// 取得は 1 行にする。apalis は実行の枠が 1 つ空くたびに `batch_size` 行を掴み、すぐに
/// 走らせない行も `Queued` で持つ。孤児回収と世代の後片付けは、その行の回数も増やして戻すので、
/// まとめて取ると、1 度も走っていない行が上限で打ち切られる。1 行なら、取った行はすぐ実行に入る
/// （試験 `worker_claims_only_rows_it_runs`・`waiting_row_keeps_last_attempt_across_stop`）。
///
/// 例外は、取得の確定（行が `Queued` になる COMMIT）からハンドラーの開始までに世代が終わる場合で、
/// 走っていない 1 行の回数が孤児回収で 1 増える。正常停止の合図がこの間に重なったとき、
/// プロセスが強制終了されたとき、COMMIT の応答を接続断で受け取れずに世代が終わったときである。
/// apalis を変えないと塞げないので残す（仕様書 `docs/dev/design/email-verification-flow.md`）。
///
/// apalis は取得のたびにこの `batch_size` を読む。同じ値の 4 倍を、ロックと完了を運ぶ
/// チャネルの大きさにも使うが、そちらは [`WideEvents`] が切り離す
pub fn storage_config(queue: &str) -> Config {
    Config::default().queue(queue).batch_size(CLAIM_SIZE)
}

/// 1 回の取得で掴む行の数
const CLAIM_SIZE: usize = 1;

/// チャネルのバッファを決めるために、`middleware` の間だけ設定に入れる値。
/// apalis はこの 4 倍をバッファにする。futures-channel の上限（`usize::MAX >> 2`）より小さい。
/// 同時実行数に上限の無いワーカーがあるので、実行中の件数が届かない大きさにする
/// （バッファの分のメモリーは先に取られない）
const EVENT_CHANNEL_BATCH: usize = usize::MAX >> 5;

/// 取得の件数（設定の `batch_size`）と、ロックと完了を運ぶチャネルの大きさを分ける包み。
///
/// apalis はチャネルを `batch_size * 4` 件で作り、停止中は実行中のジョブが終わるまで
/// チャネルを空にしない。チャネルが実行中の件数より小さいと、完了の送信が待ったままになり、
/// ワーカーが終わらない。頼っている apalis の性質は 2 つで、版を上げて変われば次の試験が落ちる。
/// - チャネルの大きさは `middleware` を呼んだ時点の設定で決まる
///   （`worker_stops_while_rows_wait_behind_full_slots`・`unbounded_worker_stops_with_many_running_jobs`）
/// - 取得の件数は取得のたびに設定から読む（`worker_claims_only_rows_it_runs`）
pub struct WideEvents<Args>(PostgresStorage<Args>);

impl<Args> Backend for WideEvents<Args> {
    type Task = <PostgresStorage<Args> as Backend>::Task;
    type Error = <PostgresStorage<Args> as Backend>::Error;

    fn poll_ready(
        &mut self,
        cx: &mut Context<'_>,
        worker: &WorkerContext,
    ) -> Poll<Result<(), Self::Error>> {
        self.0.poll_ready(cx, worker)
    }

    fn poll_next(
        &mut self,
        cx: &mut Context<'_>,
        worker: &WorkerContext,
    ) -> Poll<Option<Result<Self::Task, Self::Error>>> {
        self.0.poll_next(cx, worker)
    }

    fn poll_close(
        &mut self,
        cx: &mut Context<'_>,
        worker: &WorkerContext,
    ) -> Poll<Result<(), Self::Error>> {
        self.0.poll_close(cx, worker)
    }
}

impl<Args> WireFormatBackend for WideEvents<Args> {
    type Codec = <PostgresStorage<Args> as WireFormatBackend>::Codec;
    type Compact = <PostgresStorage<Args> as WireFormatBackend>::Compact;

    fn codec(&self) -> &Self::Codec {
        self.0.codec()
    }
}

impl<Args> BackendConfig for WideEvents<Args> {
    type Args = Args;
    type Id = <PostgresStorage<Args> as BackendConfig>::Id;
    type Kind = <PostgresStorage<Args> as BackendConfig>::Kind;
    type Config = Config;
    type Layer = <PostgresStorage<Args> as BackendConfig>::Layer;

    fn config(&self) -> &Self::Config {
        self.0.config()
    }

    fn middleware(&mut self, worker: &mut WorkerContext) -> Self::Layer {
        let claim = self.0.config().clone();
        let wide = claim.clone().batch_size(EVENT_CHANNEL_BATCH);
        // with_config は値を取る。clone は受信側を持たないので、置き場としてだけ使う
        let placeholder = self.0.clone();
        let mut storage = std::mem::replace(&mut self.0, placeholder).with_config(wide);
        let layer = storage.middleware(worker);
        self.0 = storage.with_config(claim);
        layer
    }
}

/// ワーカーの backend の型。storage に、INSERT の通知と定期の poll を束ねた戦略を足したもの。
pub type WorkerBackend<Args> = PollWith<WideEvents<Args>, Strategy>;

/// ワーカーが使う backend を組む。INSERT の通知（LISTEN）で即座に起き、通知を取りこぼしても
/// `poll_interval` を基準に（空振りが続けば伸ばしながら）poll で拾う。
/// 通知の接続は backend ごとに別に張るので、ワーカーの世代ごとに呼ぶ。
pub fn worker_backend<Args>(
    storage: &PostgresStorage<Args>,
    poll_interval: Duration,
) -> WorkerBackend<Args> {
    let strategy = Strategy::new()
        .stream(Pubsub::new(
            storage.pool().clone(),
            storage.config().queue.to_string(),
        ))
        .interval_with_backoff(poll_interval, BackoffConfig::default());
    WideEvents(storage.clone()).poll_with_strategy(strategy)
}

pub async fn setup_verification_email_storage(
    pool: &PgPool,
    settings: &Settings,
) -> Result<Arc<VerificationEmailStorage>, anyhow::Error> {
    verification_email::setup(pool, settings).await
}

pub async fn setup_github_webhook_storage(
    pool: &PgPool,
    settings: &Settings,
) -> Result<Arc<GithubWebhookStorage>, anyhow::Error> {
    github_webhook::setup(pool, settings).await
}

pub async fn setup_github_issue_sync_storage(
    pool: &PgPool,
    settings: &Settings,
) -> Result<Arc<GithubIssueSyncStorage>, anyhow::Error> {
    github_issue_sync::setup(pool, settings).await
}

pub async fn setup_review_summary_storage(
    pool: &PgPool,
    settings: &Settings,
) -> Result<Arc<ReviewSummaryStorage>, anyhow::Error> {
    review_summary::setup(pool, settings).await
}

pub async fn setup_password_reset_email_storage(
    pool: &PgPool,
    settings: &Settings,
) -> Result<Arc<PasswordResetEmailStorage>, anyhow::Error> {
    password_reset_email::setup(pool, settings).await
}

pub async fn setup_already_registered_email_storage(
    pool: &PgPool,
    settings: &Settings,
) -> Result<Arc<AlreadyRegisteredEmailStorage>, anyhow::Error> {
    already_registered_email::setup(pool, settings).await
}

pub async fn setup_tenant_invitation_email_storage(
    pool: &PgPool,
    settings: &Settings,
) -> Result<Arc<TenantInvitationEmailStorage>, anyhow::Error> {
    tenant_invitation_email::setup(pool, settings).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_config_claims_one_row() {
        assert_eq!(storage_config("q").batch_size, 1);
    }

    #[test]
    fn new_task_caps_attempts() {
        let task = new_task("job");
        assert_eq!(task.ctx().max_attempts(), Some(DEFAULT_MAX_ATTEMPTS));
    }

    #[test]
    fn delayed_task_caps_attempts() {
        let task = new_task_after("job", Duration::from_secs(30));
        assert_eq!(task.ctx().max_attempts(), Some(DEFAULT_MAX_ATTEMPTS));
    }
}
