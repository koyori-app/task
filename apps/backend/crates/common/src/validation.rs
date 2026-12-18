use std::sync::LazyLock;

use regex::Regex;

pub static COLOR_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^#[0-9A-Fa-f]{6}$").unwrap());

/// SHA-1 の object 名の 16 進の桁数。
pub const SHA1_HEX_LEN: usize = 40;

/// SHA-256 の object 名の 16 進の桁数（git の `--object-format=sha256`）。
/// GitHub（2026-12 から preview）・Forgejo・GitLab の repo はこの形を持ちうる。
pub const SHA256_HEX_LEN: usize = 64;

/// commit SHA の形: 40 桁（SHA-1）か 64 桁（SHA-256）の小文字 16 進。
///
/// どちらの形かは repo の性質で決まり、forge を見分ける要は無い。
/// payload の schema の `pattern` はこの字をそのまま書く（utoipa が literal しか
/// 受けないため。字が一致することは payload の試験で縛る）。
pub const COMMIT_SHA_PATTERN: &str = "^([0-9a-f]{40}|[0-9a-f]{64})$";

/// 形の違う SHA を断る文面で、求める形を言う句。CLI と MCP が同じ句を使う。
pub const COMMIT_SHA_EXPECTED: &str = "the full commit SHA (40 or 64 lowercase hex characters)";

/// commit SHA（[`COMMIT_SHA_PATTERN`]）。
///
/// 短縮 SHA を受け取ると、マージ可否のゲートが `latest_head_sha` を厳密一致で
/// 比べるため、そのラウンドは以後どれだけ指摘を解消しても通らなくなる。しかも
/// 「同じ commit に見えるのに再レビューを要求される」形で表示されるので、
/// 原因が投入時の書き方にあることを画面から辿れない。書き込む側で弾く。
pub static COMMIT_SHA_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(COMMIT_SHA_PATTERN).unwrap());

/// PKCE の `code_challenge`（RFC 7636 の S256。base64url の 43〜128 文字）。
pub static PKCE_CHALLENGE_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{43,128}$").unwrap());

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(len: usize) -> String {
        "0123456789abcdef".chars().cycle().take(len).collect()
    }

    #[test]
    fn a_commit_sha_is_40_or_64_lowercase_hex_digits() {
        assert!(COMMIT_SHA_REGEX.is_match(&hex(SHA1_HEX_LEN)));
        assert!(COMMIT_SHA_REGEX.is_match(&hex(SHA256_HEX_LEN)));
        for len in [0, 7, 12, 39, 41, 63, 65, 80, 128] {
            assert!(!COMMIT_SHA_REGEX.is_match(&hex(len)), "{len} 桁");
        }
    }

    #[test]
    fn a_commit_sha_has_no_capitals_spaces_or_other_letters() {
        for sha in [
            hex(40).to_uppercase(),
            hex(64).to_uppercase(),
            format!("{}\n", hex(40)),
            format!("{}\n", hex(64)),
            format!(" {}", hex(40)),
            format!("{}g", hex(39)),
            format!("{}g", hex(63)),
            // 40 桁と 64 桁を続けても 1 つの SHA ではない
            format!("{}{}", hex(40), hex(64)),
        ] {
            assert!(!COMMIT_SHA_REGEX.is_match(&sha), "{sha:?}");
        }
    }
}
