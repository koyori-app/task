//! Webhook 配信の掃き出しループ。
//!
//! 配信の行（`webhook_deliveries`）そのものが送信待ちの行列（outbox）で、
//! `next_attempt_at <= now()` の行を拾って送る。積むのは `service::events` の dispatch。
//!
//! 1 件の配信は 3 つに分けて行い、HTTP の送信（DNS 解決を含む）の間は行ロックもトランザクションも
//! 持たない。形は `job::notification_email` と同じ（リースを書いて外で送り、結果を短いトランザクションで確定する）。
//!
//! 1. 取り出す（短いトランザクション）: 配信の行と親の Webhook の行を `FOR UPDATE SKIP LOCKED` で掴み、
//!    配信の `next_attempt_at` と Webhook の `sending_until` を同じ値（[`LEASE`] 先）へ進めて commit する。
//!    この値が送信権（リース）の世代になる。期限の来た行だけが対象なので、リース中の配信は
//!    他の掃き出しが拾わず、同じ配信を二重に送らない。Webhook の側にもリースがあるので、
//!    同じ Webhook の配信は 1 件ずつしか送らない（別の Webhook の配信は並んで送る）
//! 2. 送る（トランザクションの外）
//! 3. 結果を書く（短いトランザクション）: 世代が取り出した時のままの間だけ書き、Webhook のリースも
//!    同じ世代の時だけ空に戻す（期限が切れた後に遅れて戻った結果が、新しく取り出した側のリースを壊さない）。
//!    送る途中でプロセスが落ちても、リースの期限が来れば再び拾われて再送される（配信は失われない）

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use sea_orm::{
    ActiveModelTrait,
    ActiveValue::Set,
    ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, QueryTrait,
    TransactionTrait,
    sea_query::{Expr, ExprTrait, LockBehavior, LockType},
};
use tokio::sync::watch;
use tracing::{info, warn};
use uuid::Uuid;

use entity::webhooks::WebhookFormat;
use entity::{webhook_deliveries, webhooks};
use service::webhooks::{
    MAX_ATTEMPTS, MAX_FAILURE_STREAK, backoff, decrypt_secret, discord_message_with_mentions,
    resolve_url, review_discord_mentions, sign, sign_delivery,
};

use crate::JobState;

/// 掃き出しの間隔。1 回目の試行は「即時」なので、遅延はこの間隔が上限になる
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(10);
/// 1 周で拾う件数
const BATCH_SIZE: u64 = 50;
/// 1 回の送信の上限
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// 送信権（リース）の長さ。送信の上限（[`SEND_TIMEOUT`]）に、DNS 解決・署名・Discord のメンションの
/// 解決を足しても十分に余る長さにして、送っている最中に別の掃き出しが拾い直さないようにする。
/// 落ちた掃き出しの配信は、この時間が過ぎてから再送される
const LEASE: Duration = Duration::from_secs(120);
/// 配信履歴を残す期間（仕様 §5）
const RETENTION: chrono::Duration = chrono::Duration::days(90);
/// 古い履歴の掃除の間隔
const PURGE_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// 検証済みの IP に接続を固定する。リダイレクトやプロキシによる別の宛先への接続も防ぐ。
fn delivery_client(
    url: &reqwest::Url,
    addresses: &[SocketAddr],
) -> Result<reqwest::Client, reqwest::Error> {
    // 固定したホスト以外の名前解決は失敗する。送信先はまちまちで間隔も空くので、接続も持ち越さない
    service::http::pinned_client_builder(url.host_str().expect("validated host"), addresses)
        .user_agent("koyori-webhook")
        .timeout(SEND_TIMEOUT)
        .build()
}

fn due() -> sea_orm::Select<webhook_deliveries::Entity> {
    webhook_deliveries::Entity::find()
        .filter(webhook_deliveries::Column::NextAttemptAt.lte(chrono::Utc::now()))
}

