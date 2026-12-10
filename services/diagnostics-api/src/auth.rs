//! Bearer install secrets and client addresses.

use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};

use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::request::Parts;
use axum::http::HeaderMap;
use sha2::{Digest, Sha256};

use crate::config::ClientIpSource;
use crate::ratelimit::ip_key;
use crate::AppState;

/// The secret from `Authorization: Bearer <secret>`, if well-formed.
pub fn bearer_secret(headers: &HeaderMap) -> Option<&str> {
    let v = headers.get(axum::http::header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, secret) = v.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") || secret.is_empty() || secret.len() > 512 {
        return None;
    }
    if secret.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    Some(secret)
}

/// Lowercase hex SHA-256 of the secret, as the client registers it.
pub fn secret_hash(secret: &str) -> String {
    hex::encode(Sha256::digest(secret.as_bytes()))
}

/// 64 lowercase hex characters.
pub fn is_valid_hash(h: &str) -> bool {
    h.len() == 64 && h.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Constant-time string equality (for secret hashes).
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The per-IP limiter key ([`crate::ratelimit::ip_key`]) of the client, by `source`:
/// - `Peer`: the TCP peer; headers are ignored, so nobody can pick their own key.
/// - `Fly`: `Fly-Client-IP`, written by Fly's proxy (the only way to reach the app).
/// - `CloudRun`: the `hops`-th entry of `X-Forwarded-For` counting from the right (1 is
///   the last). Each trusted proxy appends the address it saw to whatever the client
///   sent, so entries further left are client-controlled. Never scan left: if that entry
///   is missing or not an IP, the peer address is used instead.
///
/// A missing or unparsable header falls back to the peer address.
pub fn client_ip(headers: &HeaderMap, peer: Option<SocketAddr>, source: ClientIpSource, hops: usize) -> String {
    let from_header = match source {
        ClientIpSource::Peer => None,
        ClientIpSource::Fly => {
            headers.get("fly-client-ip").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<IpAddr>().ok())
        }
        ClientIpSource::CloudRun => nth_from_right_forwarded_for(headers, hops),
    };
    match from_header.or(peer.map(|p| p.ip())) {
        Some(ip) => ip_key(ip),
        None => "unknown".to_string(),
    }
}

/// The `hops`-th entry from the right of `X-Forwarded-For` (over all such headers, in
/// order), if it exists and parses as an IP. A header that is not UTF-8 is one unusable
/// entry, so it cannot shift the count.
fn nth_from_right_forwarded_for(headers: &HeaderMap, hops: usize) -> Option<IpAddr> {
    let entries: Vec<Option<&str>> = headers
        .get_all("x-forwarded-for")
        .iter()
        .flat_map(|v| match v.to_str() {
            Ok(s) => s.split(',').map(Some).collect::<Vec<_>>(),
            Err(_) => vec![None],
        })
        .collect();
    let idx = entries.len().checked_sub(hops.max(1))?;
    entries[idx]?.trim().parse::<IpAddr>().ok()
}

/// Extractor for [`client_ip`].
pub struct ClientIp(pub String);

