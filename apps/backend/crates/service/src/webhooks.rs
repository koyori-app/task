//! 外部向け Webhook（docs/dev/features/tasks/10.webhooks.md）。
//!
//! イベントの発火点は [`emit`] で `webhook_deliveries` に 1 行ずつ積むだけ（outbox）。
//! 送信は `job::webhook_delivery` の掃き出しループが行う。

use crate::db_handle::DbConn;
use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use hmac::{Hmac, KeyInit, Mac};
use sea_orm::entity::prelude::Json;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, prelude::Uuid,
};
use sha2::Sha256;

use crate::error::AppError;
use crate::settings::Settings;
use common::ids::ProjectId;
use common::notifications::{TYPE_REVIEW_FINDING_CHANGED, TYPE_REVIEW_ROUND_CREATED};
use entity::{reviews, webhook_deliveries, webhooks};
use payload::webhooks::{CreateWebhookRequest, UpdateWebhookRequest};

pub const EVENT_TASK_CREATED: &str = "task.created";
pub const EVENT_COMMENT_CREATED: &str = "comment.created";
pub const EVENT_REVIEW_ROUND_CREATED: &str = "review.round_created";
pub const EVENT_REVIEW_FINDING_CHANGED: &str = "review.finding_changed";
/// 同じ PR の未対応の指摘がなくなり、修正済みの確認待ちが残った。`review.finding_changed` とは
/// 同時に購読できない（通知のタイミングの選択）
pub const EVENT_REVIEW_READY_FOR_RECHECK: &str = "review.ready_for_recheck";

/// 購読できるイベント。仕様 §3 の残り（task.updated など）は未実装。
pub const EVENTS: &[&str] = &[
    EVENT_TASK_CREATED,
    EVENT_COMMENT_CREATED,
    EVENT_REVIEW_ROUND_CREATED,
    EVENT_REVIEW_FINDING_CHANGED,
    EVENT_REVIEW_READY_FOR_RECHECK,
];

/// secret の最短長。短い secret は署名を推測されやすい
pub const MIN_SECRET_LEN: usize = 16;
/// 1 配信の試行回数の上限（仕様 §5）
pub const MAX_ATTEMPTS: i16 = 5;
/// 打ち止めになった配信がこれだけ続いたら Webhook を止める（仕様 §5）
pub const MAX_FAILURE_STREAK: i16 = 5;

/// 送信先 URL の検証（SSRF 対策）。https 必須（開発設定時のみ localhost の http を許可）、
/// private / link-local / メタデータ宛てと、それらへ解決される名前を拒否する。
/// 作成・更新時と送信直前の両方で呼ぶ（DNS の向き先は後から変えられる）。
pub async fn validate_url(settings: &Settings, raw: &str) -> Result<(), AppError> {
    resolve_url(settings, raw).await.map(|_| ())
}

/// 一度だけ名前解決し、検証した接続先を返す。送信側はこのアドレスへ接続を固定する。
pub async fn resolve_url(
    settings: &Settings,
    raw: &str,
) -> Result<(url::Url, Vec<SocketAddr>), AppError> {
    let parsed = url::Url::parse(raw)
        .map_err(|e| AppError::BadRequestDetail(format!("url が不正です: {e}")))?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return Err(AppError::BadRequestDetail("url は https が必要です".into()));
    }
    let host = parsed
        .host()
        .ok_or_else(|| AppError::BadRequestDetail("url にホストが必要です".into()))?;
    let localhost = match host {
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => IpAddr::V6(ip).to_canonical().is_loopback(),
        url::Host::Domain(name) => name == "localhost",
    };
    if localhost && !settings.webhook_allow_loopback {
        return Err(AppError::BadRequestDetail(
            "loopback は送信先に使えません".into(),
        ));
    }
    if parsed.scheme() == "http" && !localhost {
        return Err(AppError::BadRequestDetail("url は https が必要です".into()));
    }
    let port = parsed.port_or_known_default().expect("http(s) port");
    let addresses = match host {
        url::Host::Ipv4(ip) => vec![SocketAddr::new(ip.into(), port)],
        url::Host::Ipv6(ip) => vec![SocketAddr::new(ip.into(), port)],
        url::Host::Domain(name) => tokio::time::timeout(
            Duration::from_secs(10),
            tokio::net::lookup_host((name, port)),
        )
        .await
        .map_err(|_| AppError::BadRequestDetail("url の名前解決がタイムアウトしました".into()))?
        .map_err(|e| AppError::BadRequestDetail(format!("url の名前解決に失敗しました: {e}")))?
        .collect(),
    };
    validate_addresses(settings.webhook_allow_loopback, &addresses)?;
    if parsed.scheme() == "http"
        && addresses
            .iter()
            .any(|addr| !addr.ip().to_canonical().is_loopback())
    {
        return Err(AppError::BadRequestDetail(
            "http は loopback のみ使用できます".into(),
        ));
    }
    Ok((parsed, addresses))
}

