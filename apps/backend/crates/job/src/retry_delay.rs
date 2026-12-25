//! 失敗した試行の後に間隔を空ける tower レイヤー。
//!
//! ワーカーの中では待たない。失敗した行の `run_at` を先へずらし、その時刻を過ぎた poll で取り直させる。
//! 待つ間はワーカーの枠を占めず、待ちはプロセスの再起動をまたいで残る。試行の回数の上限は、apalis が
//! 行を取り直す条件（`attempts < max_attempts`）が守る。その条件を通らない回収済みの行は、
//! [`crate::failure_report`] の層が止める。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use apalis::prelude::Task;
use apalis_postgres::PgPool;
use tower::{Layer, Service};

/// `n` 回目の試行が失敗してから次の試行までの待ち（`n` は 1 から）。0〜20% の揺らぎを足して使う。
pub const RETRY_DELAYS: [Duration; 4] = [
    Duration::from_secs(5),
    Duration::from_secs(30),
    Duration::from_secs(2 * 60),
    Duration::from_secs(10 * 60),
];

/// `attempt` 回目の試行が失敗した後の待ち。もう試さないなら `None`。表より多い試行は最後の値を使う。
fn delay_after(attempt: usize, max_attempts: usize, delays: &[Duration]) -> Option<Duration> {
    if attempt >= max_attempts {
        return None;
    }
    delays
        .get(attempt.saturating_sub(1))
        .or(delays.last())
        .copied()
}

#[derive(Clone, Debug)]
pub struct RetryDelayLayer {
    pool: PgPool,
    delays: Arc<[Duration]>,
}

impl RetryDelayLayer {
    pub fn new(pool: PgPool) -> Self {
        Self::with_delays(pool, &RETRY_DELAYS)
    }

    /// 待ちの表を渡す版（試験が短い値で使う）。
    pub fn with_delays(pool: PgPool, delays: &[Duration]) -> Self {
        Self {
            pool,
            delays: delays.into(),
        }
    }
}

impl<S> Layer<S> for RetryDelayLayer {
    type Service = RetryDelay<S>;

    fn layer(&self, inner: S) -> Self::Service {
        RetryDelay {
            inner,
            pool: self.pool.clone(),
            delays: self.delays.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct RetryDelay<S> {
    inner: S,
    pool: PgPool,
    delays: Arc<[Duration]>,
}

impl<S, Args> Service<Task<Args>> for RetryDelay<S>
where
    S: Service<Task<Args>>,
    S::Future: Send + 'static,
    S::Response: Send + 'static,
    S::Error: Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<S::Response, S::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, task: Task<Args>) -> Self::Future {
        let pool = self.pool.clone();
        let delays = self.delays.clone();
        let task_id = task.ctx().task_id().map(ToString::to_string);
        let lock_by = task.ctx().lock_by().map(str::to_owned);
        let attempt = task.ctx().raw_attempt().clone();
        let max_attempts = task
            .ctx()
            .max_attempts()
            .unwrap_or(crate::DEFAULT_MAX_ATTEMPTS);
        let future = self.inner.call(task);
        Box::pin(async move {
            let result = future.await;
            // 試行の番号は走り始めてから 1 つ進むので、await の後に読む
            if result.is_err()
                && let Some(delay) = delay_after(attempt.current(), max_attempts, &delays)
                && let (Some(id), Some(worker)) = (task_id, lock_by)
                && let Err(e) = postpone(&pool, &id, &worker, delay).await
            {
                tracing::warn!(error = %e, task_id = %id, "postpone the retry failed; the job is retried without a delay");
            }
            result
        })
    }
}

/// 行の `run_at` を先へずらす。結果の記録より前に呼ぶ（後だと、待たずに取り直されうる）。
///
/// `lock_by` を照合し、孤児回収の後に別のワーカーが取り直した行には触らない。`status` は見ない
/// （取り直した行は `Queued` のまま走ることがある）。
async fn postpone(
    pool: &PgPool,
    task_id: &str,
    worker: &str,
    delay: Duration,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE apalis.jobs
         SET run_at = now() + make_interval(secs => $3::float8 * (1 + random() * 0.2))
         WHERE id = $1 AND lock_by = $2",
    )
    .bind(task_id)
    .bind(worker)
    .bind(delay.as_secs_f64())
    .execute(pool)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_follow_the_attempt_and_stop_at_the_limit() {
        let secs = |attempt, max| delay_after(attempt, max, &RETRY_DELAYS).map(|d| d.as_secs());

        for (attempt, expected) in [
            // 番号がまだ進んでいなくても、最初の待ちを使う
            (0, Some(5)),
            (1, Some(5)),
            (2, Some(30)),
            (3, Some(120)),
            (4, Some(600)),
            (5, None),
            (6, None),
        ] {
            assert_eq!(secs(attempt, 5), expected, "attempt {attempt} of 5");
        }
        for (attempt, expected) in [(5, Some(600)), (6, Some(600)), (7, Some(600)), (8, None)] {
            assert_eq!(secs(attempt, 8), expected, "attempt {attempt} of 8");
        }
        assert_eq!(secs(3, 3), None);
        assert_eq!(secs(1, 1), None);
        assert_eq!(delay_after(1, 5, &[]), None);
    }
}