/// 期限の来た配信を拾って送る。送信に成功した件数を返す。
///
/// 対象の id をロック無しで最大 [`BATCH_SIZE`] 件取り、1 件ごとに「取り出す・送る・結果を書く」を行う
/// （モジュールの先頭を参照）。他インスタンスが掴んでいる行・リース中の行・その間に済んだ行は飛ばす。
pub async fn send_pending_once(state: &JobState) -> Result<usize, anyhow::Error> {
    send_due(state, None).await
}

/// 試験用の入口。[`send_pending_once`] と同じ掃き出しを、1 つのプロジェクトの Webhook に絞る。
/// 共有 DB に他の試験が残した配送行を拾わない。
pub async fn send_pending_for_project(
    state: &JobState,
    project_id: Uuid,
) -> Result<usize, anyhow::Error> {
    send_due(state, Some(project_id)).await
}

/// 取り出した配信。`generation` は書いたリース（`next_attempt_at`）で、結果を書く時の所有の印になる
struct Claim {
    delivery: webhook_deliveries::Model,
    webhook: webhooks::Model,
    generation: sea_orm::prelude::DateTimeWithTimeZone,
}

/// 配信 1 件の結果
enum Outcome {
    Delivered { status: u16 },
    Failed { status: Option<i32>, error: String },
}

async fn send_due(state: &JobState, project_id: Option<Uuid>) -> Result<usize, anyhow::Error> {
    let mut pending = due();
    if let Some(project_id) = project_id {
        pending = pending.filter(
            webhook_deliveries::Column::WebhookId.in_subquery(
                webhooks::Entity::find()
                    .select_only()
                    .column(webhooks::Column::Id)
                    .filter(webhooks::Column::ProjectId.eq(project_id))
                    .into_query(),
            ),
        );
    }
    // 別の掃き出しが送っている最中の Webhook（リース中）の配信は、先頭の BATCH_SIZE 件を埋めて他の
    // Webhook の配信を押し出さないよう、ここで外す（取り出しでも確かめる）
    let ids: Vec<Uuid> = pending
        .filter(
            webhook_deliveries::Column::WebhookId.not_in_subquery(
                webhooks::Entity::find()
                    .select_only()
                    .column(webhooks::Column::Id)
                    .filter(webhooks::Column::SendingUntil.gt(chrono::Utc::now()))
                    .into_query(),
            ),
        )
        .select_only()
        .column(webhook_deliveries::Column::Id)
        .order_by_asc(webhook_deliveries::Column::NextAttemptAt)
        .limit(BATCH_SIZE)
        .into_tuple()
        .all(&state.db)
        .await?;

    let mut sent = 0usize;
    for id in ids {
        let Some(claim) = claim(state, id).await? else {
            continue;
        };
        // トランザクションの外で送る。ここで行ロックは持たない
        let result = send(state, &claim.webhook, &claim.delivery).await;
        let outcome = match result {
            Ok(status) if (200..300).contains(&status) => Outcome::Delivered { status },
            Ok(status) => Outcome::Failed {
                status: Some(i32::from(status)),
                error: format!("HTTP {status}"),
            },
            Err(error) => Outcome::Failed {
                status: None,
                error,
            },
        };
        if finish(state, &claim, outcome).await? {
            sent += 1;
        }
    }
    Ok(sent)
}

