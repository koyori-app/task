//! SSE の購読の共有と、利用者ごとの同時接続の上限。規則は docs/dev/design/project-events.md。
//!
//! - [`SseHub`]: Redis の pub/sub を process で 1 本の接続にまとめ、届いた発行を process の中で
//!   各 SSE に配る。SSE の数が増えても、Redis の接続は増えない
//! - [`SseLimiter`]: 利用者ごとの SSE の同時接続を数え、上限を超えた新しい接続を断る

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::cache::redis::RedisConnection;
use futures::{Stream, StreamExt};
use tokio::sync::broadcast;
use uuid::Uuid;

/// 1 つのチャンネルで、受け手が読み遅れても溜めておける発行の数。超えた受け手の購読は
/// 終わらせる（受け手はつなぎ直して取り直す。共同編集の更新を落としたまま続けない）。
const CHANNEL_CAPACITY: usize = 256;

/// 購読するチャンネルの型。この hub が配るのはこの型に合うチャンネルだけである。
const PATTERNS: [&str; 2] = [
    crate::project_events::CHANNEL_PATTERN,
    crate::drive_collab::CHANNEL_PATTERN,
];

/// hub の pub/sub の接続の見張り。
#[derive(Clone, Copy, Debug)]
pub struct SseHubConfig {
    /// 接続へ PING を送る間隔（`SSE_PUBSUB_PING_INTERVAL_SECS`）
    pub ping_interval: Duration,
    /// Redis の応答を待つ長さ（`SSE_PUBSUB_PING_TIMEOUT_SECS`）。PING の応答と、
    /// 接続と購読（PSUBSCRIBE）の確認の両方に使う。超えたら切断・失敗として扱う
    pub ping_timeout: Duration,
}

impl SseHubConfig {
    pub fn from_secs(ping_interval_secs: u64, ping_timeout_secs: u64) -> Self {
        Self {
            ping_interval: Duration::from_secs(ping_interval_secs),
            ping_timeout: Duration::from_secs(ping_timeout_secs),
        }
    }
}

#[derive(Default)]
struct HubState {
    /// Redis との接続の世代。つなぎ直すたびに増える
    generation: u64,
    /// 今の世代の接続が生きているか
    up: bool,
    /// 接続の試みが失敗した回数。錠を待つ間に他の試みが失敗したかを見分ける
    failed_attempts: u64,
    /// チャンネルの名 → (登録した世代, 配る口)
    channels: HashMap<String, (u64, broadcast::Sender<String>)>,
}

impl HubState {
    /// `generation` の接続で届いたチャンネルの配る口。登録が無い、または古い世代なら `None`。
    fn sender_for(&self, channel: &str, generation: u64) -> Option<broadcast::Sender<String>> {
        match self.channels.get(channel) {
            Some((registered, sender)) if *registered == generation => Some(sender.clone()),
            _ => None,
        }
    }

    /// `generation` の接続が切れた。その世代の購読だけを終わらせる。
    /// 既に次の世代でつなぎ直していれば、新しい世代の状態と購読には触れない。
    fn end(&mut self, generation: u64) {
        if self.generation == generation {
            self.up = false;
        }
        self.channels
            .retain(|_, (registered, _)| *registered != generation);
    }
}

struct HubInner {
    redis: RedisConnection,
    config: SseHubConfig,
    state: Mutex<HubState>,
    /// つなぎ直しを 1 つにまとめる
    connecting: tokio::sync::Mutex<()>,
}

/// Redis の pub/sub を process で共有する口。
#[derive(Clone)]
pub struct SseHub {
    inner: Arc<HubInner>,
}

impl SseHub {
    pub fn new(redis: RedisConnection, config: SseHubConfig) -> Self {
        Self {
            inner: Arc::new(HubInner {
                redis,
                config,
                state: Mutex::new(HubState::default()),
                connecting: tokio::sync::Mutex::new(()),
            }),
        }
    }

    /// `channel` を購読する。Redis の購読を済ませてから返すので、返った後の発行は取りこぼさない。
    ///
    /// Redis との接続が切れると、その世代の購読はすべて終わる（受け手はつなぎ直す）。
    /// 読み遅れて溜めておける数（[`CHANNEL_CAPACITY`]）を超えた購読も終わる。
    pub async fn subscribe(
        &self,
        channel: String,
    ) -> anyhow::Result<impl Stream<Item = String> + Send + use<>> {
        loop {
            if let Some(subscription) = self.register(&channel) {
                return Ok(futures::stream::unfold(
                    subscription,
                    |mut subscription| async move {
                        let item = subscription.recv().await?;
                        Some((item, subscription))
                    },
                ));
            }
            self.connect().await?;
        }
    }

