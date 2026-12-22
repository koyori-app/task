use std::collections::HashSet;
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit},
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use entity::totp_credentials;
use image::Luma;
use qrcode::QrCode;
use redis::Script;
use sea_orm::prelude::{Expr, Uuid};
use sea_orm::sea_query::Condition;
use sea_orm::{ColumnTrait, ConnectionTrait, DbErr, EntityTrait, QueryFilter};
use subtle::ConstantTimeEq;
use totp_rs::{Algorithm, Secret, TOTP};

use crate::auth::{AuthError, create_personal_token_hash};

const AES_KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;
const RECOVERY_CODE_COUNT: usize = 10;
const RECOVERY_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// 試行の予約。INCR と初回の EXPIRE を単一 Lua で行い、INCR 後の値（この試行の番号）を返す。
static RESERVE_2FA_ATTEMPT_SCRIPT: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r#"
        local key = KEYS[1]
        local ttl = tonumber(ARGV[1])
        local count = redis.call('INCR', key)
        if count == 1 then
            redis.call('EXPIRE', key, ttl)
        end
        return count
        "#,
    )
});

fn derive_totp_aes_key(key: &str) -> Result<[u8; AES_KEY_LEN], AuthError> {
    let bytes = key.as_bytes();
    if bytes.len() != AES_KEY_LEN {
        return Err(AuthError::Internal(anyhow::anyhow!(
            "totp encryption key must be exactly {AES_KEY_LEN} bytes"
        )));
    }
    let mut out = [0u8; AES_KEY_LEN];
    out.copy_from_slice(bytes);
    Ok(out)
}

