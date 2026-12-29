//! 7 本のワーカーに共通の層。
//!
//! ジョブの panic を受け止める層が無いと、panic はワーカーの世代ごと落とし、同じ世代のほかのジョブも
//! 途中で切る。落ちた世代が掴んでいた行は孤児回収が `Pending` へ戻すが、`apalis.get_jobs` は
//! `Pending` の行の試行回数を見ないので、何度でも走り直す。[`CatchJobPanicLayer`] は panic を
//! その試行の `Err` に変え、間隔を空けた再試行（[`crate::RetryDelayLayer`]）と、試行の上限と失敗の報告
//! （[`crate::failure_report`]）をそのまま効かせる。
//!
//! 層は [`with_job_layers`] でだけ組む。ワーカーごとに手で組むと、付け忘れに気づけない。

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::task::{Context, Poll};

use apalis::layers::WorkerBuilderExt;
use apalis::layers::tracing::TraceLayer;
use apalis::prelude::{BoxDynError, Data, Status, Task, WorkerBuilder};
use futures::FutureExt;
use tower::layer::util::Stack;
use tower::{Layer, Service};

use crate::failure_report::JobFailureReportLayer;
use crate::{JobState, RetryDelayLayer};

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

/// 取り出した時点で試行の上限に達していて、実行しなかった行の結果（[`crate::failure_report`] が返す）
#[derive(Debug)]
pub struct JobAttemptsExhausted;

impl std::fmt::Display for JobAttemptsExhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(ATTEMPTS_EXHAUSTED_MESSAGE)
    }
}

impl std::error::Error for JobAttemptsExhausted {}

/// ジョブの panic を `Err`（[`JobPanicked`]）に変える層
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

/// `future` を走らせ、panic しても `cleanup` を済ませてから panic を外へ渡す。
///
/// [`CatchJobPanicLayer`] は panic をその試行の `Err` に変えるだけで、ジョブが持っていたロックや枠は
/// 返さない。持ったまま抜けると TTL が切れるまで残るので、持っている間の処理はこれで包む
pub async fn finally_unwind<T>(
    future: impl Future<Output = T>,
    cleanup: impl Future<Output = ()>,
) -> T {
    let outcome = AssertUnwindSafe(future).catch_unwind().await;
    cleanup.await;
    outcome.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// [`with_job_layers`] が足す層の型
pub type JobLayers<M> = Stack<
    CatchJobPanicLayer,
    Stack<
        Data<JobState>,
        Stack<TraceLayer, Stack<JobFailureReportLayer, Stack<RetryDelayLayer, M>>>,
    >,
>;

/// 7 本のワーカーに共通の層を足す。backend と同時実行数を決めた builder を受け取る。
///
/// 外側から、間隔を空けた再試行 → 試行の上限と失敗の報告 → tracing → 状態 → panic の受け止め の順。
/// panic を受け止める層をいちばん内側に置くので、外側の層はどれも panic を `Err` として見る。
/// panic で失敗にした試行も、ほかの失敗と同じく間隔を空けて取り直され、最後の試行だけが報告される。
/// 上限に達した行を実行の前に打ち切るのは失敗の報告の層で、tracing と状態の層も通らない
pub fn with_job_layers<Args, B, M>(
    builder: WorkerBuilder<Args, B, M>,
    queue: &'static str,
    retry_delay: RetryDelayLayer,
    state: JobState,
) -> WorkerBuilder<Args, B, JobLayers<M>>
where
    B: apalis::prelude::Backend,
{
    builder
        .layer(retry_delay)
        .layer(JobFailureReportLayer::new(queue))
        .enable_tracing()
        .data(state)
        .layer(CatchJobPanicLayer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cleanup_runs_before_the_panic_goes_on() {
        let cleaned = std::sync::atomic::AtomicBool::new(false);
        let outcome = AssertUnwindSafe(finally_unwind(async { panic!("in the job") }, async {
            cleaned.store(true, std::sync::atomic::Ordering::SeqCst)
        }))
        .catch_unwind()
        .await;
        assert!(outcome.is_err(), "panic は外へ渡る");
        assert!(cleaned.load(std::sync::atomic::Ordering::SeqCst));

        let cleaned = std::sync::atomic::AtomicBool::new(false);
        let value = finally_unwind(async { 7 }, async {
            cleaned.store(true, std::sync::atomic::Ordering::SeqCst)
        })
        .await;
        assert_eq!(value, 7);
        assert!(cleaned.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn errors_show_fixed_messages() {
        assert_eq!(JobPanicked.to_string(), "job panicked");
        assert_eq!(JobAttemptsExhausted.to_string(), "job attempts exhausted");
    }
}