/// 配信 1 件を取り出す（短いトランザクション）。送れる状態でなければ `None`。
///
/// 配信の行と親の Webhook の行を `FOR UPDATE SKIP LOCKED` で掴む。削除側が親行を掴んでいたら
/// 子行を解放して次回に回し、親→子の CASCADE とロック順を競合させない。止めた Webhook の
/// 配信は、送らずに待ち行列から落とす。送るものは `next_attempt_at` をリースの期限まで進めて commit する。
async fn claim(state: &JobState, id: Uuid) -> Result<Option<Claim>, anyhow::Error> {
    let txn = state.db.begin().await?;
    let Some(delivery) = due()
        .filter(webhook_deliveries::Column::Id.eq(id))
        .lock_with_behavior(LockType::Update, LockBehavior::SkipLocked)
        .one(&txn)
        .await?
    else {
        return Ok(None);
    };
    let Some(webhook) = webhooks::Entity::find_by_id(delivery.webhook_id)
        .lock_with_behavior(LockType::Update, LockBehavior::SkipLocked)
        .one(&txn)
        .await?
    else {
        return Ok(None);
    };
    if !webhook.is_active {
        // 止めた Webhook へは送らない。待ち行列から落とす
        let mut active: webhook_deliveries::ActiveModel = delivery.into();
        active.next_attempt_at = Set(None);
        active.last_error = Set(Some("webhook is inactive".into()));
        active.update(&txn).await?;
        txn.commit().await?;
        return Ok(None);
    }
    // 同じ Webhook を別の掃き出しが送っている間（リース中）は取らない。配信は期限のまま残り、
    // リースが空くか切れた後の周回で拾う。リースは DB の時計で書き、書いた値を世代として受け取る
    // （時刻の精度の違いで一致が外れない）。Webhook と配信に同じ値を書くので、世代は 1 つで足りる
    let Some(row) = txn
        .query_one_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "UPDATE webhooks
             SET sending_until = now() + make_interval(secs => $2)
             WHERE id = $1 AND (sending_until IS NULL OR sending_until <= now())
             RETURNING sending_until",
            [webhook.id.into(), (LEASE.as_secs() as f64).into()],
        ))
        .await?
    else {
        return Ok(None);
    };
    let generation: sea_orm::prelude::DateTimeWithTimeZone = row.try_get("", "sending_until")?;
    webhook_deliveries::Entity::update_many()
        .col_expr(
            webhook_deliveries::Column::NextAttemptAt,
            Expr::value(Some(generation)),
        )
        .filter(webhook_deliveries::Column::Id.eq(delivery.id))
        .exec(&txn)
        .await?;
    txn.commit().await?;
    Ok(Some(Claim {
        delivery,
        webhook,
        generation,
    }))
}