/// 接続先アドレスの検査（private / link-local / メタデータ / CGNAT / loopback の拒否）。
/// favicon プロキシ（`service::favicon`）も同じ規則で使う。
pub fn validate_addresses(allow_loopback: bool, addresses: &[SocketAddr]) -> Result<(), AppError> {
    if addresses.is_empty() {
        return Err(AppError::BadRequestDetail(
            "url の接続先がありません".into(),
        ));
    }
    for addr in addresses {
        let ip = addr.ip().to_canonical();
        if ip.is_loopback() {
            if allow_loopback {
                continue;
            }
            return Err(AppError::BadRequestDetail(
                "loopback は送信先に使えません".into(),
            ));
        }
        let restricted = match ip {
            IpAddr::V4(ip) => {
                let octets = ip.octets();
                ip.is_private()
                    || ip.is_link_local()
                    || ip.is_unspecified()
                    || ip.is_broadcast()
                    || ip.is_multicast()
                    || octets[0] == 0
                    || (octets[0] == 100 && (64..128).contains(&octets[1]))
                    || octets[0] >= 240
            }
            IpAddr::V6(ip) => {
                let s = ip.segments();
                ip.is_unspecified()
                    || ip.is_unique_local()
                    || ip.is_unicast_link_local()
                    || ip.is_multicast()
                    // NAT64（64:ff9b::/96 と、ローカル用の 64:ff9b:1::/48）
                    || (s[0] == 0x64 && s[1] == 0xff9b && (s[2] == 1 || s[2..6] == [0; 4]))
                    // 6to4 と Teredo。どちらも内部の IPv4 を埋め込める
                    || s[0] == 0x2002
                    || (s[0] == 0x2001 && s[1] == 0)
                    // IPv4 互換（::/96）と IPv4-translated（::ffff:0:0:0/96）
                    || s[..6] == [0; 6]
                    || s[..6] == [0, 0, 0, 0, 0xffff, 0]
                    || (s[0] & 0xffc0) == 0xfec0
            }
        };
        if restricted {
            return Err(AppError::BadRequestDetail(
                "private / link-local IP は送信先に使えません".into(),
            ));
        }
    }
    Ok(())
}

pub fn validate_events(events: &[String]) -> Result<(), AppError> {
    if events.is_empty() {
        return Err(AppError::BadRequestDetail(
            "events を 1 つ以上指定してください".into(),
        ));
    }
    if let Some(unknown) = events.iter().find(|e| !EVENTS.contains(&e.as_str())) {
        return Err(AppError::BadRequestDetail(format!(
            "events に未知の値があります（受け取った値: {unknown}。使える値: {}）",
            EVENTS.join(", ")
        )));
    }
    let has = |event: &str| events.iter().any(|e| e == event);
    if has(EVENT_REVIEW_FINDING_CHANGED) && has(EVENT_REVIEW_READY_FOR_RECHECK) {
        return Err(AppError::BadRequestDetail(format!(
            "{EVENT_REVIEW_FINDING_CHANGED} と {EVENT_REVIEW_READY_FOR_RECHECK} は同時に指定できません"
        )));
    }
    Ok(())
}

pub fn validate_secret(secret: &str) -> Result<(), AppError> {
    if secret.chars().count() >= MIN_SECRET_LEN {
        Ok(())
    } else {
        Err(AppError::BadRequestDetail(format!(
            "secret は {MIN_SECRET_LEN} 文字以上にしてください"
        )))
    }
}

/// secret の暗号化鍵。`totp_encryption_key` は起動に必須の設定なので、
/// GitHub App を設定していない環境でも Webhook を使える。
fn secret_key(settings: &Settings) -> &str {
    &settings.totp_encryption_key
}

