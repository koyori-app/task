//! 使われないまま残った招待を消す掃除ループ
//! （`docs/dev/design/tenant-project-authz.md` の「招待」の「保持期間」）。
//!
//! 消すのは、最新の期限から [`EXPIRED_GRACE_DAYS`] 日を過ぎた招待と、宛先がすでに
//! そのテナントのメンバーである招待。発行・再送と同じ Postgres の時計で比べる。
//! 条件つきの DELETE だけで状態を持たないので、複数インスタンスで重なっても結果は変わらない。

use std::time::Duration;

use sea_orm::{ConnectionTrait, DbErr};
use tokio::sync::watch;
use tracing::{info, warn};

use common::db::execute_bound;
use service::tenant_invitations::TTL_DAYS;

use crate::JobState;

/// 期限を過ぎてから行を消すまでの日数。この間は再送で期限を延ばせる。
/// `make_interval` の `days` が int4 なので i32
pub const EXPIRED_GRACE_DAYS: i32 = 30;

/// 掃除の間隔。最初の 1 回は起動直後に走る（`tokio::time::interval` の初回 tick は即時）
const PURGE_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

// どちらの文も SKIP LOCKED で、発行・再送やテナント削除の CASCADE、別の掃除が押さえている行を
// 待たずに飛ばす。飛ばした行は次の回に消える。

const PURGE_EXPIRED_SQL: &str = "
    DELETE FROM tenant_invitations WHERE id IN (
        SELECT i.id FROM tenant_invitations i
        WHERE i.expires_at < CURRENT_TIMESTAMP - make_interval(days => $1)
        FOR UPDATE OF i SKIP LOCKED
    )";

// メンバー行は文の開始時のスナップショットで見るので、除名の直後に置き直された招待を
// メンバー宛てと見誤りうる。発行・再送は `expires_at` を今 + `TTL_DAYS` に置くので、
// それより 1 時間以上古い行だけを対象にして、確定したばかりの招待を消さないようにする。
const PURGE_MEMBERS_SQL: &str = "
    DELETE FROM tenant_invitations WHERE id IN (
        SELECT i.id FROM tenant_invitations i
        JOIN users u ON u.email = i.email
        JOIN tenant_members m ON m.user_id = u.id AND m.tenant_id = i.tenant_id
        WHERE i.expires_at < CURRENT_TIMESTAMP + make_interval(days => $1) - INTERVAL '1 hour'
        FOR UPDATE OF i SKIP LOCKED
    )";

/// 期限切れとメンバー宛ての招待を 1 回消す。消した件数を返す。
pub async fn purge_once<C: ConnectionTrait>(db: &C) -> Result<u64, DbErr> {
    let expired = execute_bound(db, PURGE_EXPIRED_SQL, vec![EXPIRED_GRACE_DAYS.into()]).await?;
    let members = execute_bound(db, PURGE_MEMBERS_SQL, vec![(TTL_DAYS as i32).into()]).await?;
    Ok(expired.rows_affected() + members.rows_affected())
}

/// shutdown まで [`PURGE_INTERVAL`] ごとに [`purge_once`] を回す。
pub async fn run_sweeper(state: JobState, mut shutdown: watch::Receiver<bool>) {
    let mut interval = tokio::time::interval(PURGE_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = interval.tick() => match purge_once(&state.db).await {
                Ok(0) => {}
                Ok(n) => info!(count = n, "stale tenant invitations purged"),
                Err(e) => warn!(error = %e, "tenant invitation retention purge failed"),
            },
            _ = shutdown.changed() => break,
        }
    }
}
