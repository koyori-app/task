//! 7 本のワーカーに共通の層。
//!
//! ジョブの panic を受け止める層が無いと、panic はワーカーの世代ごと落とし、同じ世代のほかのジョブも
//! 途中で切る。落ちた世代が掴んでいた行は孤児回収が `Pending` へ戻すが、`apalis.get_jobs` は
//! `Pending` の行の試行回数を見ないので、何度でも走り直す。[`CatchJobPanicLayer`] は panic を
//! その試行の `Err` に変え、再試行の上限（[`crate::retry_policy`]）と失敗の報告
//! （[`crate::failure_report`]）をそのまま効かせる。
//!
//! 層は [`with_job_layers`] でだけ組む。ワーカーごとに手で組むと、付け忘れに気づけない。

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::task::{Context, Poll};

use apalis::layers::WorkerBuilderExt;
use apalis::layers::retry::{RetryLayer, RetryPolicy};
use apalis::layers::tracing::TraceLayer;
use apalis::prelude::{BoxDynError, Data, Status, Task, WorkerBuilder};
use futures::FutureExt;
use tower::layer::util::Stack;
use tower::{Layer, Service};

use crate::failure_report::JobFailureReportLayer;
use crate::{AttemptLimit, JobState};

/// `last_result` とログに残す固定の文。panic の文言は宛先などが混ざりうるので載せない
pub const PANIC_MESSAGE: &str = "job panicked";
/// 取り出した時点で試行の上限に達していた行の `last_result` に残す固定の文
pub const ATTEMPTS_EXHAUSTED_MESSAGE: &str = "job attempts exhausted";

/// ジョブが panic した試行の結果
#[derive(Debug)]
pub struct JobPanicked;

impl std::fmt::Display for JobPanicked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(PANIC_MESSAGE)
    }
}

impl std::error::Error for JobPanicked {}

/// 取り出した時点で試行の上限に達していて、実行しなかった行の結果
#[derive(Debug)]
pub struct JobAttemptsExhausted;

impl std::fmt::Display for JobAttemptsExhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(ATTEMPTS_EXHAUSTED_MESSAGE)
    }
}

impl std::error::Error for JobAttemptsExhausted {}

/// ジョブの panic を `Err`（[`JobPanicked`]）に変え、上限に達した行を実行の前に打ち切る層
#[derive(Clone, Copy, Debug, Default)]
pub struct CatchJobPanicLayer;

impl<S> Layer<S> for CatchJobPanicLayer {
    type Service = CatchJobPanic<S>;

    fn layer(&self, inner: S) -> Self::Service {
        CatchJobPanic { inner }
    }
}

#[derive(Clone, Debug)]
pub struct CatchJobPanic<S> {
    inner: S,
}

impl<S, Args> Service<Task<Args>> for CatchJobPanic<S>
where
    S: Service<Task<Args>>,
    S::Future: Send + 'static,
    S::Response: 'static,
    S::Error: Into<BoxDynError> + 'static,
{
    type Response = S::Response;
    type Error = BoxDynError;
    type Future = Pin<Box<dyn Future<Output = Result<S::Response, BoxDynError>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, task: Task<Args>) -> Self::Future {
        let status = task.raw_status().clone();
        // プロセスの強制終了などで取り直された行は、孤児回収が回数を増やして Pending に戻す。
        // get_jobs は Pending の回数を見ないので、上限に達した行はここで呼ばずに終える
        let max_attempts = task
            .ctx()
            .max_attempts()
            .unwrap_or(crate::DEFAULT_MAX_ATTEMPTS);
        if max_attempts <= task.attempt() {
            return Box::pin(async move {
                status.store(Status::Failed);
                Err(JobAttemptsExhausted.into())
            });
        }
        let future = std::panic::catch_unwind(AssertUnwindSafe(|| self.inner.call(task)));
        Box::pin(async move {
            let outcome = match future {
                Ok(future) => AssertUnwindSafe(future).catch_unwind().await,
                Err(panic) => Err(panic),
            };
            match outcome {
                Ok(result) => result.map_err(Into::into),
                Err(_) => {
                    // 状態を書く apalis の層はこの層より内側で、panic では通らない。
                    // 書かなければ Running のまま ACK される
                    status.store(Status::Failed);
                    Err(JobPanicked.into())
                }
            }
        })
    }
}

/// [`with_job_layers`] が足す層の型
pub type JobLayers<M> = Stack<
    CatchJobPanicLayer,
    Stack<
        Data<JobState>,
        Stack<
            TraceLayer,
            Stack<JobFailureReportLayer, Stack<RetryLayer<AttemptLimit<RetryPolicy>>, M>>,
        >,
    >,
>;

/// 7 本のワーカーに共通の層を足す。backend と同時実行数を決めた builder を受け取る。
///
/// 外側から、再試行 → 失敗の報告 → tracing → 状態 → panic の受け止め の順。panic を受け止める層を
/// いちばん内側に置くので、外側の 3 つはどれも panic を `Err` として見る
pub fn with_job_layers<Args, B, M>(
    builder: WorkerBuilder<Args, B, M>,
    queue: &'static str,
    policy: AttemptLimit<RetryPolicy>,
    state: JobState,
) -> WorkerBuilder<Args, B, JobLayers<M>>
where
    B: apalis::prelude::Backend,
{
    builder
        .retry(policy)
        .layer(JobFailureReportLayer::new(queue))
        .enable_tracing()
        .data(state)
        .layer(CatchJobPanicLayer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_show_fixed_messages() {
        assert_eq!(JobPanicked.to_string(), "job panicked");
        assert_eq!(JobAttemptsExhausted.to_string(), "job attempts exhausted");
    }
}