    /// 今の世代の接続が生きていれば、受け手を登録して返す。
    fn register(&self, channel: &str) -> Option<Subscription> {
        let mut state = self.inner.state.lock().expect("sse hub state");
        if !state.up {
            return None;
        }
        let generation = state.generation;
        let receiver = match state.channels.get(channel) {
            Some((registered, sender)) if *registered == generation => sender.subscribe(),
            _ => {
                let (sender, receiver) = broadcast::channel(CHANNEL_CAPACITY);
                state
                    .channels
                    .insert(channel.to_string(), (generation, sender));
                receiver
            }
        };
        Some(Subscription {
            hub: self.inner.clone(),
            channel: channel.to_string(),
            generation,
            receiver: Some(receiver),
        })
    }

    /// Redis へつなぎ、チャンネルの型を購読し、配る役を起こす。既に生きていれば何もしない。
    async fn connect(&self) -> anyhow::Result<()> {
        let failed_before = self
            .inner
            .state
            .lock()
            .expect("sse hub state")
            .failed_attempts;
        let _connecting = self.inner.connecting.lock().await;
        {
            let state = self.inner.state.lock().expect("sse hub state");
            if state.up {
                return Ok(());
            }
            // 錠を待つ間に他の試みが期限で失敗していれば、続けて試み直さずに誤りで終わる。
            // 試みは期限で必ず終わるので、待つのはその 1 回分までになる。後から来た要求は改めて試す
            if state.failed_attempts != failed_before {
                anyhow::bail!("SSE の Redis の購読をつなげなかった");
            }
        }
        // 接続と購読の確認に期限を設ける。Redis が確認を返さずにソケットを保つと、PSUBSCRIBE は
        // 応答を待ち続ける（redis 1.8.4 の aio::PubSub に期限は無い）。この錠を持ったまま待つと、
        // 後続の全ての SSE が詰まる。錠は、期限で抜けた時に放れる
        let limit = self.inner.config.ping_timeout;
        let established = tokio::time::timeout(limit, async {
            let (mut sink, messages) = self
                .inner
                .redis
                .conn
                .factory()
                .get_async_pubsub()
                .await?
                .split();
            for pattern in PATTERNS {
                sink.psubscribe(pattern).await?;
            }
            anyhow::Ok((sink, messages))
        })
        .await
        .unwrap_or_else(|_| {
            Err(anyhow::anyhow!(
                "SSE の Redis の購読が {limit:?} の内に確かめられなかった"
            ))
        });
        let (mut sink, mut messages) = match established {
            Ok(parts) => parts,
            Err(error) => {
                self.inner
                    .state
                    .lock()
                    .expect("sse hub state")
                    .failed_attempts += 1;
                tracing::warn!(%error, "SSE の Redis の購読をつなげなかった");
                return Err(error);
            }
        };
        let generation = {
            let mut state = self.inner.state.lock().expect("sse hub state");
            state.generation += 1;
            state.up = true;
            state.generation
        };
        let inner = self.inner.clone();
        let config = self.inner.config;
        tokio::spawn(async move {
            let mut ping = tokio::time::interval_at(
                tokio::time::Instant::now() + config.ping_interval,
                config.ping_interval,
            );
            loop {
                tokio::select! {
                    message = messages.next() => {
                        let Some(message) = message else {
                            tracing::warn!(generation, "SSE の Redis の購読が切れた");
                            break;
                        };
                        // 本文は登録のあるチャンネルだけ取り出す。この接続は型に合う全ての発行を
                        // 受ける（共同編集の update は 1 件で最大 512 KiB）
                        let channel = message.get_channel_name();
                        let sender = inner
                            .state
                            .lock()
                            .expect("sse hub state")
                            .sender_for(channel, generation);
                        let Some(sender) = sender else {
                            continue;
                        };
                        let Ok(payload) = message.get_payload::<String>() else {
                            continue;
                        };
                        if sender.send(payload).is_err() {
                            // 受け手が 1 人も居ない
                            let mut state = inner.state.lock().expect("sse hub state");
                            if state
                                .sender_for(channel, generation)
                                .is_some_and(|sender| sender.receiver_count() == 0)
                            {
                                state.channels.remove(channel);
                            }
                        }
                    }
                    _ = ping.tick() => {
                        // 半開きの接続は、発行が届かないまま切れたことにも気づけない。
                        // 応答が来なければ切断として扱い、全ての SSE につなぎ直させる
                        let alive = tokio::time::timeout(
                            config.ping_timeout,
                            sink.ping::<redis::Value>(),
                        )
                        .await;
                        if !matches!(alive, Ok(Ok(_))) {
                            tracing::warn!(generation, "SSE の Redis の購読が PING に応えない");
                            break;
                        }
                    }
                }
            }
            // この世代の購読を終わらせ、次の購読でつなぎ直す
            inner.state.lock().expect("sse hub state").end(generation);
        });
        Ok(())
    }

    /// Redis の購読の接続を張った回数（つなぎ直しを含む）。試験と観測用。
    pub fn connection_generation(&self) -> u64 {
        self.inner.state.lock().expect("sse hub state").generation
    }
}

