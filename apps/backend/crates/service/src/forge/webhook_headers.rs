//! Webhook の配信 ID とイベント名のヘッダーの検査。
//!
//! GitHub と Forgejo の署名は本文だけにかかるので、ヘッダーの値は署名が合っていても信用しない。
//! 配信 ID は受信記録の一意索引に、イベント名はジョブとログに入る。

/// 配信 ID の上限（バイト）。
pub const MAX_DELIVERY_ID_BYTES: usize = 128;
/// イベント名の上限（バイト）。
pub const MAX_EVENT_BYTES: usize = 64;

/// 配信 ID が空・長すぎる・印字できる ASCII 以外を含む。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("webhook delivery id is malformed")]
pub struct InvalidDeliveryId;

/// ヘッダーが無ければ `Ok(None)`。あれば 1〜128 バイトの印字できる ASCII（空白を除く）だけを通す。
///
/// 生のバイト列を受けるのは、字として読めない値を「ヘッダーが無い」と取り違えないため。
pub fn delivery_id(raw: Option<&[u8]>) -> Result<Option<&str>, InvalidDeliveryId> {
    raw.map(|value| {
        printable(value, MAX_DELIVERY_ID_BYTES, |b| b.is_ascii_graphic()).ok_or(InvalidDeliveryId)
    })
    .transpose()
}

/// 1〜64 バイトの印字できる ASCII（空白も可）ならその名前、それ以外と無いときは `"unknown"`。
pub fn event_name(raw: Option<&[u8]>) -> &str {
    raw.and_then(|value| {
        printable(value, MAX_EVENT_BYTES, |b| {
            b.is_ascii_graphic() || b == b' '
        })
    })
    .unwrap_or("unknown")
}

fn printable(value: &[u8], max: usize, allowed: impl Fn(u8) -> bool) -> Option<&str> {
    let ok = (1..=max).contains(&value.len()) && value.iter().all(|&b| allowed(b));
    ok.then(|| std::str::from_utf8(value).ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivery_id_accepts_only_short_printable_ascii() {
        assert_eq!(delivery_id(None), Ok(None));
        let longest = "a".repeat(128);
        assert_eq!(
            delivery_id(Some(longest.as_bytes())),
            Ok(Some(longest.as_str()))
        );
        let too_long = "a".repeat(129);
        for bad in [
            too_long.as_bytes(),
            b"",
            b"a b",
            b"a\tb",
            b"a\x7f",
            "配信".as_bytes(),
            b"\xff",
        ] {
            assert_eq!(delivery_id(Some(bad)), Err(InvalidDeliveryId), "{bad:?}");
        }
    }

    #[test]
    fn event_name_falls_back_to_unknown() {
        let longest = "a".repeat(64);
        for good in ["push", "Push Hook", longest.as_str()] {
            assert_eq!(event_name(Some(good.as_bytes())), good);
        }
        let too_long = "a".repeat(65);
        for bad in [too_long.as_bytes(), b"", b"a\tb", b"\xff"] {
            assert_eq!(event_name(Some(bad)), "unknown", "{bad:?}");
        }
        assert_eq!(event_name(None), "unknown");
    }
}
