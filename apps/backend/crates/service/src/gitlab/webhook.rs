//! GitLab の Webhook の受け取りの検め（署名と `webhook-timestamp`、ヘッダーの大きさ）。
//!
//! 署名の計算と比べは `forge-gitlab`（定数時間、空白区切りの複数の署名のどれかが合えば通す）。
//! ここは、本文を JSON として読む**前**に呼ぶ検めの組み立てと、受け取りの大きさの上限を持つ。
//! `X-Gitlab-Token`（旧い秘密の字）は見ない。
//!
//! # 上限と許し幅の訳
//!
//! - 本文は 2 MiB。GitHub と Forgejo の受け口が使う axum の既定の上限（2 MB）に揃え、
//!   既定に頼らず明に書く。GitLab の push の event は 1 回に最大 20 コミットで、これを大きく超えない。
//! - `webhook-signature` は 512 バイト。GitLab は `v1,` と base64 の 44 字を一つだけ送る（47 字）。
//!   `forge-gitlab` の検めは候補の数にも長さにも上限を持たないので、使う側で縛る。
//!   512 バイトは候補が 10 個ほど並ぶ余裕で、HMAC を数十回走らせる入力は通さない。
//! - `webhook-id` は 128 バイト（GitLab は UUID を送る）。重複の鍵として DB に入るので縛る。
//! - `webhook-timestamp` は 20 バイト（秒の Unix 時刻は 10 桁）。
//! - `webhook-timestamp` の許し幅は過去にも未来にも 300 秒。GitLab の文書は値を挙げず、
//!   5 分は Standard Webhooks の勧めの値（`forge-gitlab` の既定）。GitLab 側の時計の
//!   ずれと配信の遅れを許し、再送の窓を長くしすぎない釣り合いである。
//!
//! 署名の検めを通らない理由は呼び側に細かく返さない（どれも `401`）。

use auth_core::crypto::decrypt_token;
use forge_gitlab::webhook::{
    DEFAULT_TOLERANCE_SECS, SignatureError, SigningToken, verify_signature,
};

pub use forge_gitlab::webhook::{
    EVENT_HEADER, WEBHOOK_ID_HEADER, WEBHOOK_SIGNATURE_HEADER, WEBHOOK_TIMESTAMP_HEADER,
};

/// 受け取る本文の上限（バイト）。
pub const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
/// `webhook-signature` の上限（バイト）。
pub const MAX_SIGNATURE_HEADER_BYTES: usize = 512;
/// `webhook-id` の上限（バイト）。
pub const MAX_ID_HEADER_BYTES: usize = 128;
/// `webhook-timestamp` の上限（バイト）。
pub const MAX_TIMESTAMP_HEADER_BYTES: usize = 20;
/// `X-Gitlab-Event` の上限（バイト）。
pub const MAX_EVENT_HEADER_BYTES: usize = 64;
/// `webhook-timestamp` の過去と未来に許す幅（秒）。
pub const TIMESTAMP_TOLERANCE_SECS: u64 = DEFAULT_TOLERANCE_SECS;

/// 受け取りを断る理由。呼び側は区別せず `401` にする（ログにだけ出す）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Rejection {
    /// 署名に要るヘッダーが無い・空・大きさの上限を超える・字として読めない。
    #[error("webhook header is missing or malformed")]
    Header,
    /// 保存した署名の token が読めない（鍵の取り違えなど）。
    #[error("stored signing token could not be read")]
    Secret,
    /// 時刻か署名が合わない。
    #[error("webhook signature check failed: {0}")]
    Signature(SignatureError),
}

/// 検めに使うヘッダーの値。
#[derive(Debug, Clone, Copy)]
pub struct DeliveryHeaders<'a> {
    pub id: &'a str,
    pub timestamp: &'a str,
    pub signature: &'a str,
}