/// 1 つの SSE の受け手。落ちる時に、最後の受け手ならチャンネルを片付ける。
struct Subscription {
    hub: Arc<HubInner>,
    channel: String,
    generation: u64,
    receiver: Option<broadcast::Receiver<String>>,
}

impl Subscription {
    async fn recv(&mut self) -> Option<String> {
        // 読み遅れ（Lagged）も、接続の切断（Closed）も、購読を終わらせる
        self.receiver.as_mut()?.recv().await.ok()
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        // 先に自分の受け手を落としてから数える
        self.receiver.take();
        let Ok(mut state) = self.hub.state.lock() else {
            return;
        };
        if let Some((registered, sender)) = state.channels.get(&self.channel)
            && *registered == self.generation
            && sender.receiver_count() == 0
        {
            state.channels.remove(&self.channel);
        }
    }
}

/// 利用者ごとの SSE の同時接続の上限。数えは process の中で行う。
#[derive(Clone)]
pub struct SseLimiter {
    per_user: usize,
    counts: Arc<Mutex<HashMap<Uuid, usize>>>,
}

impl SseLimiter {
    /// `per_user` が 0 なら上限を設けない。
    pub fn new(per_user: usize) -> Self {
        Self {
            per_user,
            counts: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// 枠を 1 つ取る。上限に達していれば `None`。返した枠を落とすと数が戻る。
    pub fn try_acquire(&self, user_id: Uuid) -> Option<SsePermit> {
        let mut counts = self.counts.lock().expect("sse limiter");
        let count = counts.entry(user_id).or_insert(0);
        if self.per_user != 0 && *count >= self.per_user {
            if *count == 0 {
                counts.remove(&user_id);
            }
            return None;
        }
        *count += 1;
        Some(SsePermit {
            counts: self.counts.clone(),
            user_id,
        })
    }

    /// 利用者の今の同時接続の数。試験と観測用。
    pub fn active(&self, user_id: Uuid) -> usize {
        self.counts
            .lock()
            .expect("sse limiter")
            .get(&user_id)
            .copied()
            .unwrap_or(0)
    }
}

/// SSE の枠。SSE の応答が終わる（切断・終了・サーバーの停止）と落ち、数が戻る。
pub struct SsePermit {
    counts: Arc<Mutex<HashMap<Uuid, usize>>>,
    user_id: Uuid,
}

impl Drop for SsePermit {
    fn drop(&mut self) {
        let Ok(mut counts) = self.counts.lock() else {
            return;
        };
        if let Some(count) = counts.get_mut(&self.user_id) {
            *count -= 1;
            if *count == 0 {
                counts.remove(&self.user_id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ending_an_old_generation_keeps_the_new_one() {
        let (old, _old_rx) = broadcast::channel::<String>(1);
        let (new, _new_rx) = broadcast::channel::<String>(1);
        let mut state = HubState {
            generation: 2,
            up: true,
            failed_attempts: 0,
            channels: HashMap::from([("a".to_string(), (1, old)), ("b".to_string(), (2, new))]),
        };
        // 古い世代の後始末が、つなぎ直した後に走っても、新しい世代を消さない
        state.end(1);
        assert!(state.up, "新しい世代の接続は生きている");
        assert!(state.sender_for("a", 1).is_none());
        assert!(state.sender_for("b", 2).is_some());
        assert!(
            state.sender_for("b", 1).is_none(),
            "古い世代の発行は配らない"
        );
        // 今の世代が切れれば、全て終わる
        state.end(2);
        assert!(!state.up);
        assert!(state.channels.is_empty());
    }

    #[test]
    fn limiter_refuses_past_the_limit_and_frees_on_drop() {
        let limiter = SseLimiter::new(2);
        let user = Uuid::from_u128(1);
        let other = Uuid::from_u128(2);
        let first = limiter.try_acquire(user).expect("1 本目");
        let second = limiter.try_acquire(user).expect("2 本目");
        assert!(limiter.try_acquire(user).is_none(), "3 本目は断る");
        assert!(
            limiter.try_acquire(other).is_some(),
            "別の利用者には響かない"
        );
        assert_eq!(limiter.active(user), 2);
        drop(first);
        assert_eq!(limiter.active(user), 1);
        let third = limiter.try_acquire(user).expect("落とした分だけ取り直せる");
        drop(second);
        drop(third);
        assert_eq!(limiter.active(user), 0);
        assert!(
            limiter.counts.lock().unwrap().is_empty(),
            "数え終えた利用者は残さない"
        );
    }

    #[test]
    fn limiter_with_zero_has_no_limit() {
        let limiter = SseLimiter::new(0);
        let user = Uuid::from_u128(1);
        let permits: Vec<_> = (0..100)
            .map(|_| limiter.try_acquire(user).expect("上限なし"))
            .collect();
        assert_eq!(limiter.active(user), 100);
        drop(permits);
        assert_eq!(limiter.active(user), 0);
    }
}