impl FromRequestParts<AppState> for ClientIp {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Infallible> {
        let peer = parts.extensions.get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
        Ok(ClientIp(client_ip(&parts.headers, peer, state.client_ip_source, state.client_ip_hops)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn h(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut m = HeaderMap::new();
        for (k, v) in pairs {
            m.insert(*k, HeaderValue::from_str(v).unwrap());
        }
        m
    }

    #[test]
    fn parses_bearer() {
        assert_eq!(bearer_secret(&h(&[("authorization", "Bearer abc123")])), Some("abc123"));
        assert_eq!(bearer_secret(&h(&[("authorization", "bearer abc123")])), Some("abc123"));
        assert_eq!(bearer_secret(&h(&[("authorization", "Basic abc123")])), None);
        assert_eq!(bearer_secret(&h(&[("authorization", "Bearer ")])), None);
        assert_eq!(bearer_secret(&h(&[("authorization", "Bearer a b")])), None);
        assert_eq!(bearer_secret(&h(&[])), None);
    }

    #[test]
    fn hashes_like_the_client() {
        // Same vector as the desktop identity test.
        assert_eq!(secret_hash("abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert!(is_valid_hash(&secret_hash("x")));
        assert!(!is_valid_hash(&secret_hash("x").to_uppercase()));
        assert!(!is_valid_hash("abc"));
    }

    #[test]
    fn constant_time_eq_works() {
        assert!(constant_time_eq("abc", "abc"));
        assert!(!constant_time_eq("abc", "abd"));
        assert!(!constant_time_eq("abc", "abcd"));
    }

    use ClientIpSource::{CloudRun, Fly, Peer};

    #[test]
    fn headers_are_ignored_with_the_peer_source() {
        let peer: SocketAddr = "198.51.100.7:5000".parse().unwrap();
        let hs = h(&[("fly-client-ip", "203.0.113.9"), ("x-forwarded-for", "203.0.113.10")]);
        assert_eq!(client_ip(&hs, Some(peer), Peer, 1), "198.51.100.7");
        assert_eq!(client_ip(&hs, None, Peer, 1), "unknown");
        assert_eq!(client_ip(&h(&[]), None, Peer, 1), "unknown");
        let fly_proxy: SocketAddr = "[fdaa:0:1:a7b:1::2]:5000".parse().unwrap();
        assert_eq!(client_ip(&hs, Some(fly_proxy), Peer, 1), "fdaa:0:1:a7b::/64");
    }

    #[test]
    fn fly_source_reads_fly_client_ip() {
        let peer: SocketAddr = "198.51.100.7:5000".parse().unwrap();
        assert_eq!(client_ip(&h(&[("fly-client-ip", "203.0.113.9")]), Some(peer), Fly, 1), "203.0.113.9");
        assert_eq!(client_ip(&h(&[("fly-client-ip", "2001:db8:1:2::9")]), None, Fly, 1), "2001:db8:1:2::/64");
        assert_eq!(client_ip(&h(&[("fly-client-ip", "garbage")]), Some(peer), Fly, 1), "198.51.100.7");
        assert_eq!(client_ip(&h(&[("x-forwarded-for", "203.0.113.9")]), Some(peer), Fly, 1), "198.51.100.7");
    }

    #[test]
    fn cloud_run_uses_the_nth_entry_from_the_right() {
        let peer: SocketAddr = "10.0.0.1:5000".parse().unwrap();
        let xff = |v: &str| h(&[("x-forwarded-for", v)]);
        // hops = 1 (run.app directly): the client sent 6.6.6.6, Google appended the real one.
        assert_eq!(client_ip(&xff("6.6.6.6, 203.0.113.9"), Some(peer), CloudRun, 1), "203.0.113.9");
        assert_eq!(client_ip(&xff("203.0.113.9"), Some(peer), CloudRun, 1), "203.0.113.9");
        assert_eq!(client_ip(&xff("1.1.1.1,2.2.2.2 , 2001:db8:1:2::9"), Some(peer), CloudRun, 1), "2001:db8:1:2::/64");
        // hops = 2 (behind an external LB): "spoof, client, lb".
        assert_eq!(client_ip(&xff("6.6.6.6, 203.0.113.9, 130.211.0.1"), Some(peer), CloudRun, 2), "203.0.113.9");
        // Several headers are joined in order.
        let mut m = HeaderMap::new();
        m.append("x-forwarded-for", HeaderValue::from_static("6.6.6.6"));
        m.append("x-forwarded-for", HeaderValue::from_static("203.0.113.9"));
        assert_eq!(client_ip(&m, Some(peer), CloudRun, 1), "203.0.113.9");
        assert_eq!(client_ip(&m, Some(peer), CloudRun, 2), "6.6.6.6");
    }

    #[test]
    fn cloud_run_never_scans_left_past_an_unusable_entry() {
        let peer: SocketAddr = "198.51.100.7:5000".parse().unwrap();
        let xff = |v: &str| h(&[("x-forwarded-for", v)]);
        // The Nth entry from the right is junk: the peer, not the spoofable entry to its left.
        assert_eq!(client_ip(&xff("6.6.6.6, 203.0.113.9, junk"), Some(peer), CloudRun, 1), "198.51.100.7");
        assert_eq!(client_ip(&xff("6.6.6.6, 203.0.113.9, junk"), Some(peer), CloudRun, 2), "203.0.113.9");
        assert_eq!(client_ip(&xff("6.6.6.6, junk, 130.211.0.1"), Some(peer), CloudRun, 2), "198.51.100.7");
        assert_eq!(client_ip(&xff("6.6.6.6, , 203.0.113.9"), Some(peer), CloudRun, 2), "198.51.100.7");
        // Too few entries.
        assert_eq!(client_ip(&xff("203.0.113.9"), Some(peer), CloudRun, 2), "198.51.100.7");
        assert_eq!(client_ip(&xff("203.0.113.9"), None, CloudRun, 3), "unknown");
    }

    #[test]
    fn cloud_run_falls_back_to_the_peer() {
        let peer: SocketAddr = "198.51.100.7:5000".parse().unwrap();
        assert_eq!(client_ip(&h(&[]), Some(peer), CloudRun, 1), "198.51.100.7");
        assert_eq!(client_ip(&h(&[("x-forwarded-for", "junk, , nope")]), Some(peer), CloudRun, 1), "198.51.100.7");
        assert_eq!(client_ip(&h(&[("fly-client-ip", "203.0.113.9")]), Some(peer), CloudRun, 1), "198.51.100.7");
        assert_eq!(client_ip(&h(&[]), None, CloudRun, 1), "unknown");
    }

    #[test]
    fn ipv4_peers_on_a_dual_stack_socket_are_keyed_as_ipv4() {
        let mapped: SocketAddr = "[::ffff:198.51.100.7]:5000".parse().unwrap();
        assert_eq!(client_ip(&h(&[]), Some(mapped), Peer, 1), "198.51.100.7");
    }
}