pub fn encrypt_totp_secret(plain_secret: &str, key: &str) -> Result<String, AuthError> {
    let aes_key = derive_totp_aes_key(key)?;
    let cipher = Aes256Gcm::new_from_slice(&aes_key)
        .map_err(|e| AuthError::Internal(anyhow::anyhow!("aes key: {e}")))?;
    let mut nonce_bytes = [0u8; NONCE_LEN];
    crate::random::fill(&mut nonce_bytes);
    let nonce = Nonce::from(nonce_bytes);
    let ciphertext = cipher
        .encrypt(&nonce, plain_secret.as_bytes())
        .map_err(|e| AuthError::Internal(anyhow::anyhow!("aes encrypt: {e}")))?;
    let mut out = Vec::with_capacity(NONCE_LEN + ciphertext.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(BASE64.encode(out))
}

pub fn decrypt_totp_secret(secret_enc: &str, key: &str) -> Result<String, AuthError> {
    let data = BASE64
        .decode(secret_enc)
        .map_err(|e| AuthError::Internal(anyhow::anyhow!("base64 decode: {e}")))?;
    if data.len() <= NONCE_LEN {
        return Err(AuthError::Internal(anyhow::anyhow!("invalid secret_enc")));
    }
    let (nonce_bytes, ciphertext) = data.split_at(NONCE_LEN);
    let aes_key = derive_totp_aes_key(key)?;
    let cipher = Aes256Gcm::new_from_slice(&aes_key)
        .map_err(|e| AuthError::Internal(anyhow::anyhow!("aes key: {e}")))?;
    let nonce = Nonce::try_from(nonce_bytes)
        .map_err(|e| AuthError::Internal(anyhow::anyhow!("invalid nonce length: {e}")))?;
    let plain = cipher
        .decrypt(&nonce, ciphertext)
        .map_err(|e| AuthError::Internal(anyhow::anyhow!("aes decrypt: {e}")))?;
    String::from_utf8(plain).map_err(|e| AuthError::Internal(anyhow::anyhow!("utf8 secret: {e}")))
}

pub fn generate_totp_secret_base32() -> Result<String, AuthError> {
    Ok(Secret::generate_secret().to_encoded().to_string())
}

pub fn build_totp(secret_base32: &str, issuer: &str, account: &str) -> Result<TOTP, AuthError> {
    let secret = Secret::Encoded(secret_base32.to_string())
        .to_bytes()
        .map_err(|e| AuthError::Internal(anyhow::anyhow!("totp secret bytes: {e}")))?;
    TOTP::new(
        Algorithm::SHA1,
        6,
        1,
        30,
        secret,
        Some(issuer.to_string()),
        account.to_string(),
    )
    .map_err(|e| AuthError::Internal(anyhow::anyhow!("totp init: {e}")))
}

/// 許容窓（現在 ± `skew` ステップ）のうち、`code` に一致した時間ステップを返す。
/// 窓の全候補を定数時間で比べる（一致した位置で早期に抜けない）。
pub fn matched_totp_step_at(
    secret_base32: &str,
    issuer: &str,
    account: &str,
    code: &str,
    now_secs: u64,
) -> Result<Option<i64>, AuthError> {
    let totp = build_totp(secret_base32, issuer, account)?;
    let current_step = (now_secs / totp.step) as i64;
    let skew = totp.skew as i64;
    let mut matched = None;
    for step in (current_step - skew).max(0)..=(current_step + skew) {
        let candidate = totp.generate((step as u64) * totp.step);
        let eq: bool = code.as_bytes().ct_eq(candidate.as_bytes()).into();
        if eq {
            matched = Some(step);
        }
    }
    Ok(matched)
}

/// [`matched_totp_step_at`] の現在時刻版。
pub fn matched_totp_step(
    secret_base32: &str,
    issuer: &str,
    account: &str,
    code: &str,
) -> Result<Option<i64>, AuthError> {
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    matched_totp_step_at(secret_base32, issuer, account, code, now_secs)
}

pub fn verify_totp_code(
    secret_base32: &str,
    issuer: &str,
    account: &str,
    code: &str,
) -> Result<bool, AuthError> {
    Ok(matched_totp_step(secret_base32, issuer, account, code)?.is_some())
}

/// 検証済みの行の使用済みステップを `step` に進める（`last_used_step` が NULL か `step` より小さいときだけ）。
/// 1 行更新できたときだけ `true`（同時リクエストでも同じステップは 1 回だけ消費される）。
pub async fn consume_totp_step<C: ConnectionTrait>(
    db: &C,
    user_id: Uuid,
    secret_enc: &str,
    step: i64,
) -> Result<bool, DbErr> {
    let result = totp_credentials::Entity::update_many()
        .col_expr(
            totp_credentials::Column::LastUsedStep,
            Expr::value(Some(step)),
        )
        .filter(totp_credentials::Column::UserId.eq(user_id))
        .filter(totp_credentials::Column::SecretEnc.eq(secret_enc))
        .filter(totp_credentials::Column::IsVerified.eq(true))
        .filter(
            Condition::any()
                .add(totp_credentials::Column::LastUsedStep.is_null())
                .add(totp_credentials::Column::LastUsedStep.lt(step)),
        )
        .exec(db)
        .await?;
    Ok(result.rows_affected == 1)
}

pub fn otpauth_uri(secret_base32: &str, issuer: &str, account: &str) -> Result<String, AuthError> {
    let totp = build_totp(secret_base32, issuer, account)?;
    Ok(totp.get_url())
}

pub fn qr_code_png_data_uri(otpauth_uri: &str) -> Result<String, AuthError> {
    let code = QrCode::new(otpauth_uri.as_bytes())
        .map_err(|e| AuthError::Internal(anyhow::anyhow!("qr encode: {e}")))?;
    let image = code.render::<Luma<u8>>().min_dimensions(200, 200).build();
    let mut png_bytes = Vec::new();
    image::DynamicImage::ImageLuma8(image)
        .write_to(
            &mut std::io::Cursor::new(&mut png_bytes),
            image::ImageFormat::Png,
        )
        .map_err(|e| AuthError::Internal(anyhow::anyhow!("png write: {e}")))?;
    Ok(format!(
        "data:image/png;base64,{}",
        BASE64.encode(png_bytes)
    ))
}

fn random_recovery_segment() -> String {
    let mut buf = [0u8; 4];
    crate::random::fill(&mut buf);
    buf.iter()
        .map(|b| RECOVERY_ALPHABET[(*b as usize) % RECOVERY_ALPHABET.len()] as char)
        .collect()
}

pub fn generate_recovery_code_plain() -> String {
    format!(
        "{}-{}-{}",
        random_recovery_segment(),
        random_recovery_segment(),
        random_recovery_segment()
    )
}

pub fn generate_recovery_codes() -> Vec<String> {
    let mut codes = HashSet::with_capacity(RECOVERY_CODE_COUNT);
    while codes.len() < RECOVERY_CODE_COUNT {
        codes.insert(generate_recovery_code_plain());
    }
    codes.into_iter().collect()
}

pub fn hash_recovery_code(code: &str, secret: &str) -> Result<String, AuthError> {
    create_personal_token_hash(code, secret)
}

pub fn normalize_recovery_code(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_uppercase()
}

const ATTEMPT_KEY_PREFIX: &str = "2fa_attempts:";
const MAX_ATTEMPTS: i64 = 5;
const LOCKOUT_SECS: u64 = 900;

/// 予約済みの 2FA 試行。
pub struct TwoFactorAttempt {
    count: i64,
}

impl TwoFactorAttempt {
    /// 検証に失敗したときのエラー。上限ちょうどの試行の失敗は以降のロックを 429 で伝える。
    pub fn failure(&self) -> AuthError {
        if self.count >= MAX_ATTEMPTS {
            AuthError::TooManyRequests
        } else {
            AuthError::InvalidTwoFactorCode
        }
    }
}

/// 2FA コードを検証する前に試行を 1 回分予約する。成功したら [`clear_2fa_attempts`] で消す。
/// 同時リクエストもそれぞれ別の番号を得るので、上限を越えた試行は検証させずに 429 を返す。
pub async fn reserve_2fa_attempt(
    redis: &common::cache::redis::RedisConnection,
    user_id: Uuid,
) -> Result<TwoFactorAttempt, AuthError> {
    let key = format!("{ATTEMPT_KEY_PREFIX}{user_id}");
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| AuthError::Internal(anyhow::anyhow!("redis acquire: {e}")))?;
    let count: i64 = RESERVE_2FA_ATTEMPT_SCRIPT
        .key(&key)
        .arg(LOCKOUT_SECS)
        .invoke_async(&mut conn)
        .await
        .map_err(|e| AuthError::Internal(anyhow::anyhow!("redis 2fa reserve script: {e}")))?;
    if count > MAX_ATTEMPTS {
        return Err(AuthError::TooManyRequests);
    }
    Ok(TwoFactorAttempt { count })
}