/// 結果を書く（短いトランザクション）。世代が取り出した時のままの間だけ書き、書けたら `true`。
///
/// リースが切れて別の掃き出しが拾い直した（世代が変わった）なら、何も書かない。
/// 親の Webhook の行を先に掴んでから配信の行を更新する。削除側（親→子の CASCADE）と同じ順なので
/// 競合してもデッドロックしない。親が無ければ（削除された）配信も消えているので何もしない。
async fn finish(state: &JobState, claim: &Claim, outcome: Outcome) -> Result<bool, anyhow::Error> {
    let txn = state.db.begin().await?;
    let Some(webhook) = webhooks::Entity::find_by_id(claim.webhook.id)
        .lock(LockType::Update)
        .one(&txn)
        .await?
    else {
        return Ok(false);
    };
    let delivery = &claim.delivery;
    let attempt = delivery.attempt + 1;
    let owned = webhook_deliveries::Entity::update_many()
        .filter(webhook_deliveries::Column::Id.eq(delivery.id))
        .filter(webhook_deliveries::Column::NextAttemptAt.eq(claim.generation));
    let (updated, delivered, gave_up) = match &outcome {
        Outcome::Delivered { status } => {
            let updated = owned
                .col_expr(webhook_deliveries::Column::Attempt, Expr::value(attempt))
                .col_expr(
                    webhook_deliveries::Column::StatusCode,
                    Expr::value(Some(i32::from(*status))),
                )
                .col_expr(
                    webhook_deliveries::Column::DeliveredAt,
                    Expr::value(Some(chrono::Utc::now().fixed_offset())),
                )
                .col_expr(
                    webhook_deliveries::Column::NextAttemptAt,
                    Expr::value(None::<chrono::DateTime<chrono::FixedOffset>>),
                )
                .col_expr(
                    webhook_deliveries::Column::LastError,
                    Expr::value(None::<String>),
                )
                .exec(&txn)
                .await?
                .rows_affected;
            (updated, true, false)
        }
        Outcome::Failed { status, error } => {
            warn!(delivery_id = %delivery.id, attempt, %error, "webhook delivery failed");
            let gave_up = attempt >= MAX_ATTEMPTS;
            let next: Option<chrono::DateTime<chrono::FixedOffset>> = if gave_up {
                None
            } else {
                let wait = chrono::Duration::from_std(backoff(attempt))?;
                Some((chrono::Utc::now() + wait).fixed_offset())
            };
            let updated = owned
                .col_expr(webhook_deliveries::Column::Attempt, Expr::value(attempt))
                .col_expr(webhook_deliveries::Column::StatusCode, Expr::value(*status))
                .col_expr(
                    webhook_deliveries::Column::LastError,
                    Expr::value(Some(error.clone())),
                )
                .col_expr(webhook_deliveries::Column::NextAttemptAt, Expr::value(next))
                .exec(&txn)
                .await?
                .rows_affected;
            (updated, false, gave_up)
        }
    };
    if updated == 0 {
        warn!(delivery_id = %delivery.id, "webhook delivery lease lost; result not written");
        return Ok(false);
    }
    // この Webhook のリースを、同じ世代の時だけ空に戻す。切れた後に別の掃き出しが取り直していれば
    // 世代が違うので、その新しいリースは壊さない
    webhooks::Entity::update_many()
        .col_expr(
            webhooks::Column::SendingUntil,
            Expr::value(None::<chrono::DateTime<chrono::FixedOffset>>),
        )
        .filter(webhooks::Column::Id.eq(webhook.id))
        .filter(webhooks::Column::SendingUntil.eq(claim.generation))
        .exec(&txn)
        .await?;
    if delivered {
        if webhook.failure_streak != 0 {
            webhooks::Entity::update_many()
                .col_expr(webhooks::Column::FailureStreak, Expr::value(0i16))
                .filter(webhooks::Column::Id.eq(webhook.id))
                .exec(&txn)
                .await?;
        }
    } else if gave_up {
        give_up(&txn, webhook.id).await?;
    }
    txn.commit().await?;
    Ok(delivered)
}

/// 打ち止めを数え、[`MAX_FAILURE_STREAK`] 回続いたら Webhook を止める。
/// 並行する掃き出しと数え落とさないよう、読み書きを 1 文の UPDATE で行う。
async fn give_up<C: sea_orm::ConnectionTrait>(
    db: &C,
    webhook_id: Uuid,
) -> Result<(), anyhow::Error> {
    let streak = Expr::col(webhooks::Column::FailureStreak).add(1);
    webhooks::Entity::update_many()
        .col_expr(webhooks::Column::FailureStreak, streak.clone())
        .col_expr(
            webhooks::Column::IsActive,
            Expr::col(webhooks::Column::IsActive).and(streak.lt(MAX_FAILURE_STREAK)),
        )
        .filter(webhooks::Column::Id.eq(webhook_id))
        .exec(db)
        .await?;
    Ok(())
}

