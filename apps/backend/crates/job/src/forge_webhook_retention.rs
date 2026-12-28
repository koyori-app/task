//! 保持期間を過ぎた Forge Webhook の受信記録を消す掃除ループ
//! （`docs/dev/features/tasks/github-tasks/webhook.md` の「冪等性」）。
//!
//! 保持期間は 30 日（720 時間）。作成時（`github_webhook::enqueue_delivery`）と同じ
//! Postgres の時計を使い、夏時間に依存しない 720 時間を超えた行だけを単一の DELETE で消す。
//! 複数インスタンスで同時に走っても、同じ条件の DELETE が重なるだけで新しい行は消さない。

use std::time::Duration;

use sea_orm::{ConnectionTrait, DbErr, EntityTrait, QueryFilter, sea_query::Expr};
use tokio::sync::watch;
use tracing::{info, warn};

use entity::forge_webhook_deliveries;

use crate::JobState;

/// 掃除の間隔。最初の 1 回は起動直後に走る（`tokio::time::interval` の初回 tick は即時）
const PURGE_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// 作成から 720 時間（30 日）を超えた受信記録を 1 回消す。消した件数を返す。
pub async fn purge_once<C: ConnectionTrait>(db: &C) -> Result<u64, DbErr> {
    let res = forge_webhook_deliveries::Entity::delete_many()
        .filter(Expr::cust(
            "created_at < CURRENT_TIMESTAMP - INTERVAL '720 hours'",
        ))
        .exec(db)
        .await?;
    Ok(res.rows_affected)
}

/// shutdown まで [`PURGE_INTERVAL`] ごとに [`purge_once`] を回す。
pub async fn run_sweeper(state: JobState, mut shutdown: watch::Receiver<bool>) {
    let mut interval = tokio::time::interval(PURGE_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = interval.tick() => match crate::supervise::catch_tick("forge_webhook_retention", purge_once(&state.db)).await {
                Some(Ok(0)) | None => {}
                Some(Ok(n)) => info!(count = n, "old forge webhook deliveries purged"),
                Some(Err(e)) => warn!(error = %e, "forge webhook delivery retention purge failed"),
            },
            _ = shutdown.changed() => break,
        }
    }
}
