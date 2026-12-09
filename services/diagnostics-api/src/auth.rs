//! Bearer install secrets and client addresses.

use std::convert::Infallible;
use std::net::SocketAddr;

use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::request::Parts;
use axum::http::HeaderMap;
use sha2::{Digest, Sha256};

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

/// The client address for per-IP limits: Fly's proxy sets (and overwrites) `Fly-Client-IP`;
/// without it, the TCP peer address.
pub fn client_ip(headers: &HeaderMap, peer: Option<SocketAddr>) -> String {
    let fly = headers
        .get("fly-client-ip")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<std::net::IpAddr>().ok());
    match (fly, peer) {
        (Some(ip), _) => ip.to_string(),
        (None, Some(p)) => p.ip().to_string(),
        (None, None) => "unknown".to_string(),
    }
}

/// Extractor for [`client_ip`].
pub struct ClientIp(pub String);

impl<S: Send + Sync> FromRequestParts<S> for ClientIp {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Infallible> {
        let peer = parts.extensions.get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
        Ok(ClientIp(client_ip(&parts.headers, peer)))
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
    fn client_ip_prefers_fly_header() {
        let peer: SocketAddr = "10.0.0.1:5000".parse().unwrap();
        assert_eq!(client_ip(&h(&[("fly-client-ip", "203.0.113.9")]), Some(peer)), "203.0.113.9");
        assert_eq!(client_ip(&h(&[]), Some(peer)), "10.0.0.1");
        assert_eq!(client_ip(&h(&[("fly-client-ip", "garbage")]), Some(peer)), "10.0.0.1");
        assert_eq!(client_ip(&h(&[]), None), "unknown");
    }
}
