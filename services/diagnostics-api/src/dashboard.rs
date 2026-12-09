//! Owner-only dashboard: GitHub OAuth, signed session cookies, CSRF checks.
//!
//! - The allowlist holds numeric GitHub user ids (`DASHBOARD_GITHUB_USER_IDS`); an empty
//!   list rejects everyone. It is checked at login **and** on every request, so removing
//!   an id locks that account out immediately.
//! - Cookies are values signed with HMAC-SHA256 under `SESSION_KEY` (a purpose string
//!   keeps a session and an OAuth state cookie from standing in for each other). They are
//!   `HttpOnly; Secure; SameSite=Lax`; the session lasts [`SESSION_TTL`].
//! - OAuth `state`: 32 random bytes, kept in a signed cookie scoped to `/auth/callback`
//!   for [`STATE_TTL`] and compared in constant time with the callback's `state`.
//! - State-changing requests ([`check_csrf`]) need the [`CSRF_HEADER`] (a cross-site page
//!   cannot send it without a CORS preflight, which this server never grants), a
//!   matching `Origin` when one is sent, and no cross-site `Sec-Fetch-Site`.
//! - OAuth codes, access tokens and presigned URLs are never logged.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context};
use async_trait::async_trait;
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::auth::constant_time_eq;
use crate::error::AppError;
use crate::AppState;

pub const SESSION_COOKIE: &str = "cl_session";
pub const STATE_COOKIE: &str = "cl_oauth_state";
pub const SESSION_TTL: Duration = Duration::from_secs(7 * 24 * 3600);
pub const STATE_TTL: Duration = Duration::from_secs(600);
/// Header every state-changing dashboard request must carry (value `1`).
pub const CSRF_HEADER: &str = "x-cliplite-csrf";
/// Dashboard download URL lifetime (Global Constraints: 5 min).
pub const DOWNLOAD_URL_EXPIRY: Duration = Duration::from_secs(300);
/// Timeout for each request to GitHub.
pub const GITHUB_TIMEOUT: Duration = Duration::from_secs(10);

const PURPOSE_SESSION: &str = "cliplite-session-v1";
const PURPOSE_STATE: &str = "cliplite-oauth-state-v1";

/// The GitHub account behind an access token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubUser {
    pub id: u64,
    pub login: String,
}

/// The two GitHub calls of the OAuth web flow; faked in tests.
#[async_trait]
pub trait GitHubApi: Send + Sync + 'static {
    /// Exchanges an authorization `code` for an access token.
    async fn exchange_code(&self, code: &str, redirect_uri: &str) -> anyhow::Result<String>;
    /// The account the token belongs to.
    async fn user(&self, token: &str) -> anyhow::Result<GitHubUser>;
}

/// Real GitHub over HTTPS with [`GITHUB_TIMEOUT`]; errors never include the code,
/// token or URL.
pub struct HttpGitHub {
    client_id: String,
    client_secret: String,
    http: reqwest::Client,
}

impl HttpGitHub {
    pub fn new(client_id: &str, client_secret: &str) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(GITHUB_TIMEOUT)
            .connect_timeout(Duration::from_secs(5))
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("cliplite-diagnostics-dashboard")
            .build()
            .context("build GitHub HTTP client")?;
        Ok(HttpGitHub { client_id: client_id.into(), client_secret: client_secret.into(), http })
    }
}

#[async_trait]
impl GitHubApi for HttpGitHub {
    async fn exchange_code(&self, code: &str, redirect_uri: &str) -> anyhow::Result<String> {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("client_id", &self.client_id)
            .append_pair("client_secret", &self.client_secret)
            .append_pair("code", code)
            .append_pair("redirect_uri", redirect_uri)
            .finish();
        let resp = self
            .http
            .post("https://github.com/login/oauth/access_token")
            .header(reqwest::header::ACCEPT, "application/json")
            .header(reqwest::header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|e| anyhow!("token exchange: {}", e.without_url()))?;
        if !resp.status().is_success() {
            bail!("token exchange: GitHub returned HTTP {}", resp.status());
        }
        let text = resp.text().await.map_err(|e| anyhow!("token exchange: {}", e.without_url()))?;
        #[derive(Deserialize)]
        struct TokenResponse {
            access_token: Option<String>,
            error: Option<String>,
        }
        let t: TokenResponse =
            serde_json::from_str(&text).map_err(|_| anyhow!("token exchange: unreadable response"))?;
        match (t.access_token, t.error) {
            (Some(tok), _) if !tok.is_empty() => Ok(tok),
            // The error code (e.g. `bad_verification_code`) is safe to log; the rest is not echoed.
            (_, Some(e)) => bail!("token exchange: GitHub error {}", e.chars().take(64).collect::<String>()),
            _ => bail!("token exchange: no access token"),
        }
    }

