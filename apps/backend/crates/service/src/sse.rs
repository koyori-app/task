//! SSE の購読の共有と、利用者ごとの同時接続の上限。規則は docs/dev/design/project-events.md。
//!
//! - [`SseHub`]: Redis の pub/sub を process で 1 本の接続にまとめ、届いた発行を process の中で
//!   各 SSE に配る。SSE の数が増えても、Redis の接続は増えない
//! - [`SseLimiter`]: 利用者ごとの SSE の同時接続を数え、上限を超えた新しい接続を断る

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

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

#[derive(Default)]
struct HubState {
    /// Redis との接続の世代。つなぎ直すたびに増える
    generation: u64,
    /// 今の世代の接続が生きているか
    up: bool,
    /// チャンネルの名 → (登録した世代, 配る口)
    channels: HashMap<String, (u64, broadcast::Sender<String>)>,
}

struct HubInner {
    redis: RedisConnection,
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
    pub fn new(redis: RedisConnection) -> Self {
        Self {
            inner: Arc::new(HubInner {
                redis,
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
        let _connecting = self.inner.connecting.lock().await;
        if self.inner.state.lock().expect("sse hub state").up {
            return Ok(());
        }
        let mut pubsub = self.inner.redis.conn.factory().get_async_pubsub().await?;
        for pattern in PATTERNS {
            pubsub.psubscribe(pattern).await?;
        }
        let generation = {
            let mut state = self.inner.state.lock().expect("sse hub state");
            state.generation += 1;
            state.up = true;
            state.generation
        };
        let inner = self.inner.clone();
        tokio::spawn(async move {
            let mut messages = pubsub.into_on_message();
            while let Some(message) = messages.next().await {
                let Ok(payload) = message.get_payload::<String>() else {
                    continue;
                };
                let channel = message.get_channel_name();
                let mut state = inner.state.lock().expect("sse hub state");
                if let Some((registered, sender)) = state.channels.get(channel)
                    && *registered == generation
                    && sender.send(payload).is_err()
                {
                    // 受け手が 1 人も居ない
                    state.channels.remove(channel);
                }
            }
            // 接続が切れた。この世代の購読を終わらせ、次の購読でつなぎ直す
            tracing::warn!(generation, "SSE の Redis の購読が切れた");
            let mut state = inner.state.lock().expect("sse hub state");
            if state.generation == generation {
                state.up = false;
            }
            state
                .channels
                .retain(|_, (registered, _)| *registered != generation);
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
