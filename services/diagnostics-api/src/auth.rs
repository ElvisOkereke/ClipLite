//! Bearer install secrets and client addresses.

use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};

use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::request::Parts;
use axum::http::HeaderMap;
use sha2::{Digest, Sha256};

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

/// The per-IP limiter key ([`crate::ratelimit::ip_key`]) of the client.
///
/// `Fly-Client-IP` is trusted only when the TCP peer is Fly's proxy on the private
/// network (`fdaa::/16`), or when `trust_header` is set (`TRUST_FLY_CLIENT_IP=true`).
/// Otherwise anyone could pick their own key by sending the header.
pub fn client_ip(headers: &HeaderMap, peer: Option<SocketAddr>, trust_header: bool) -> String {
    let from_fly = peer.is_some_and(|p| is_fly_private(p.ip()));
    let header = (trust_header || from_fly)
        .then(|| headers.get("fly-client-ip"))
        .flatten()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<IpAddr>().ok());
    match header.or(peer.map(|p| p.ip())) {
        Some(ip) => ip_key(ip),
        None => "unknown".to_string(),
    }
}

/// Fly's 6PN private network, `fdaa::/16`.
fn is_fly_private(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V6(v6) if v6.segments()[0] == 0xfdaa)
}

/// Extractor for [`client_ip`].
pub struct ClientIp(pub String);

impl FromRequestParts<AppState> for ClientIp {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Infallible> {
        let peer = parts.extensions.get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
        Ok(ClientIp(client_ip(&parts.headers, peer, state.trust_fly_client_ip)))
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

    #[test]
    fn fly_header_is_ignored_from_an_untrusted_peer() {
        let peer: SocketAddr = "198.51.100.7:5000".parse().unwrap();
        assert_eq!(client_ip(&h(&[("fly-client-ip", "203.0.113.9")]), Some(peer), false), "198.51.100.7");
        assert_eq!(client_ip(&h(&[("fly-client-ip", "203.0.113.9")]), None, false), "unknown");
        assert_eq!(client_ip(&h(&[]), None, false), "unknown");
    }

    #[test]
    fn fly_header_is_trusted_from_the_fly_private_network() {
        let fly_proxy: SocketAddr = "[fdaa:0:1:a7b:1::2]:5000".parse().unwrap();
        assert_eq!(client_ip(&h(&[("fly-client-ip", "203.0.113.9")]), Some(fly_proxy), false), "203.0.113.9");
        assert_eq!(client_ip(&h(&[("fly-client-ip", "garbage")]), Some(fly_proxy), false), "fdaa:0:1:a7b::/64");
        let not_fly: SocketAddr = "[fdab::1]:5000".parse().unwrap();
        assert_eq!(client_ip(&h(&[("fly-client-ip", "203.0.113.9")]), Some(not_fly), false), "fdab::/64");
    }

    #[test]
    fn ipv4_peers_on_a_dual_stack_socket_are_keyed_as_ipv4() {
        let mapped: SocketAddr = "[::ffff:198.51.100.7]:5000".parse().unwrap();
        assert_eq!(client_ip(&h(&[]), Some(mapped), false), "198.51.100.7");
    }

    #[test]
    fn fly_header_is_trusted_with_the_env_flag() {
        let peer: SocketAddr = "198.51.100.7:5000".parse().unwrap();
        assert_eq!(client_ip(&h(&[("fly-client-ip", "203.0.113.9")]), Some(peer), true), "203.0.113.9");
        assert_eq!(client_ip(&h(&[("fly-client-ip", "2001:db8:1:2::9")]), None, true), "2001:db8:1:2::/64");
    }
}
