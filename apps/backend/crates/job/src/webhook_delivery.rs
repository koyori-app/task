//! Webhook 配信の掃き出しループ。
//!
//! 配信の行（`webhook_deliveries`）そのものが送信待ちの行列（outbox）で、
//! `next_attempt_at <= now()` の行を拾って送る。積むのは `service::events` の dispatch。
//! 形は `job::notification_email` と同じ（1 行ごとに短いトランザクションで確定する）。

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use sea_orm::{
    ActiveModelTrait,
    ActiveValue::Set,
    ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, QueryTrait, TransactionTrait,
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
/// 対象の id をロック無しで最大 [`BATCH_SIZE`] 件取り、1 行ごとに短いトランザクションで
/// `FOR UPDATE SKIP LOCKED` を取り直して送り、その行の更新を commit する。
/// 他インスタンスが掴んでいる行・その間に済んだ行は取れないので飛ばす。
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
    let ids: Vec<Uuid> = pending
        .select_only()
        .column(webhook_deliveries::Column::Id)
        .order_by_asc(webhook_deliveries::Column::NextAttemptAt)
        .limit(BATCH_SIZE)
        .into_tuple()
        .all(&state.db)
        .await?;

    let mut sent = 0usize;
    for id in ids {
        let txn = state.db.begin().await?;
        let Some(delivery) = due()
            .filter(webhook_deliveries::Column::Id.eq(id))
            .lock_with_behavior(LockType::Update, LockBehavior::SkipLocked)
            .one(&txn)
            .await?
        else {
            continue;
        };
        // 同じ Webhook の送信結果を直列化する。削除側が親行を掴んでいたら
        // 子行を解放して次回に回し、親→子の CASCADE とロック順を競合させない。
        let Some(webhook) = webhooks::Entity::find_by_id(delivery.webhook_id)
            .lock_with_behavior(LockType::Update, LockBehavior::SkipLocked)
            .one(&txn)
            .await?
        else {
            continue;
        };

        let mut active: webhook_deliveries::ActiveModel = delivery.clone().into();
        if !webhook.is_active {
            // 止めた Webhook へは送らない。待ち行列から落とす
            active.next_attempt_at = Set(None);
            active.last_error = Set(Some("webhook is inactive".into()));
            active.update(&txn).await?;
            txn.commit().await?;
            continue;
        }

        let result = send(state, &webhook, &delivery).await;
        let attempt = delivery.attempt + 1;
        active.attempt = Set(attempt);
        match result {
            Ok(status) if (200..300).contains(&status) => {
                active.status_code = Set(Some(i32::from(status)));
                active.delivered_at = Set(Some(chrono::Utc::now().into()));
                active.next_attempt_at = Set(None);
                active.last_error = Set(None);
                active.update(&txn).await?;
                if webhook.failure_streak != 0 {
                    webhooks::Entity::update_many()
                        .col_expr(webhooks::Column::FailureStreak, Expr::value(0i16))
                        .filter(webhooks::Column::Id.eq(webhook.id))
                        .exec(&txn)
                        .await?;
                }
                sent += 1;
            }
            other => {
                let (status, error) = match other {
                    Ok(status) => (Some(i32::from(status)), format!("HTTP {status}")),
                    Err(error) => (None, error),
                };
                warn!(delivery_id = %delivery.id, attempt, %error, "webhook delivery failed");
                active.status_code = Set(status);
                active.last_error = Set(Some(error));
                if attempt < MAX_ATTEMPTS {
                    let wait = chrono::Duration::from_std(backoff(attempt))?;
                    active.next_attempt_at = Set(Some((chrono::Utc::now() + wait).into()));
                    active.update(&txn).await?;
                } else {
                    active.next_attempt_at = Set(None);
                    active.update(&txn).await?;
                    give_up(&txn, webhook.id).await?;
                }
            }
        }
        txn.commit().await?;
    }
    Ok(sent)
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
                match send_pending_once(&state).await {
                    Ok(0) => {}
                    Ok(n) => info!(count = n, "webhook deliveries sent"),
                    Err(e) => warn!(error = %e, "webhook delivery sweep failed"),
                }
                if last_purge.is_none_or(|at| at.elapsed() >= PURGE_INTERVAL) {
                    last_purge = Some(Instant::now());
                    match purge_old(&state).await {
                        Ok(0) => {}
                        Ok(n) => info!(count = n, "old webhook deliveries purged"),
                        Err(e) => warn!(error = %e, "webhook delivery purge failed"),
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
