//! 接続元 IP の決定。監査ログとレート制限はここで決めた値だけを使う。

use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};

use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::{HeaderMap, request::Parts};

use crate::AppState;

/// 信用するプロキシの段数 `hops` で接続元を決める。
///
/// `hops == 0` は TCP の接続元（`peer`）。1 以上は `X-Forwarded-For` の全行を
/// 連結した列の右から `hops` 番目。選んだ値が IP でなければ `None` にし、左へは
/// 下がらない（左側はクライアントが書ける）。`X-Real-IP` は読まない。
pub fn resolve_client_ip(headers: &HeaderMap, peer: Option<IpAddr>, hops: u8) -> Option<IpAddr> {
    let ip = if hops == 0 {
        peer?
    } else {
        // バイト列のまま割り、左の要素の非 ASCII が右の要素や段数を崩さないようにする
        let entries: Vec<&[u8]> = headers
            .get_all("x-forwarded-for")
            .iter()
            .flat_map(|v| v.as_bytes().split(|&b| b == b','))
            .collect();
        let raw = std::str::from_utf8(entries.iter().rev().nth(usize::from(hops) - 1)?)
            .ok()?
            .trim();
        raw.parse::<IpAddr>()
            .or_else(|_| raw.parse::<SocketAddr>().map(|s| s.ip()))
            .ok()?
    };
    Some(ip.to_canonical())
}

/// リクエストの接続元 IP。決められなければ `None`。抽出は失敗しない。
pub struct ClientIp(pub Option<IpAddr>);

impl ClientIp {
    /// レート制限の鍵に使う接続元。不明なら `"unknown"`。
    pub fn rate_limit_key(&self) -> String {
        self.0
            .map_or_else(|| "unknown".to_string(), |ip| ip.to_string())
    }
}

impl FromRequestParts<AppState> for ClientIp {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        // MCP の内向きの呼び出しや oneshot には ConnectInfo が無い
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0.ip());
        Ok(ClientIp(resolve_client_ip(
            &parts.headers,
            peer,
            state.settings.trusted_proxy_hops,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn xff(values: &[&str]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for v in values {
            h.append("x-forwarded-for", HeaderValue::from_str(v).unwrap());
        }
        h
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn hops_zero_uses_peer_and_ignores_header() {
        let h = xff(&["203.0.113.42"]);
        assert_eq!(
            resolve_client_ip(&h, Some(ip("127.0.0.1")), 0),
            Some(ip("127.0.0.1"))
        );
        assert_eq!(resolve_client_ip(&h, None, 0), None);
    }

    #[test]
    fn hops_one_takes_rightmost_across_lines() {
        let expected = Some(ip("203.0.113.42"));
        assert_eq!(
            resolve_client_ip(&xff(&["1.2.3.4, 203.0.113.42"]), None, 1),
            expected
        );
        assert_eq!(
            resolve_client_ip(&xff(&["1.2.3.4", "203.0.113.42"]), None, 1),
            expected
        );
    }

    #[test]
    fn hops_two_takes_second_from_right() {
        let h = xff(&["9.9.9.9, 198.51.100.7, 10.0.0.1"]);
        assert_eq!(resolve_client_ip(&h, None, 2), Some(ip("198.51.100.7")));
        assert_eq!(resolve_client_ip(&xff(&["10.0.0.1"]), None, 2), None);
    }

    #[test]
    fn invalid_selected_value_does_not_fall_back_left() {
        let long = "a".repeat(100);
        for bad in ["unknown", "", long.as_str()] {
            let h = xff(&[&format!("1.2.3.4, {bad}")]);
            assert_eq!(
                resolve_client_ip(&h, Some(ip("127.0.0.1")), 1),
                None,
                "{bad:?}"
            );
        }
    }

    #[test]
    fn strips_port_and_canonicalizes_mapped_ipv4() {
        let cases = [
            ("1.2.3.4:5678", "1.2.3.4"),
            ("[2001:db8::1]:443", "2001:db8::1"),
            ("::ffff:1.2.3.4", "1.2.3.4"),
        ];
        for (raw, want) in cases {
            assert_eq!(
                resolve_client_ip(&xff(&[raw]), None, 1),
                Some(ip(want)),
                "{raw}"
            );
        }
        assert_eq!(
            resolve_client_ip(&HeaderMap::new(), Some(ip("::ffff:1.2.3.4")), 0),
            Some(ip("1.2.3.4"))
        );
    }

    #[test]
    fn non_ascii_element_does_not_hide_others() {
        let raw = |b: &[u8]| HeaderValue::from_bytes(b).unwrap();
        let mut h = HeaderMap::new();
        h.append("x-forwarded-for", raw(b"\x80, 203.0.113.42"));
        assert_eq!(resolve_client_ip(&h, None, 1), Some(ip("203.0.113.42")));

        let mut h = HeaderMap::new();
        h.append("x-forwarded-for", raw(b"1.2.3.4, \x80"));
        assert_eq!(resolve_client_ip(&h, None, 1), None);

        // 複数行でも要素数は変わらず、選んだ位置より左の値を拾わない
        let mut h = HeaderMap::new();
        h.append("x-forwarded-for", raw(b"1.1.1.1"));
        h.append("x-forwarded-for", raw(b"x\x80, 2.2.2.2"));
        h.append("x-forwarded-for", raw(b"3.3.3.3"));
        assert_eq!(resolve_client_ip(&h, None, 2), Some(ip("2.2.2.2")));
        assert_eq!(resolve_client_ip(&h, None, 3), None);
    }

    #[test]
    fn x_real_ip_is_ignored_and_missing_header_is_none() {
        let mut h = HeaderMap::new();
        h.insert("x-real-ip", HeaderValue::from_static("203.0.113.42"));
        assert_eq!(resolve_client_ip(&h, Some(ip("127.0.0.1")), 1), None);
    }

    #[test]
    fn result_fits_audit_column() {
        let h = xff(&["ffff:ffff:ffff:ffff:ffff:ffff:255.255.255.255"]);
        let got = resolve_client_ip(&h, None, 1).unwrap();
        assert!(got.to_string().len() <= 45);
        assert_eq!(ClientIp(None).rate_limit_key(), "unknown");
        assert_eq!(ClientIp(Some(ip("1.2.3.4"))).rate_limit_key(), "1.2.3.4");
    }
}