    async fn user(&self, token: &str) -> anyhow::Result<GitHubUser> {
        let resp = self
            .http
            .get("https://api.github.com/user")
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .await
            .map_err(|e| anyhow!("user fetch: {}", e.without_url()))?;
        if !resp.status().is_success() {
            bail!("user fetch: GitHub returned HTTP {}", resp.status());
        }
        let text = resp.text().await.map_err(|e| anyhow!("user fetch: {}", e.without_url()))?;
        serde_json::from_str(&text).map_err(|_| anyhow!("user fetch: unreadable response"))
    }
}

/// Used when the dashboard is not configured (tests of the ingest API): every exchange fails.
struct NoGitHub;

#[async_trait]
impl GitHubApi for NoGitHub {
    async fn exchange_code(&self, _: &str, _: &str) -> anyhow::Result<String> {
        bail!("GitHub OAuth is not configured")
    }
    async fn user(&self, _: &str) -> anyhow::Result<GitHubUser> {
        bail!("GitHub OAuth is not configured")
    }
}

/// Dashboard settings and the GitHub client.
#[derive(Clone)]
pub struct Dashboard {
    /// HMAC key for cookies (`SESSION_KEY`).
    pub session_key: Arc<Vec<u8>>,
    /// Numeric GitHub user ids; empty = nobody.
    pub allowlist: Vec<u64>,
    pub github: Arc<dyn GitHubApi>,
    pub github_client_id: String,
    /// `PUBLIC_BASE_URL`: the OAuth redirect URI and the expected `Origin`.
    pub public_base_url: url::Url,
    /// The built dashboard (`dashboard/dist`); `None` = pages answer 503.
    pub static_dir: Option<std::path::PathBuf>,
}

impl Dashboard {
    /// Nobody can log in: empty allowlist, random key, no GitHub.
    pub fn disabled() -> Self {
        Dashboard {
            session_key: Arc::new(random_bytes::<32>().to_vec()),
            allowlist: Vec::new(),
            github: Arc::new(NoGitHub),
            github_client_id: String::new(),
            public_base_url: url::Url::parse("http://localhost:8080").expect("static URL"),
            static_dir: None,
        }
    }

    pub fn is_allowed(&self, github_id: u64) -> bool {
        // Empty list: `contains` is false for everyone (fail closed).
        self.allowlist.contains(&github_id)
    }

    pub fn redirect_uri(&self) -> String {
        self.public_base_url.join("/auth/callback").expect("static path").to_string()
    }

    /// `scheme://host[:port]` of `PUBLIC_BASE_URL`.
    pub fn origin(&self) -> String {
        self.public_base_url.origin().ascii_serialization()
    }

