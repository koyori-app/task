//! 終わったジョブの行（`apalis.jobs`）を、保持期間を過ぎたら消す掃除ループ
//! （`docs/dev/development/database-migrations.md` の「apalis の表」）。
//!
//! ペイロードにメールアドレスや Webhook の本文が平文で入るので、終わった行を無期限に残さない。
//! 全キューを対象に、完了は 7 日（168 時間）、打ち切りと回数切れの失敗は原因
//! （`last_result`）を追えるように 30 日（720 時間）で消す。
//! 回数の残る `Failed` は apalis が拾い直すので、待ちと実行中の行と同じく消さない。
//! 複数インスタンスで同時に走っても、同じ条件の DELETE が重なるだけで新しい行は消さない。

use std::time::Duration;

use sea_orm::{ConnectionTrait, DatabaseBackend, DbErr, Statement};
use tokio::sync::watch;
use tracing::{info, warn};

use crate::JobState;

/// 掃除の間隔。最初の 1 回は起動直後に走る（`tokio::time::interval` の初回 tick は即時）
const PURGE_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// DELETE 1 回で消す件数の上限。溜まった行を 1 つのトランザクションで消して、長くロックしない
const BATCH_SIZE: u64 = 1_000;

/// 保持期間を過ぎた、終わったジョブの行を、無くなるまで [`purge_batch`] で消す。消した件数を返す。
pub async fn purge_once<C: ConnectionTrait>(db: &C) -> Result<u64, DbErr> {
    let mut total = 0;
    loop {
        let purged = purge_batch(db).await?;
        total += purged;
        if purged < BATCH_SIZE {
            return Ok(total);
        }
    }
}

/// 保持期間を過ぎた、終わったジョブの行を最大 [`BATCH_SIZE`] 件消す。消した件数を返す。
pub async fn purge_batch<C: ConnectionTrait>(db: &C) -> Result<u64, DbErr> {
    let res = db
        .execute_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            // done_at が埋まらずに終わった行も残さないよう、lock_at・run_at で補う。
            // done_at を COALESCE に入れると、apalis の索引（status, done_at, …）が使われない。
            // 他のインスタンスや github_issue_sync の DELETE が掴んでいる行は、待たずに飛ばす
            format!(
                "WITH batch AS MATERIALIZED ( \
                   SELECT id FROM apalis.jobs \
                   WHERE (status = 'Done' \
                          AND (done_at < CURRENT_TIMESTAMP - INTERVAL '168 hours' \
                               OR (done_at IS NULL AND COALESCE(lock_at, run_at) \
                                   < CURRENT_TIMESTAMP - INTERVAL '168 hours'))) \
                      OR (status IN ('Killed', 'Failed') \
                          AND (status = 'Killed' OR attempts >= max_attempts) \
                          AND (done_at < CURRENT_TIMESTAMP - INTERVAL '720 hours' \
                               OR (done_at IS NULL AND COALESCE(lock_at, run_at) \
                                   < CURRENT_TIMESTAMP - INTERVAL '720 hours'))) \
                   LIMIT {BATCH_SIZE} FOR UPDATE SKIP LOCKED) \
                 DELETE FROM apalis.jobs USING batch WHERE apalis.jobs.id = batch.id"
            ),
        ))
        .await?;
    Ok(res.rows_affected())
}

/// shutdown まで [`PURGE_INTERVAL`] ごとに [`purge_once`] を回す。
pub async fn run_sweeper(state: JobState, mut shutdown: watch::Receiver<bool>) {
    let mut interval = tokio::time::interval(PURGE_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = interval.tick() => match crate::supervise::catch_tick("apalis_job_retention", purge_once(&state.db)).await {
                Some(Ok(0)) | None => {}
                Some(Ok(n)) => info!(count = n, "ended apalis jobs purged"),
                Some(Err(e)) => warn!(error = %e, "apalis job retention purge failed"),
            },
            _ = shutdown.changed() => break,
        }
    }
}
