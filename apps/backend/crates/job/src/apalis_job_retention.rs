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

/// 保持期間を過ぎた、終わったジョブの行を 1 回消す。消した件数を返す。
pub async fn purge_once<C: ConnectionTrait>(db: &C) -> Result<u64, DbErr> {
    let res = db
        .execute_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            // done_at が埋まらずに終わった行も残さないよう、lock_at・run_at で補う
            "DELETE FROM apalis.jobs \
             WHERE (status = 'Done' \
                    AND COALESCE(done_at, lock_at, run_at) \
                        < CURRENT_TIMESTAMP - INTERVAL '168 hours') \
                OR ((status = 'Killed' OR (status = 'Failed' AND attempts >= max_attempts)) \
                    AND COALESCE(done_at, lock_at, run_at) \
                        < CURRENT_TIMESTAMP - INTERVAL '720 hours')",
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
            _ = interval.tick() => match purge_once(&state.db).await {
                Ok(0) => {}
                Ok(n) => info!(count = n, "ended apalis jobs purged"),
                Err(e) => warn!(error = %e, "apalis job retention purge failed"),
            },
            _ = shutdown.changed() => break,
        }
    }
}