pub fn encrypt_secret(settings: &Settings, secret: &str) -> Result<String, AppError> {
    auth_core::crypto::encrypt_token(secret_key(settings), secret).map_err(AppError::Internal)
}

pub fn decrypt_secret(settings: &Settings, secret_enc: &str) -> Result<String, AppError> {
    auth_core::crypto::decrypt_token(secret_key(settings), secret_enc).map_err(AppError::Internal)
}

/// `X-Task-Signature` の値（`sha256=<hex(HMAC-SHA256(secret, body))>`）。
/// 再送を見分けられない旧い署名で、[`sign_delivery`] への移行期間のあいだ残す。
pub fn sign(secret: &str, body: &[u8]) -> String {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

/// `X-Task-Signature-V2` の値
/// （`sha256=<hex(HMAC-SHA256(secret, "{delivery_id}.{timestamp}.{body}"))>`）。
/// `delivery_id` と `timestamp` には、ヘッダーで送る値をそのまま渡す。
pub fn sign_delivery(secret: &str, delivery_id: &str, timestamp: i64, body: &[u8]) -> String {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(format!("{delivery_id}.{timestamp}.").as_bytes());
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

/// 試行 `attempt` 回を終えたあと、次の試行までの待ち（仕様 §5: 即時 / 30s / 5m / 30m / 2h）。
pub fn backoff(attempt: i16) -> Duration {
    match attempt {
        i16::MIN..=0 => Duration::ZERO,
        1 => Duration::from_secs(30),
        2 => Duration::from_secs(5 * 60),
        3 => Duration::from_secs(30 * 60),
        _ => Duration::from_secs(2 * 60 * 60),
    }
}

fn clip(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    let mut out: String = value.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

fn str_at<'a>(payload: &'a Json, pointer: &str) -> &'a str {
    payload
        .pointer(pointer)
        .and_then(Json::as_str)
        .unwrap_or("")
}

/// Discord の embed の見出しと色。イベント名（`review.round_created` など）は
/// 利用者に意味が通じないので見出しに使わない。色は Discord の標準パレットから選ぶ
fn discord_style(event: &str) -> (&'static str, u32) {
    match event {
        EVENT_TASK_CREATED => ("タスクの作成", 0x2ecc71),
        EVENT_COMMENT_CREATED => ("コメントの追加", 0x3498db),
        EVENT_REVIEW_ROUND_CREATED => ("レビューの投稿", 0x9b59b6),
        EVENT_REVIEW_FINDING_CHANGED => ("レビュー指摘の更新", 0xe67e22),
        EVENT_REVIEW_READY_FOR_RECHECK => ("再レビュー待ち", 0x1abc9c),
        _ => ("Koyori の通知", 0x95a5a6),
    }
}

/// Discord の `content` 上限（2000 文字）と、`allowed_mentions.users` の上限（100 件）
const MAX_DISCORD_CONTENT_CHARS: usize = 2000;
const MAX_DISCORD_MENTIONS: usize = 100;
/// メンションが多いときでも本文の先頭に残す要約の文字数
const MIN_DISCORD_SUMMARY_CHARS: usize = 200;

/// Discord の利用者 ID（snowflake: 1〜20 桁の ASCII 数字）か。
/// メンション構文 `<@id>` へ埋め込む前に確かめ、任意文字列や `@everyone` の混入を防ぐ。
pub(crate) fn is_discord_snowflake(id: &str) -> bool {
    !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit())
}