    fn sign(&self, purpose: &str, payload: &[u8]) -> Vec<u8> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.session_key).expect("HMAC takes any key length");
        mac.update(purpose.as_bytes());
        mac.update(&[0]);
        mac.update(payload);
        mac.finalize().into_bytes().to_vec()
    }

    fn seal(&self, purpose: &str, payload: &impl Serialize) -> String {
        let json = serde_json::to_vec(payload).expect("serialize cookie payload");
        let sig = self.sign(purpose, &json);
        format!("{}.{}", URL_SAFE_NO_PAD.encode(&json), URL_SAFE_NO_PAD.encode(sig))
    }

    fn open<T: for<'de> Deserialize<'de>>(&self, purpose: &str, value: &str) -> Option<T> {
        if value.len() > 4096 {
            return None;
        }
        let (body, sig) = value.split_once('.')?;
        let json = URL_SAFE_NO_PAD.decode(body).ok()?;
        let sig = URL_SAFE_NO_PAD.decode(sig).ok()?;
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.session_key).ok()?;
        mac.update(purpose.as_bytes());
        mac.update(&[0]);
        mac.update(&json);
        mac.verify_slice(&sig).ok()?;
        serde_json::from_slice(&json).ok()
    }

    /// A session cookie value for `user`, valid for [`SESSION_TTL`] from `now` (unix s).
    pub fn issue_session(&self, user: &GitHubUser, now: u64) -> String {
        self.seal(
            PURPOSE_SESSION,
            &SessionClaims { uid: user.id, login: user.login.clone(), exp: now + SESSION_TTL.as_secs() },
        )
    }

    /// The session in `value` if its signature is valid, it has not expired and the
    /// account is still allowlisted.
    pub fn verify_session(&self, value: &str, now: u64) -> Option<Session> {
        let c: SessionClaims = self.open(PURPOSE_SESSION, value)?;
        (c.exp > now && self.is_allowed(c.uid)).then_some(Session { github_id: c.uid, login: c.login })
    }

    pub fn issue_state(&self, state: &str, now: u64) -> String {
        self.seal(PURPOSE_STATE, &StateClaims { state: state.to_string(), exp: now + STATE_TTL.as_secs() })
    }

    /// True when `cookie` is an unexpired state cookie holding `state`.
    pub fn verify_state(&self, cookie: &str, state: &str, now: u64) -> bool {
        match self.open::<StateClaims>(PURPOSE_STATE, cookie) {
            Some(c) => c.exp > now && !state.is_empty() && constant_time_eq(&c.state, state),
            None => false,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct SessionClaims {
    uid: u64,
    login: String,
    exp: u64,
}

#[derive(Serialize, Deserialize)]
struct StateClaims {
    state: String,
    exp: u64,
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::getrandom(&mut b).expect("OS random number generator");
    b
}

pub fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The value of cookie `name` from the `Cookie` headers.
pub fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

/// A `Set-Cookie` value: always `HttpOnly; Secure; SameSite=Lax`.
pub fn set_cookie(name: &str, value: &str, path: &str, max_age: Duration) -> HeaderValue {
    HeaderValue::from_str(&format!(
        "{name}={value}; Path={path}; Max-Age={}; HttpOnly; Secure; SameSite=Lax",
        max_age.as_secs()
    ))
    .expect("cookie values are base64url")
}

pub fn clear_cookie(name: &str, path: &str) -> HeaderValue {
    set_cookie(name, "", path, Duration::ZERO)
}

/// A signed-in, allowlisted dashboard user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub github_id: u64,
    pub login: String,
}

impl Session {
    pub fn from_headers(headers: &HeaderMap, dash: &Dashboard) -> Option<Session> {
        dash.verify_session(cookie(headers, SESSION_COOKIE)?, now_unix())
    }
}

/// Extractor: 401 without a valid session.
impl FromRequestParts<AppState> for Session {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, AppError> {
        Session::from_headers(&parts.headers, &state.dashboard)
            .ok_or_else(|| AppError::new(StatusCode::UNAUTHORIZED, "unauthorized", "sign in to the dashboard"))
    }
}

/// CSRF defence for state-changing requests (anything but GET/HEAD/OPTIONS).
pub fn check_csrf(method: &Method, headers: &HeaderMap, dash: &Dashboard) -> Result<(), AppError> {
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return Ok(());
    }
    let forbidden = || AppError::new(StatusCode::FORBIDDEN, "csrf", "cross-site request refused");
    if headers.get(CSRF_HEADER).and_then(|v| v.to_str().ok()) != Some("1") {
        return Err(forbidden());
    }
    if let Some(site) = headers.get("sec-fetch-site") {
        if site.to_str().ok() != Some("same-origin") {
            return Err(forbidden());
        }
    }
    if let Some(origin) = headers.get(header::ORIGIN) {
        if origin.to_str().ok() != Some(dash.origin().as_str()) {
            return Err(forbidden());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dash(allow: &[u64]) -> Dashboard {
        Dashboard {
            session_key: Arc::new(b"k".repeat(32)),
            allowlist: allow.to_vec(),
            public_base_url: url::Url::parse("https://diag.example.com").unwrap(),
            ..Dashboard::disabled()
        }
    }

    fn user(id: u64) -> GitHubUser {
        GitHubUser { id, login: "octo".into() }
    }

    #[test]
    fn session_round_trip_and_expiry() {
        let d = dash(&[7]);
        let c = d.issue_session(&user(7), 1000);
        assert_eq!(d.verify_session(&c, 1001), Some(Session { github_id: 7, login: "octo".into() }));
        assert_eq!(d.verify_session(&c, 1000 + SESSION_TTL.as_secs()), None, "expired after 7 days");
    }

    #[test]
    fn session_is_rechecked_against_the_allowlist() {
        let c = dash(&[7]).issue_session(&user(7), 1000);
        assert_eq!(dash(&[8]).verify_session(&c, 1001), None);
        assert_eq!(dash(&[]).verify_session(&c, 1001), None);
    }

    #[test]
    fn tampered_or_foreign_cookies_are_rejected() {
        let d = dash(&[7, 8]);
        let c = d.issue_session(&user(7), 1000);
        let (body, sig) = c.split_once('.').unwrap();
        let forged = URL_SAFE_NO_PAD.encode(br#"{"uid":8,"login":"x","exp":99999999999}"#);
        assert_eq!(d.verify_session(&format!("{forged}.{sig}"), 1001), None);
        assert_eq!(d.verify_session(&format!("{body}.AAAA"), 1001), None);
        assert_eq!(d.verify_session("garbage", 1001), None);
        let other_key = Dashboard { session_key: Arc::new(b"z".repeat(32)), ..d.clone() };
        assert_eq!(other_key.verify_session(&c, 1001), None);
        // A state cookie is not a session.
        assert_eq!(d.verify_session(&d.issue_state("abc", 1000), 1001), None);
    }

    #[test]
    fn state_cookie_checks() {
        let d = dash(&[]);
        let c = d.issue_state("s1", 1000);
        assert!(d.verify_state(&c, "s1", 1001));
        assert!(!d.verify_state(&c, "s2", 1001));
        assert!(!d.verify_state(&c, "", 1001));
        assert!(!d.verify_state(&c, "s1", 1000 + STATE_TTL.as_secs()));
    }

    #[test]
    fn cookie_attributes() {
        let v = set_cookie(SESSION_COOKIE, "abc", "/", SESSION_TTL);
        assert_eq!(v.to_str().unwrap(), "cl_session=abc; Path=/; Max-Age=604800; HttpOnly; Secure; SameSite=Lax");
    }

    #[test]
    fn reads_cookies() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, HeaderValue::from_static("a=1; cl_session=xyz; b=2"));
        assert_eq!(cookie(&h, SESSION_COOKIE), Some("xyz"));
        assert_eq!(cookie(&h, "c"), None);
    }

    #[test]
    fn csrf_rules() {
        let d = dash(&[]);
        let h = |pairs: &[(&'static str, &'static str)]| {
            let mut m = HeaderMap::new();
            for (k, v) in pairs {
                m.insert(*k, HeaderValue::from_static(v));
            }
            m
        };
        assert!(check_csrf(&Method::GET, &h(&[]), &d).is_ok());
        assert!(check_csrf(&Method::PATCH, &h(&[]), &d).is_err(), "header required");
        assert!(check_csrf(&Method::PATCH, &h(&[(CSRF_HEADER, "1")]), &d).is_ok());
        let ok_origin = [(CSRF_HEADER, "1"), ("origin", "https://diag.example.com"), ("sec-fetch-site", "same-origin")];
        assert!(check_csrf(&Method::PATCH, &h(&ok_origin), &d).is_ok());
        assert!(check_csrf(&Method::PATCH, &h(&[(CSRF_HEADER, "1"), ("origin", "https://evil.example")]), &d).is_err());
        assert!(check_csrf(&Method::POST, &h(&[(CSRF_HEADER, "1"), ("sec-fetch-site", "cross-site")]), &d).is_err());
        assert!(check_csrf(&Method::POST, &h(&[(CSRF_HEADER, "1"), ("sec-fetch-site", "same-site")]), &d).is_err());
    }
}