/// 未検証の行だけを新しい秘密で置き換える（無ければ作る）。検証済みの行があれば何もせず false。
/// 1 文にするのは、同時に通った verify-setup の検証済みの行を消さないため。
pub async fn replace_unverified_totp_secret<C: ConnectionTrait>(
    db: &C,
    user_id: Uuid,
    secret_enc: &str,
) -> Result<bool, DbErr> {
    let result = common::db::execute_bound(
        db,
        "INSERT INTO totp_credentials (user_id, secret_enc, is_verified, created_at) \
         VALUES (?, ?, false, ?) \
         ON CONFLICT (user_id) DO UPDATE \
         SET secret_enc = EXCLUDED.secret_enc, created_at = EXCLUDED.created_at, \
             last_used_step = NULL \
         WHERE totp_credentials.is_verified = false",
        vec![
            user_id.into(),
            secret_enc.into(),
            chrono::Utc::now().fixed_offset().into(),
        ],
    )
    .await?;
    Ok(result.rows_affected() == 1)
}

/// 読んだ秘密のままの未検証の行を検証済みにする。行が入れ替わったか検証済みなら false。
pub async fn mark_totp_verified<C: ConnectionTrait>(
    db: &C,
    user_id: Uuid,
    secret_enc: &str,
    last_used_step: i64,
) -> Result<bool, DbErr> {
    let result = totp_credentials::Entity::update_many()
        .col_expr(totp_credentials::Column::IsVerified, Expr::value(true))
        .col_expr(
            totp_credentials::Column::LastUsedStep,
            Expr::value(Some(last_used_step)),
        )
        .filter(totp_credentials::Column::UserId.eq(user_id))
        .filter(totp_credentials::Column::SecretEnc.eq(secret_enc))
        .filter(totp_credentials::Column::IsVerified.eq(false))
        .exec(db)
        .await?;
    Ok(result.rows_affected == 1)
}