impl<'a> DeliveryHeaders<'a> {
    /// ヘッダーの値の大きさを縛る。空と上限超えは断る。
    pub fn new(id: &'a str, timestamp: &'a str, signature: &'a str) -> Result<Self, Rejection> {
        let ok = |value: &str, max: usize| !value.is_empty() && value.len() <= max;
        if ok(id, MAX_ID_HEADER_BYTES)
            && ok(timestamp, MAX_TIMESTAMP_HEADER_BYTES)
            && ok(signature, MAX_SIGNATURE_HEADER_BYTES)
        {
            Ok(Self {
                id,
                timestamp,
                signature,
            })
        } else {
            Err(Rejection::Header)
        }
    }
}

/// 配信の署名と時刻を確かめる。`body` は受け取ったままの本文で、JSON として読む前に呼ぶこと。
///
/// `secret_enc` は連携の行の `webhook_secret_enc`（暗号化した `whsec_{base64}`）。
pub fn verify_delivery(
    encryption_key: &str,
    secret_enc: &str,
    headers: &DeliveryHeaders<'_>,
    body: &[u8],
    now: i64,
) -> Result<(), Rejection> {
    let token = decrypt_token(encryption_key, secret_enc)
        .ok()
        .and_then(|plain| SigningToken::parse(&plain).ok())
        .ok_or(Rejection::Secret)?;
    verify_signature(
        &token,
        headers.id,
        headers.timestamp,
        headers.signature,
        body,
        now,
        TIMESTAMP_TOLERANCE_SECS,
    )
    .map_err(Rejection::Signature)
}

/// 積むジョブの `event`。GitHub の event 名と混ざらぬよう `gitlab:` を前に付ける。
/// 長すぎる・読めない字は `gitlab:unknown` にする。
pub fn job_event(event_header: Option<&str>) -> String {
    let name = event_header
        .filter(|value| {
            !value.is_empty()
                && value.len() <= MAX_EVENT_HEADER_BYTES
                && value.chars().all(|c| c.is_ascii_graphic() || c == ' ')
        })
        .unwrap_or("unknown");
    format!("{JOB_EVENT_PREFIX}{name}")
}

/// 積むジョブの `event` の前置き。処理する側はこれで GitLab の受け取りを見分ける。
pub const JOB_EVENT_PREFIX: &str = "gitlab:";

#[cfg(test)]
mod tests {
    use super::*;
    use auth_core::crypto::encrypt_token;
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::Sha256;

    const KEY: &str = "0123456789abcdef0123456789abcdef-test-key";
    const NOW: i64 = 1_800_000_000;

    fn token() -> SigningToken {
        SigningToken::from_key([7u8; 32])
    }

    fn secret_enc() -> String {
        encrypt_token(KEY, &token().to_whsec()).unwrap()
    }

    fn sign(id: &str, ts: &str, body: &[u8]) -> String {
        let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(&[7u8; 32]).unwrap();
        mac.update(format!("{id}.{ts}.").as_bytes());
        mac.update(body);
        format!("v1,{}", STANDARD.encode(mac.finalize().into_bytes()))
    }

    fn check(signature: &str, ts: &str, body: &[u8]) -> Result<(), Rejection> {
        let headers = DeliveryHeaders::new("msg-1", ts, signature)?;
        verify_delivery(KEY, &secret_enc(), &headers, body, NOW)
    }

    #[test]
    fn valid_signature_passes() {
        let ts = NOW.to_string();
        let body = br#"{"object_kind":"push"}"#;
        assert_eq!(check(&sign("msg-1", &ts, body), &ts, body), Ok(()));
    }

    #[test]
    fn any_of_several_signatures_passes() {
        let ts = NOW.to_string();
        let body = b"{}";
        let good = sign("msg-1", &ts, body);
        let header = format!("v1,AAAA {good} v1,BBBB");
        assert_eq!(check(&header, &ts, body), Ok(()));
        assert_eq!(
            check("v1,AAAA v1,BBBB", &ts, body),
            Err(Rejection::Signature(SignatureError::Mismatch))
        );
    }