/// 1 回送る。応答のステータスコードか、送れなかった理由を返す。
async fn send(
    state: &JobState,
    webhook: &webhooks::Model,
    delivery: &webhook_deliveries::Model,
) -> Result<u16, String> {
    // DNS の向き先は登録後に変えられるので、送る直前にも確かめる
    let (url, addresses) = resolve_url(&state.settings, &webhook.url)
        .await
        .map_err(|e| e.to_string())?;
    let client = delivery_client(&url, &addresses)
        .map_err(|e| format!("build client: {}", e.without_url()))?;

    let delivery_id = delivery.id.to_string();
    let mut request = client
        .post(url)
        .header("Content-Type", "application/json")
        .header("X-Task-Event", &delivery.event)
        .header("X-Task-Delivery", &delivery_id);
    let body = if webhook.format == WebhookFormat::Discord {
        let mentions = review_discord_mentions(
            &state.db,
            webhook.project_id,
            &delivery.event,
            &delivery.payload,
            delivery.actor_id,
        )
        .await
        .map_err(|e| format!("resolve discord mentions: {e}"))?;
        // Discord は独自ヘッダを見ないので署名は付けない（URL 自体が秘密）
        serde_json::to_vec(&discord_message_with_mentions(
            &delivery.event,
            &delivery.payload,
            &mentions,
        ))
    } else {
        serde_json::to_vec(&delivery.payload)
    }
    .map_err(|e| format!("serialize payload: {e}"))?;
    if webhook.format != WebhookFormat::Discord {
        let secret = decrypt_secret(&state.settings, &webhook.secret_enc)
            .map_err(|e| format!("decrypt secret: {e}"))?;
        // 再試行を受け手が「古い」と捨てないよう、送るたびに取り直す
        let timestamp = chrono::Utc::now().timestamp();
        request = request
            .header("X-Task-Timestamp", timestamp)
            .header("X-Task-Signature", sign(&secret, &body))
            .header(
                "X-Task-Signature-V2",
                sign_delivery(&secret, &delivery_id, timestamp, &body),
            );
    }

    let response = request
        .body(body)
        .send()
        .await
        .map_err(|e| format!("send: {}", e.without_url()))?;
    Ok(response.status().as_u16())
}

/// 90 日より古い配信履歴を消す。消した件数を返す。
pub async fn purge_old(state: &JobState) -> Result<u64, anyhow::Error> {
    let result = webhook_deliveries::Entity::delete_many()
        .filter(webhook_deliveries::Column::CreatedAt.lt(chrono::Utc::now() - RETENTION))
        .filter(webhook_deliveries::Column::NextAttemptAt.is_null())
        .exec(&state.db)
        .await?;
    Ok(result.rows_affected)
}

/// 掃き出しを [`SWEEP_INTERVAL`] ごとに、履歴の掃除を [`PURGE_INTERVAL`] ごとに回す。
/// shutdown で抜ける。
pub async fn run_sweeper(state: JobState, mut shutdown: watch::Receiver<bool>) {
    let mut interval = tokio::time::interval(SWEEP_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_purge: Option<Instant> = None;
    loop {
        tokio::select! {
            _ = interval.tick() => {
                // 送信と掃除は別々に受け止める（片方の panic でもう片方を止めない）
                match crate::supervise::catch_tick("webhook_delivery", send_pending_once(&state)).await {
                    Some(Ok(0)) | None => {}
                    Some(Ok(n)) => info!(count = n, "webhook deliveries sent"),
                    Some(Err(e)) => warn!(error = %e, "webhook delivery sweep failed"),
                }
                if last_purge.is_none_or(|at| at.elapsed() >= PURGE_INTERVAL) {
                    last_purge = Some(Instant::now());
                    match crate::supervise::catch_tick("webhook_delivery_purge", purge_old(&state)).await {
                        Some(Ok(0)) | None => {}
                        Some(Ok(n)) => info!(count = n, "old webhook deliveries purged"),
                        Some(Err(e)) => warn!(error = %e, "webhook delivery purge failed"),
                    }
                }
            }
            _ = shutdown.changed() => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn delivery_uses_pinned_address_and_preserves_host_without_following_redirects() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // .invalid は DNS では解決できない。接続先の固定を外すと送信が失敗する。
        let url: reqwest::Url = format!("http://webhook.invalid:{}/hook", addr.port())
            .parse()
            .unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let mut chunk = [0; 1024];
                let count = stream.read(&mut chunk).await.unwrap();
                assert_ne!(count, 0);
                request.extend_from_slice(&chunk[..count]);
            }
            stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/private\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
            String::from_utf8(request).unwrap()
        });
        let response = delivery_client(&url, &[addr])
            .unwrap()
            .post(url)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 302);
        let request = server.await.unwrap().to_ascii_lowercase();
        assert!(request.contains(&format!("host: webhook.invalid:{}\r\n", addr.port())));
    }
}