/// レビュー系イベントの Discord Webhook 送信時にメンションする Discord 利用者 ID を返す。
///
/// 送信時に引くことで、`format=json` の payload や配信履歴に Discord の利用者 ID を残さず、
/// R1 起票直後に要約ジョブが解決した PR 作成者や、配信前の設定変更・連携解除も反映する。
pub async fn review_discord_mentions<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    event: &str,
    payload: &Json,
    actor_id: Option<Uuid>,
) -> Result<Vec<String>, AppError> {
    if !matches!(
        event,
        EVENT_REVIEW_ROUND_CREATED | EVENT_REVIEW_FINDING_CHANGED | EVENT_REVIEW_READY_FOR_RECHECK
    ) {
        return Ok(Vec::new());
    }
    let Some(review_id) = payload
        .get("review_id")
        .and_then(Json::as_str)
        .and_then(|s| Uuid::parse_str(s).ok())
    else {
        return Ok(Vec::new());
    };
    let Some(review) = reviews::Entity::find_by_id(review_id)
        .filter(reviews::Column::ProjectId.eq(project_id))
        .one(db)
        .await?
    else {
        return Ok(Vec::new());
    };
    // 操作者は配信に積んだ利用者 ID で除く。列を足す前に積んだ配信は payload の `actor.id` に頼る
    // （旧形式で `actor_id` も `actor.id` も持たない `review.finding_changed` の配信では除けない）
    let actor_id = actor_id.or_else(|| {
        payload
            .pointer("/actor/id")
            .and_then(Json::as_str)
            .and_then(|s| Uuid::parse_str(s).ok())
    });
    let recipients = if event == EVENT_REVIEW_READY_FOR_RECHECK {
        crate::notifications::review_round_authors(db, &review, actor_id).await?
    } else {
        let include_round_subscribers = event == EVENT_REVIEW_ROUND_CREATED;
        crate::notifications::review_recipients(db, &review, actor_id, include_round_subscribers)
            .await?
            .0
    };
    crate::notifications::discord_mentions(db, project_id, recipients).await
}

/// Discord の Incoming Webhook に送る本文（`content` + `allowed_mentions` + `embeds`）。
///
/// レビュー系の要約は通知メールの件名・本文 1 行目と同じ文言にする。
pub fn discord_message(event: &str, payload: &Json) -> Json {
    discord_message_with_mentions(event, payload, &[])
}

/// メンション対象（Discord の利用者 ID）付きの Discord Incoming Webhook 本文を組み立てる。
pub fn discord_message_with_mentions(event: &str, payload: &Json, mentions: &[String]) -> Json {
    let (summary, detail) = match event {
        EVENT_REVIEW_ROUND_CREATED | EVENT_REVIEW_FINDING_CHANGED => {
            // in-app の payload は actor を名前の文字列で持つ（Webhook では id つきの object）
            let mut flat = payload.clone();
            if let Some(name) = payload.pointer("/actor/username").cloned() {
                flat["actor"] = name;
            }
            let notification_type = if event == EVENT_REVIEW_ROUND_CREATED {
                TYPE_REVIEW_ROUND_CREATED
            } else {
                TYPE_REVIEW_FINDING_CHANGED
            };
            crate::notification_email::subject_and_line(notification_type, &flat, None)
        }
        EVENT_REVIEW_READY_FOR_RECHECK => {
            let number = payload.get("pr_number").cloned().unwrap_or_default();
            let fixed = payload.get("fixed_count").cloned().unwrap_or_default();
            (
                format!("[Koyori] PR #{number} が再レビュー待ちです"),
                format!("未対応の指摘がなくなりました。修正済みの {fixed} 件を確認してください。"),
            )
        }
        EVENT_TASK_CREATED => {
            let seq = payload.pointer("/task/seq_id").cloned().unwrap_or_default();
            let title = str_at(payload, "/task/title");
            (
                format!("[Koyori] タスク #{seq} {title} が作成されました"),
                format!(
                    "ステータス: {} / 優先度: {}",
                    str_at(payload, "/task/status"),
                    str_at(payload, "/task/priority")
                ),
            )
        }
        EVENT_COMMENT_CREATED => {
            let seq = payload.pointer("/task/seq_id").cloned().unwrap_or_default();
            (
                format!(
                    "[Koyori] #{seq} {} に {} がコメントしました",
                    str_at(payload, "/task/title"),
                    str_at(payload, "/comment/author")
                ),
                str_at(payload, "/comment/body").to_string(),
            )
        }
        other => (format!("[Koyori] {other}"), String::new()),
    };

    // Discord は空の value を持つ field を受け付けない
    let mut fields = Vec::new();
    for (name, pointer) in [
        ("プロジェクト", "/project/name"),
        ("実行者", "/actor/username"),
    ] {
        let value = str_at(payload, pointer);
        if !value.is_empty() {
            fields.push(
                serde_json::json!({ "name": name, "value": clip(value, 1024), "inline": true }),
            );
        }
    }
    let (title, color) = discord_style(event);
    // content は 2000 文字、embed の description は 4096 文字が Discord の上限
    let mut embed = serde_json::json!({
        "title": title,
        "color": color,
        "description": clip(&detail, 4096),
        "fields": fields,
    });
    // Discord は ISO 8601 の timestamp を投稿時刻として出す。無い payload では付けない
    if let Some(timestamp) = payload.get("timestamp").and_then(Json::as_str) {
        embed["timestamp"] = timestamp.into();
    }

    // タグが途中で切れない範囲で先頭に `<@id> ` を並べ、入れた ID だけを allowed_mentions に載せる
    let mention_budget = MAX_DISCORD_CONTENT_CHARS
        .saturating_sub(summary.chars().count().min(MIN_DISCORD_SUMMARY_CHARS));
    let mut seen = HashSet::new();
    let mut allowed_users = Vec::new();
    let mut prefix = String::new();
    for id in mentions {
        if allowed_users.len() >= MAX_DISCORD_MENTIONS {
            break;
        }
        if !is_discord_snowflake(id) || !seen.insert(id.as_str()) {
            continue;
        }
        let token = format!("<@{id}> ");
        if prefix.len() + token.len() > mention_budget {
            break;
        }
        prefix.push_str(&token);
        allowed_users.push(id.clone());
    }
    let content = format!("{prefix}{summary}");

    serde_json::json!({
        "content": clip(&content, MAX_DISCORD_CONTENT_CHARS),
        "allowed_mentions": {
            "parse": [],
            "users": allowed_users,
        },
        "embeds": [embed],
    })
}