    #[test]
    fn tampered_body_and_wrong_id_fail() {
        let ts = NOW.to_string();
        let signature = sign("msg-1", &ts, b"{}");
        assert_eq!(
            check(&signature, &ts, b"{ }"),
            Err(Rejection::Signature(SignatureError::Mismatch))
        );
        let headers = DeliveryHeaders::new("msg-2", &ts, &signature).unwrap();
        assert_eq!(
            verify_delivery(KEY, &secret_enc(), &headers, b"{}", NOW),
            Err(Rejection::Signature(SignatureError::Mismatch))
        );
    }

    #[test]
    fn timestamp_outside_the_tolerance_fails_before_the_signature() {
        let tolerance = TIMESTAMP_TOLERANCE_SECS as i64;
        let body = b"{}";
        for (offset, expected) in [
            (-tolerance - 1, SignatureError::TooOld),
            (tolerance + 1, SignatureError::TooNew),
        ] {
            let ts = (NOW + offset).to_string();
            // 署名は正しくても、時刻が外れていれば通さない
            assert_eq!(
                check(&sign("msg-1", &ts, body), &ts, body),
                Err(Rejection::Signature(expected))
            );
        }
        // 幅の端は通る
        for offset in [-tolerance, tolerance] {
            let ts = (NOW + offset).to_string();
            assert_eq!(check(&sign("msg-1", &ts, body), &ts, body), Ok(()));
        }
        assert_eq!(
            check("v1,AAAA", "not-a-number", body),
            Err(Rejection::Signature(SignatureError::InvalidTimestamp))
        );
    }

    #[test]
    fn wrong_encryption_key_or_garbage_secret_is_rejected() {
        let ts = NOW.to_string();
        let signature = sign("msg-1", &ts, b"{}");
        let headers = DeliveryHeaders::new("msg-1", &ts, &signature).unwrap();
        assert_eq!(
            verify_delivery(
                "another-key-another-key-another-key-0",
                &secret_enc(),
                &headers,
                b"{}",
                NOW
            ),
            Err(Rejection::Secret)
        );
        let not_a_token = encrypt_token(KEY, "plain-secret").unwrap();
        assert_eq!(
            verify_delivery(KEY, &not_a_token, &headers, b"{}", NOW),
            Err(Rejection::Secret)
        );
    }

    #[test]
    fn header_sizes_are_bounded() {
        let ok = "x".repeat(MAX_SIGNATURE_HEADER_BYTES);
        assert!(DeliveryHeaders::new("id", "1", &ok).is_ok());
        let long = "x".repeat(MAX_SIGNATURE_HEADER_BYTES + 1);
        assert_eq!(
            DeliveryHeaders::new("id", "1", &long).unwrap_err(),
            Rejection::Header
        );
        assert_eq!(
            DeliveryHeaders::new(&"i".repeat(MAX_ID_HEADER_BYTES + 1), "1", "v1,x").unwrap_err(),
            Rejection::Header
        );
        assert_eq!(
            DeliveryHeaders::new("id", &"1".repeat(MAX_TIMESTAMP_HEADER_BYTES + 1), "v1,x")
                .unwrap_err(),
            Rejection::Header
        );
        for empty in [("", "1", "v1,x"), ("id", "", "v1,x"), ("id", "1", "")] {
            assert_eq!(
                DeliveryHeaders::new(empty.0, empty.1, empty.2).unwrap_err(),
                Rejection::Header
            );
        }
    }

    #[test]
    fn job_event_is_namespaced_and_bounded() {
        assert_eq!(job_event(Some("Push Hook")), "gitlab:Push Hook");
        assert_eq!(job_event(None), "gitlab:unknown");
        assert_eq!(job_event(Some("")), "gitlab:unknown");
        assert_eq!(job_event(Some("bad\nhook")), "gitlab:unknown");
        assert_eq!(
            job_event(Some(&"e".repeat(MAX_EVENT_HEADER_BYTES + 1))),
            "gitlab:unknown"
        );
    }
}