pub async fn clear_2fa_attempts(
    redis: &common::cache::redis::RedisConnection,
    user_id: Uuid,
) -> Result<(), AuthError> {
    let key = format!("{ATTEMPT_KEY_PREFIX}{user_id}");
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| AuthError::Internal(anyhow::anyhow!("redis acquire: {e}")))?;
    let _: () = redis::cmd("DEL")
        .arg(&key)
        .query_async(&mut conn)
        .await
        .map_err(|e| AuthError::Internal(anyhow::anyhow!("redis del: {e}")))?;
    Ok(())
}

pub fn recovery_code_matches(stored_hash: &str, candidate_hash: &str) -> bool {
    use subtle::ConstantTimeEq;
    stored_hash
        .as_bytes()
        .ct_eq(candidate_hash.as_bytes())
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_totp_valid_and_invalid_codes() {
        let secret = generate_totp_secret_base32().expect("secret");
        let totp = build_totp(&secret, "TaskApp", "user@example.com").expect("totp");
        let valid = totp.generate_current().expect("current code");
        assert!(verify_totp_code(&secret, "TaskApp", "user@example.com", &valid).unwrap());
        assert!(!verify_totp_code(&secret, "TaskApp", "user@example.com", "000000").unwrap());
    }

    #[test]
    fn matched_totp_step_at_accepts_only_the_skew_window() {
        let secret = generate_totp_secret_base32().expect("secret");
        let totp = build_totp(&secret, "TaskApp", "user@example.com").expect("totp");
        let now_secs = 1_800_000_000u64;
        let current = (now_secs / totp.step) as i64;
        for offset in [-1i64, 0, 1] {
            let step = current + offset;
            let code = totp.generate((step as u64) * totp.step);
            assert_eq!(
                matched_totp_step_at(&secret, "TaskApp", "user@example.com", &code, now_secs)
                    .unwrap(),
                Some(step)
            );
        }
        for offset in [-2i64, 2] {
            let step = current + offset;
            let code = totp.generate((step as u64) * totp.step);
            assert_eq!(
                matched_totp_step_at(&secret, "TaskApp", "user@example.com", &code, now_secs)
                    .unwrap(),
                None
            );
        }
        assert_eq!(
            matched_totp_step_at(&secret, "TaskApp", "user@example.com", "000000", now_secs)
                .unwrap(),
            None
        );
    }

    #[test]
    fn recovery_code_hash_is_constant_time_match() {
        let plain = generate_recovery_code_plain();
        let normalized = normalize_recovery_code(&plain);
        let hash = hash_recovery_code(&normalized, "test-secret-key-32-chars-min!!").unwrap();
        let again = hash_recovery_code(&normalized, "test-secret-key-32-chars-min!!").unwrap();
        assert!(recovery_code_matches(&hash, &again));
        assert!(!recovery_code_matches(&hash, "wrong-hash-value"));
    }

    #[test]
    fn normalize_recovery_code_strips_separators() {
        assert_eq!(
            normalize_recovery_code("  abcd-efgh-ijkl  "),
            normalize_recovery_code("ABCDEFGHIJKL")
        );
    }

    #[test]
    fn generate_recovery_codes_are_unique() {
        let codes = generate_recovery_codes();
        assert_eq!(codes.len(), RECOVERY_CODE_COUNT);
        assert_eq!(
            codes.iter().collect::<HashSet<_>>().len(),
            RECOVERY_CODE_COUNT
        );
    }
}