const DEFAULT_DELIVERY_LIMIT: u64 = 50;

/// 他プロジェクトの ID を渡されても存在を漏らさない（404）。
async fn find_webhook<C: ConnectionTrait>(
    db: &C,
    project_id: ProjectId,
    id: Uuid,
) -> Result<webhooks::Model, AppError> {
    webhooks::Entity::find_by_id(id)
        .filter(webhooks::Column::ProjectId.eq(project_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)
}

pub async fn list_webhooks<C: DbConn>(
    db: &C,
    project_id: ProjectId,
) -> Result<Vec<webhooks::Model>, AppError> {
    let db = db.conn();
    Ok(webhooks::Entity::find()
        .filter(webhooks::Column::ProjectId.eq(project_id))
        .order_by_asc(webhooks::Column::CreatedAt)
        .all(db)
        .await?)
}

pub async fn create_webhook<C: DbConn>(
    db: &C,
    settings: &Settings,
    project_id: ProjectId,
    created_by: Uuid,
    payload: CreateWebhookRequest,
) -> Result<webhooks::Model, AppError> {
    let db = db.conn();
    validate_url(settings, &payload.url).await?;
    validate_secret(&payload.secret)?;
    validate_events(&payload.events)?;

    Ok(webhooks::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id.into()),
        url: Set(payload.url),
        secret_enc: Set(encrypt_secret(settings, &payload.secret)?),
        events: Set(payload.events),
        format: Set(payload
            .format
            .unwrap_or(entity::webhooks::WebhookFormat::Json)),
        is_active: Set(true),
        failure_streak: Set(0),
        created_by: Set(created_by),
        created_at: Set(chrono::Utc::now().into()),
        sending_until: Set(None),
    }
    .insert(db)
    .await?)
}

pub async fn update_webhook<C: DbConn>(
    db: &C,
    settings: &Settings,
    project_id: ProjectId,
    id: Uuid,
    payload: UpdateWebhookRequest,
) -> Result<webhooks::Model, AppError> {
    let db = db.conn();
    let webhook = find_webhook(db, project_id, id).await?;

    let mut active: webhooks::ActiveModel = webhook.into();
    if let Some(url) = payload.url {
        validate_url(settings, &url).await?;
        active.url = Set(url);
    }
    if let Some(secret) = payload.secret {
        validate_secret(&secret)?;
        active.secret_enc = Set(encrypt_secret(settings, &secret)?);
    }
    if let Some(events) = payload.events {
        validate_events(&events)?;
        active.events = Set(events);
    }
    if let Some(format) = payload.format {
        active.format = Set(format);
    }
    if let Some(is_active) = payload.is_active {
        active.is_active = Set(is_active);
        if is_active {
            // 止まった Webhook を戻したら数え直す（すぐにまた止まらないように）
            active.failure_streak = Set(0);
        }
    }
    Ok(active.update(db).await?)
}

pub async fn delete_webhook<C: DbConn>(
    db: &C,
    project_id: ProjectId,
    id: Uuid,
) -> Result<(), AppError> {
    let db = db.conn();
    let webhook = find_webhook(db, project_id, id).await?;
    webhooks::Entity::delete_by_id(webhook.id).exec(db).await?;
    Ok(())
}

pub async fn list_webhook_deliveries<C: DbConn>(
    db: &C,
    project_id: ProjectId,
    id: Uuid,
    limit: Option<u64>,
) -> Result<Vec<webhook_deliveries::Model>, AppError> {
    let db = db.conn();
    let webhook = find_webhook(db, project_id, id).await?;
    Ok(webhook_deliveries::Entity::find()
        .filter(webhook_deliveries::Column::WebhookId.eq(webhook.id))
        .order_by_desc(webhook_deliveries::Column::CreatedAt)
        .order_by_desc(webhook_deliveries::Column::Id)
        .limit(limit.unwrap_or(DEFAULT_DELIVERY_LIMIT))
        .all(db)
        .await?)
}

pub async fn redeliver_webhook_delivery<C: DbConn>(
    db: &C,
    project_id: ProjectId,
    id: Uuid,
    delivery_id: Uuid,
) -> Result<webhook_deliveries::Model, AppError> {
    let db = db.conn();
    let webhook = find_webhook(db, project_id, id).await?;
    let original = webhook_deliveries::Entity::find_by_id(delivery_id)
        .filter(webhook_deliveries::Column::WebhookId.eq(webhook.id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;

    let now = chrono::Utc::now();
    Ok(webhook_deliveries::ActiveModel {
        id: Set(Uuid::new_v4()),
        webhook_id: Set(webhook.id),
        event: Set(original.event),
        payload: Set(original.payload),
        status_code: Set(None),
        attempt: Set(0),
        next_attempt_at: Set(Some(now.into())),
        last_error: Set(None),
        delivered_at: Set(None),
        created_at: Set(now.into()),
        actor_id: Set(original.actor_id),
    }
    .insert(db)
    .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_resolved_address_must_be_allowed() {
        let public: SocketAddr = "93.184.216.34:443".parse().unwrap();
        assert!(validate_addresses(false, &[public]).is_ok());
        for allowed in [
            "100.63.255.255:443",
            "100.128.0.0:443",
            "[64:ff9b:2::1]:443",
            "[2001:db8::1]:443",
            "[2001:4860:4860::8888]:443",
            "[2003::1]:443",
        ] {
            assert!(validate_addresses(false, &[allowed.parse().unwrap()]).is_ok());
        }
        assert!(validate_addresses(false, &[]).is_err());
        for blocked in [
            "10.0.0.1:443",
            "169.254.169.254:443",
            "100.64.0.1:443",
            "100.127.255.254:443",
            "240.0.0.1:443",
            "0.0.0.0:443",
            "[::ffff:10.0.0.1]:443",
            "[::ffff:169.254.169.254]:443",
            "[fc00::1]:443",
            "[fe80::1]:443",
            "[64:ff9b::10.0.0.1]:443",
            "[64:ff9b:1::a9fe:a9fe]:443",
            "[64:ff9b:1:ffff::1]:443",
            "[2002:a00:1::]:443",
            "[2002:a9fe:a9fe::1]:443",
            "[2001:0:4136:e378:8000:63bf:3fff:fdd2]:443",
            "[::a9fe:a9fe]:443",
            "[::ffff:0:a9fe:a9fe]:443",
            "[fec0::1]:443",
            "[::]:443",
        ] {
            let blocked = blocked.parse().unwrap();
            for addresses in [[public, blocked], [blocked, public]] {
                assert!(validate_addresses(false, &addresses).is_err());
                assert!(validate_addresses(true, &addresses).is_err());
            }
        }
        for loopback in ["127.0.0.1:443", "[::1]:443", "[::ffff:127.0.0.1]:443"] {
            let addresses = [public, loopback.parse().unwrap()];
            assert!(validate_addresses(false, &addresses).is_err());
            assert!(validate_addresses(true, &addresses).is_ok());
        }
    }

    #[test]
    fn backoff_follows_spec() {
        let secs: Vec<u64> = (0..=5).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(secs, vec![0, 30, 300, 1800, 7200, 7200]);
    }

    /// 期待値は `openssl dgst -sha256 -hmac` で計算した。
    #[test]
    fn sign_delivery_covers_id_timestamp_and_body() {
        const ID: &str = "0190b6c0-0000-7000-8000-000000000001";
        let (secret, body) = ("secret-key-0123456789", br#"{"event":"task.created"}"#);
        let signature = sign_delivery(secret, ID, 1_700_000_000, body);
        assert_eq!(
            signature,
            "sha256=bb8ecf5ca67e6713157057412c22aabcfd7ee9850f2b3fc6e9ffc2de79ab9d9e"
        );
        let other_id = "0190b6c0-0000-7000-8000-000000000002";
        for changed in [
            sign_delivery(secret, other_id, 1_700_000_000, body),
            sign_delivery(secret, ID, 1_700_000_001, body),
            sign_delivery(secret, ID, 1_700_000_000, b"{}"),
            sign(secret, body),
        ] {
            assert_ne!(changed, signature);
        }
        // 時刻と本文の境は動かない
        assert_ne!(
            sign_delivery(secret, ID, 1, b"2.x"),
            sign_delivery(secret, ID, 12, b"x")
        );
    }

    /// RFC 4231 ではなく広く引かれる既知ベクタ（Wikipedia の HMAC 例）。
    #[test]
    fn sign_matches_known_vector() {
        assert_eq!(
            sign("key", b"The quick brown fox jumps over the lazy dog"),
            "sha256=f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8"
        );
    }

    #[test]
    fn discord_message_for_review_reuses_mail_subject() {
        let payload = serde_json::json!({
            "event": "review.round_created",
            "project": {"id": Uuid::nil(), "key": "KOY", "name": "Koyori"},
            "actor": {"id": Uuid::nil(), "username": "alice"},
            "pr_number": 618,
            "round": 2,
            "reviewer": "alice",
            "counts": {"high": 1, "medium": 0, "low": 0, "nit": 0},
        });
        let message = discord_message(EVENT_REVIEW_ROUND_CREATED, &payload);
        assert_eq!(
            message["content"],
            "[Koyori] PR #618 のレビュー R2（high 1 / medium 0 / low 0 / nit 0）"
        );
        let embed = &message["embeds"][0];
        assert_eq!(embed["title"], "レビューの投稿");
        assert_eq!(embed["color"], 0x9b59b6);
        assert!(
            embed["description"]
                .as_str()
                .unwrap()
                .starts_with("alice が")
        );
        assert_eq!(embed["fields"].as_array().unwrap().len(), 2);
    }

    // 見出しにイベント名が出て、色も全部同じで見分けが付かなかった
    #[test]
    fn discord_embed_uses_readable_title_and_distinct_color_per_event() {
        let mut colors = std::collections::HashSet::new();
        for event in EVENTS {
            let embed = &discord_message(event, &serde_json::json!({}))["embeds"][0];
            let title = embed["title"].as_str().unwrap();
            assert_ne!(title, *event);
            assert!(!title.contains('.'), "{event}: {title}");
            assert!(colors.insert(embed["color"].as_u64().unwrap()), "{event}");
        }
    }

    #[test]
    fn discord_embed_carries_the_event_timestamp() {
        let payload = serde_json::json!({
            "timestamp": "2026-10-20T01:23:45Z",
            "task": {"seq_id": 3, "title": "t"},
        });
        let embed = &discord_message(EVENT_TASK_CREATED, &payload)["embeds"][0];
        assert_eq!(embed["timestamp"], "2026-10-20T01:23:45Z");
        let without = &discord_message(EVENT_TASK_CREATED, &serde_json::json!({}))["embeds"][0];
        assert!(without.get("timestamp").is_none());
    }

    #[test]
    fn discord_message_clips_long_comment_and_drops_empty_fields() {
        let payload = serde_json::json!({
            "task": {"seq_id": 3, "title": "t"},
            "comment": {"author": "bob", "body": "あ".repeat(5000)},
        });
        let message = discord_message(EVENT_COMMENT_CREATED, &payload);
        assert_eq!(
            message["content"],
            "[Koyori] #3 t に bob がコメントしました"
        );
        let description = message["embeds"][0]["description"].as_str().unwrap();
        assert_eq!(description.chars().count(), 4096);
        assert!(
            message["embeds"][0]["fields"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn discord_message_with_mentions_prefixes_content_and_whitelists_users() {
        let payload = serde_json::json!({
            "event": "review.round_created",
            "project": {"id": Uuid::nil(), "key": "KOY", "name": "Koyori"},
            "actor": {"id": Uuid::nil(), "username": "alice"},
            "pr_number": 619,
            "round": 1,
            "reviewer": "alice",
            "counts": {"high": 1, "medium": 0, "low": 0, "nit": 0},
        });
        let mentions = vec![
            "123456789012345678".to_string(),
            "123456789012345678".to_string(),
            "@everyone".to_string(),
            String::new(),
            "987654321098765432".to_string(),
        ];
        let message =
            discord_message_with_mentions(EVENT_REVIEW_ROUND_CREATED, &payload, &mentions);
        assert_eq!(
            message["content"],
            "<@123456789012345678> <@987654321098765432> [Koyori] PR #619 のレビュー R1（high 1 / medium 0 / low 0 / nit 0）"
        );
        assert_eq!(
            message["allowed_mentions"],
            serde_json::json!({
                "parse": [],
                "users": ["123456789012345678", "987654321098765432"],
            })
        );
    }

    #[test]
    fn discord_message_with_mentions_caps_users_and_never_cuts_mention_tags() {
        let payload = serde_json::json!({
            "event": "review.round_created",
            "pr_number": 619,
            "round": 1,
            "reviewer": "alice",
            "counts": {"high": 0, "medium": 1, "low": 0, "nit": 0},
        });
        // Discord の allowed_mentions.users 上限（100）かつ 2000 文字上限を越える件数
        let mentions: Vec<String> = (0..110)
            .map(|i| format!("{:019}", 100_000_000_000_000_000u64 + i))
            .collect();
        let message =
            discord_message_with_mentions(EVENT_REVIEW_ROUND_CREATED, &payload, &mentions);
        let content = message["content"].as_str().unwrap();
        let users = message["allowed_mentions"]["users"].as_array().unwrap();
        assert!(content.chars().count() <= MAX_DISCORD_CONTENT_CHARS);
        assert!(users.len() <= MAX_DISCORD_MENTIONS);
        assert!(!users.is_empty());
        for user in users {
            let id = user.as_str().unwrap();
            assert!(content.contains(&format!("<@{id}> ")));
        }
        assert!(content.contains("[Koyori] PR #619"));
    }

    #[test]
    fn events_must_be_known_and_non_empty() {
        assert!(validate_events(&[]).is_err());
        assert!(validate_events(&["task.updated".into()]).is_err());
        assert!(validate_events(&["task.created".into(), "review.round_created".into()]).is_ok());
    }

    #[test]
    fn finding_events_are_mutually_exclusive() {
        let events = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        for alone in [EVENT_REVIEW_FINDING_CHANGED, EVENT_REVIEW_READY_FOR_RECHECK] {
            assert!(validate_events(&events(&[EVENT_TASK_CREATED, alone])).is_ok());
        }
        let Err(AppError::BadRequestDetail(message)) = validate_events(&events(&[
            EVENT_REVIEW_READY_FOR_RECHECK,
            EVENT_TASK_CREATED,
            EVENT_REVIEW_FINDING_CHANGED,
        ])) else {
            panic!("両方式の同時指定は 400");
        };
        assert_eq!(
            message,
            "review.finding_changed と review.ready_for_recheck は同時に指定できません"
        );
    }

    #[test]
    fn discord_message_for_ready_for_recheck_names_the_pr_and_the_fixed_count() {
        let payload = serde_json::json!({"pr_number": 618, "fixed_count": 3});
        let message = discord_message(EVENT_REVIEW_READY_FOR_RECHECK, &payload);
        assert_eq!(message["content"], "[Koyori] PR #618 が再レビュー待ちです");
        let embed = &message["embeds"][0];
        assert_eq!(embed["title"], "再レビュー待ち");
        assert_eq!(embed["color"], 0x1abc9c);
        assert_eq!(
            embed["description"],
            "未対応の指摘がなくなりました。修正済みの 3 件を確認してください。"
        );
    }
}
