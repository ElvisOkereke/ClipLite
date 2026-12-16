//! A minimal GitHub issues client for the triage endpoint, behind a trait so tests can use
//! [`FakeIssues`] and never touch the network.

use std::sync::Mutex;
use std::time::Duration;

use anyhow::{bail, Context};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// The production API base, for `GitHubIssues::new`.
pub const GITHUB_API: &str = "https://api.github.com";
/// A cached installation token is refreshed when it expires in under this long.
const REFRESH_MARGIN: chrono::Duration = chrono::Duration::minutes(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

#[async_trait]
pub trait IssueTracker: Send + Sync {
    /// Opens an issue; returns its `html_url`.
    async fn create_issue(&self, title: &str, body: &str, labels: &[&str]) -> anyhow::Result<String>;
    /// Comments on the issue at `issue_url` (which must belong to the tracker's repository).
    async fn comment(&self, issue_url: &str, body: &str) -> anyhow::Result<()>;
}

/// The issue number of `https://github.com/{repo}/issues/{n}` (repository compared
/// case-insensitively; a trailing slash, query or fragment is ignored). `None` for any other
/// host, repository or path shape, so a stored URL can never aim a comment elsewhere.
pub fn issue_number(issue_url: &str, repo: &str) -> Option<u64> {
    let rest = issue_url.strip_prefix("https://github.com/")?;
    let rest = rest.split(['#', '?']).next()?.trim_end_matches('/');
    let parts: Vec<&str> = rest.split('/').collect();
    let [owner, name, "issues", n] = parts[..] else { return None };
    let (ro, rn) = repo.split_once('/')?;
    if !owner.eq_ignore_ascii_case(ro) || !name.eq_ignore_ascii_case(rn) {
        return None;
    }
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    n.parse::<u64>().ok().filter(|n| *n > 0)
}

pub struct GitHubIssues {
    client: reqwest::Client,
    api_base: String,
    app_id: u64,
    installation_id: u64,
    key: EncodingKey,
    repo: String,
    /// The cached installation token; the lock is held across a refresh so concurrent calls
    /// share one exchange.
    token: tokio::sync::Mutex<Option<CachedToken>>,
}

struct CachedToken {
    token: String,
    expires_at: DateTime<Utc>,
}

/// Never prints the key or the cached token.
impl std::fmt::Debug for GitHubIssues {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHubIssues")
            .field("api_base", &self.api_base)
            .field("app_id", &self.app_id)
            .field("installation_id", &self.installation_id)
            .field("repo", &self.repo)
            .finish_non_exhaustive()
    }
}

/// Turns literal `\n` (backslash, n) escapes into real newlines and trims the ends.
pub fn normalize_pem(pem: &str) -> String {
    pem.replace("\\r\\n", "\n").replace("\\n", "\n").trim().to_string()
}

/// Parses an RSA private key in PKCS#1 or PKCS#8 PEM form. Secret Manager values often arrive
/// with literal `\n` escapes instead of newlines, so those are accepted. The error never
/// contains any part of the key.
pub fn parse_private_key(pem: &str) -> Result<EncodingKey, &'static str> {
    const BAD: &str = "not a valid RSA private key (expected a PKCS#1 or PKCS#8 PEM)";
    let pem = normalize_pem(pem);
    let key = EncodingKey::from_rsa_pem(pem.as_bytes()).map_err(|_| BAD)?;
    // `from_rsa_pem` only checks the PEM framing; signing parses the key itself.
    app_jwt(1, &key, 0).map_err(|_| BAD)?;
    Ok(key)
}

#[derive(Serialize)]
struct AppClaims {
    iss: String,
    iat: i64,
    exp: i64,
}

/// An RS256 App JWT: `iss` is the app id, `iat` is 60 s in the past to allow clock drift and
/// `exp` is 9 minutes ahead (GitHub's maximum is 10).
pub fn app_jwt(app_id: u64, key: &EncodingKey, now_secs: i64) -> Result<String, jsonwebtoken::errors::Error> {
    let claims = AppClaims { iss: app_id.to_string(), iat: now_secs - 60, exp: now_secs + 9 * 60 };
    jsonwebtoken::encode(&Header::new(Algorithm::RS256), &claims, key)
}

impl GitHubIssues {
    /// `api_base` is `https://api.github.com` in production (tests point it at a local fake).
    pub fn new(
        api_base: impl Into<String>,
        app_id: u64,
        installation_id: u64,
        private_key_pem: &str,
        repo: impl Into<String>,
    ) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .user_agent("cliplite-diagnostics")
            .build()
            .context("build GitHub client")?;
        let key = parse_private_key(private_key_pem).map_err(|e| anyhow::anyhow!("GitHub App private key is {e}"))?;
        Ok(GitHubIssues {
            client,
            api_base: api_base.into().trim_end_matches('/').to_string(),
            app_id,
            installation_id,
            key,
            repo: repo.into(),
            token: tokio::sync::Mutex::new(None),
        })
    }

    /// A valid installation token, exchanging a fresh App JWT for one when there is none or
    /// the cached one expires in under [`REFRESH_MARGIN`].
    async fn installation_token(&self) -> anyhow::Result<String> {
        let mut cached = self.token.lock().await;
        if let Some(c) = cached.as_ref() {
            if c.expires_at - Utc::now() > REFRESH_MARGIN {
                return Ok(c.token.clone());
            }
        }
        #[derive(Deserialize)]
        struct Exchanged {
            token: String,
            expires_at: DateTime<Utc>,
        }
        let jwt = app_jwt(self.app_id, &self.key, Utc::now().timestamp())
            .map_err(|_| anyhow::anyhow!("sign the GitHub App JWT"))?;
        let url = format!("{}/app/installations/{}/access_tokens", self.api_base, self.installation_id);
        let (status, bytes) = self.send(&url, &jwt, None).await?;
        if !status.is_success() {
            tracing::warn!(%status, "GitHub refused the installation token exchange");
            bail!("GitHub answered {status} to the installation token exchange");
        }
        let ex: Exchanged = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("unexpected GitHub installation token response"))?;
        let token = ex.token.clone();
        *cached = Some(CachedToken { token: ex.token, expires_at: ex.expires_at });
        Ok(token)
    }

    /// Sends one POST with `bearer`; returns the status and body. Errors carry only the
    /// failure kind, never a header or the URL's query.
    async fn send(
        &self,
        url: &str,
        bearer: &str,
        body: Option<serde_json::Value>,
    ) -> anyhow::Result<(reqwest::StatusCode, bytes::Bytes)> {
        let mut req = self
            .client
            .post(url)
            .bearer_auth(bearer)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(body) = body {
            req = req.header("Content-Type", "application/json").body(serde_json::to_vec(&body)?);
        }
        let resp = req.send().await.map_err(|e| anyhow::anyhow!("GitHub request failed: {}", failure_kind(&e)))?;
        let status = resp.status();
        let bytes = resp.bytes().await.map_err(|e| anyhow::anyhow!("read GitHub response: {}", failure_kind(&e)))?;
        Ok((status, bytes))
    }

    async fn post(&self, url: &str, body: serde_json::Value) -> anyhow::Result<bytes::Bytes> {
        let token = self.installation_token().await?;
        let (mut status, mut bytes) = self.send(url, &token, Some(body.clone())).await?;
        if status == reqwest::StatusCode::UNAUTHORIZED {
            // The installation token was revoked or invalidated before its expiry: drop it,
            // exchange again and retry once.
            tracing::warn!("GitHub rejected the installation token; exchanging a new one");
            self.token.lock().await.take();
            let token = self.installation_token().await?;
            (status, bytes) = self.send(url, &token, Some(body)).await?;
        }
        if !status.is_success() {
            bail!("GitHub answered {status}");
        }
        Ok(bytes)
    }
}

fn failure_kind(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "timed out"
    } else if e.is_connect() {
        "could not connect"
    } else if e.is_body() || e.is_decode() {
        "bad response body"
    } else {
        "request error"
    }
}

#[async_trait]
impl IssueTracker for GitHubIssues {
    async fn create_issue(&self, title: &str, body: &str, labels: &[&str]) -> anyhow::Result<String> {
        #[derive(Deserialize)]
        struct Created {
            html_url: String,
        }
        let url = format!("{}/repos/{}/issues", self.api_base, self.repo);
        let bytes = self.post(&url, json!({ "title": title, "body": body, "labels": labels })).await?;
        let created: Created = serde_json::from_slice(&bytes).context("parse GitHub issue response")?;
        Ok(created.html_url)
    }

    async fn comment(&self, issue_url: &str, body: &str) -> anyhow::Result<()> {
        let Some(n) = issue_number(issue_url, &self.repo) else {
            bail!("issue url does not belong to {}", self.repo);
        };
        let url = format!("{}/repos/{}/issues/{n}/comments", self.api_base, self.repo);
        self.post(&url, json!({ "body": body })).await?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedIssue {
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
}

/// Records calls instead of making them; issue numbers count up from 1.
pub struct FakeIssues {
    repo: String,
    pub created: Mutex<Vec<CreatedIssue>>,
    /// (issue url, comment body)
    pub comments: Mutex<Vec<(String, String)>>,
}

impl FakeIssues {
    pub fn new(repo: &str) -> Self {
        FakeIssues { repo: repo.to_string(), created: Mutex::default(), comments: Mutex::default() }
    }
}

#[async_trait]
impl IssueTracker for FakeIssues {
    async fn create_issue(&self, title: &str, body: &str, labels: &[&str]) -> anyhow::Result<String> {
        let mut created = self.created.lock().unwrap();
        created.push(CreatedIssue {
            title: title.to_string(),
            body: body.to_string(),
            labels: labels.iter().map(|l| l.to_string()).collect(),
        });
        Ok(format!("https://github.com/{}/issues/{}", self.repo, created.len()))
    }

    async fn comment(&self, issue_url: &str, body: &str) -> anyhow::Result<()> {
        if issue_number(issue_url, &self.repo).is_none() {
            bail!("issue url does not belong to {}", self.repo);
        }
        self.comments.lock().unwrap().push((issue_url.to_string(), body.to_string()));
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn issue_number_parses_urls_in_the_repo() {
        let r = "ElvisOkereke/ClipLite";
        for (url, n) in [
            ("https://github.com/ElvisOkereke/ClipLite/issues/12", Some(12)),
            ("https://github.com/elvisokereke/cliplite/issues/12/", Some(12)),
            ("https://github.com/ElvisOkereke/ClipLite/issues/12#issuecomment-5", Some(12)),
            ("https://github.com/ElvisOkereke/ClipLite/issues/12?x=1", Some(12)),
            ("https://github.com/ElvisOkereke/ClipLite/issues/0", None),
            ("https://github.com/ElvisOkereke/ClipLite/issues/abc", None),
            ("https://github.com/ElvisOkereke/ClipLite/issues/", None),
            ("https://github.com/ElvisOkereke/ClipLite/pull/12", None),
            ("https://github.com/ElvisOkereke/ClipLite/issues/12/extra", None),
            ("https://github.com/ElvisOkereke/Other/issues/12", None),
            ("https://github.com/Other/ClipLite/issues/12", None),
            ("https://github.com.evil.example/ElvisOkereke/ClipLite/issues/12", None),
            ("http://github.com/ElvisOkereke/ClipLite/issues/12", None),
            ("https://evil.example/ElvisOkereke/ClipLite/issues/12", None),
            ("https://user@github.com/ElvisOkereke/ClipLite/issues/12", None),
            ("https://github.com/ElvisOkereke/ClipLite/issues/99999999999999999999", None),
            ("", None),
        ] {
            assert_eq!(issue_number(url, r), n, "{url}");
        }
    }

    #[tokio::test]
    async fn fake_tracker_records_and_checks_the_repo() {
        let f = FakeIssues::new("o/r");
        let url = f.create_issue("t", "b", &["bug"]).await.unwrap();
        assert_eq!(url, "https://github.com/o/r/issues/1");
        f.comment(&url, "hi").await.unwrap();
        assert!(f.comment("https://github.com/x/y/issues/1", "hi").await.is_err());
        assert_eq!(f.comments.lock().unwrap().len(), 1);
    }

    // ---- GitHub App auth ----

    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
    use std::sync::{Arc, OnceLock};

    use axum::extract::{Path, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::post;
    use axum::{Json, Router};
    use jsonwebtoken::{Algorithm, DecodingKey, Validation};
    use rsa::pkcs1::{EncodeRsaPrivateKey, EncodeRsaPublicKey};
    use rsa::pkcs8::EncodePrivateKey;

    pub(crate) struct TestKey {
        pub pkcs1: String,
        pub pkcs8: String,
        pub public_pem: String,
    }

    pub(crate) fn test_key() -> &'static TestKey {
        static KEY: OnceLock<TestKey> = OnceLock::new();
        KEY.get_or_init(|| {
            let key = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048).expect("rsa key");
            TestKey {
                pkcs1: key.to_pkcs1_pem(rsa::pkcs8::LineEnding::LF).unwrap().to_string(),
                pkcs8: key.to_pkcs8_pem(rsa::pkcs8::LineEnding::LF).unwrap().to_string(),
                public_pem: key.to_public_key().to_pkcs1_pem(rsa::pkcs8::LineEnding::LF).unwrap(),
            }
        })
    }

    #[derive(Default)]
    struct FakeGh {
        exchanges: AtomicUsize,
        /// Lifetime the next issued token claims, in seconds.
        expires_in: AtomicI64,
        fail_issues: AtomicBool,
        /// The next issue call answers 401 whatever its token (a revoked token).
        revoke_next: AtomicBool,
        /// Every issue call answers 401.
        revoke_all: AtomicBool,
        /// (request kind, Authorization header, all headers)
        calls: std::sync::Mutex<Vec<(String, String, HeaderMap)>>,
    }

    fn auth_of(h: &HeaderMap) -> String {
        h.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").to_string()
    }

    async fn spawn_fake(state: Arc<FakeGh>) -> String {
        async fn exchange(
            State(s): State<Arc<FakeGh>>,
            Path(id): Path<u64>,
            h: HeaderMap,
        ) -> (StatusCode, Json<serde_json::Value>) {
            s.calls.lock().unwrap().push((format!("exchange:{id}"), auth_of(&h), h));
            let n = s.exchanges.fetch_add(1, Ordering::SeqCst) + 1;
            let exp = chrono::Utc::now() + chrono::Duration::seconds(s.expires_in.load(Ordering::SeqCst));
            let body = json!({
                "token": format!("ghs_installtoken_{n}"),
                "expires_at": exp.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            });
            (StatusCode::CREATED, Json(body))
        }
        async fn issue(State(s): State<Arc<FakeGh>>, h: HeaderMap) -> (StatusCode, String) {
            let auth = auth_of(&h);
            s.calls.lock().unwrap().push(("issue".into(), auth.clone(), h));
            if s.revoke_all.load(Ordering::SeqCst) || s.revoke_next.swap(false, Ordering::SeqCst) {
                return (StatusCode::UNAUTHORIZED, "revoked".into());
            }
            if s.fail_issues.load(Ordering::SeqCst) {
                return (StatusCode::INTERNAL_SERVER_ERROR, format!("boom, you sent {auth}"));
            }
            let n = s.exchanges.load(Ordering::SeqCst);
            if auth != format!("Bearer ghs_installtoken_{n}") {
                return (StatusCode::UNAUTHORIZED, "bad credentials".into());
            }
            (StatusCode::CREATED, json!({"html_url": "https://github.com/o/r/issues/7"}).to_string())
        }
        async fn comment(
            State(s): State<Arc<FakeGh>>,
            Path((_o, _r, n)): Path<(String, String, u64)>,
            h: HeaderMap,
        ) -> (StatusCode, String) {
            s.calls.lock().unwrap().push((format!("comment:{n}"), auth_of(&h), h));
            (StatusCode::CREATED, "{}".into())
        }
        let app = Router::new()
            .route("/app/installations/{id}/access_tokens", post(exchange))
            .route("/repos/{o}/{r}/issues", post(issue))
            .route("/repos/{o}/{r}/issues/{n}/comments", post(comment))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    fn fake_state(expires_in: i64) -> Arc<FakeGh> {
        let s = Arc::new(FakeGh::default());
        s.expires_in.store(expires_in, Ordering::SeqCst);
        s
    }

    fn client(base: &str) -> GitHubIssues {
        GitHubIssues::new(base, 12345, 678, &test_key().pkcs1, "o/r").unwrap()
    }

    #[derive(Deserialize)]
    struct Claims {
        iss: String,
        iat: i64,
        exp: i64,
    }

    fn decode_jwt(jwt: &str) -> jsonwebtoken::TokenData<Claims> {
        let mut v = Validation::new(Algorithm::RS256);
        v.required_spec_claims = ["iss", "exp"].iter().map(|s| s.to_string()).collect();
        let key = DecodingKey::from_rsa_pem(test_key().public_pem.as_bytes()).unwrap();
        jsonwebtoken::decode::<Claims>(jwt, &key, &v).expect("JWT verifies with the public key")
    }

    #[test]
    fn jwt_claims_are_correct_and_signed_rs256() {
        let key = parse_private_key(&test_key().pkcs1).unwrap();
        let now = 1_800_000_000;
        let jwt = app_jwt(12345, &key, now).unwrap();
        let mut v = Validation::new(Algorithm::RS256);
        v.validate_exp = false;
        v.required_spec_claims.clear();
        let dk = DecodingKey::from_rsa_pem(test_key().public_pem.as_bytes()).unwrap();
        let data = jsonwebtoken::decode::<Claims>(&jwt, &dk, &v).unwrap();
        assert_eq!(data.header.alg, Algorithm::RS256);
        assert_eq!(data.claims.iss, "12345");
        assert_eq!(data.claims.iat, now - 60);
        assert_eq!(data.claims.exp, now + 9 * 60);
    }

    #[test]
    fn private_key_accepts_pkcs1_pkcs8_and_escaped_newlines() {
        let k = test_key();
        assert!(parse_private_key(&k.pkcs1).is_ok());
        assert!(parse_private_key(&k.pkcs8).is_ok());
        assert!(parse_private_key(&k.pkcs8.replace('\n', "\\n")).is_ok());
        assert!(parse_private_key(&format!("  {}\n\n", k.pkcs1)).is_ok());
        for bad in ["", "not a key", "-----BEGIN RSA PRIVATE KEY-----\nAAAA\n-----END RSA PRIVATE KEY-----"] {
            assert!(parse_private_key(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn exchanges_a_jwt_for_an_installation_token_and_uses_it() {
        let fake = fake_state(3600);
        let gh = client(&spawn_fake(fake.clone()).await);
        let url = gh.create_issue("t", "b", &["bug"]).await.unwrap();
        assert_eq!(url, "https://github.com/o/r/issues/7");
        gh.comment("https://github.com/o/r/issues/7", "hi").await.unwrap();

        let calls = fake.calls.lock().unwrap();
        let kinds: Vec<&str> = calls.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(kinds, ["exchange:678", "issue", "comment:7"]);
        let (_, auth, h) = &calls[0];
        let jwt = auth.strip_prefix("Bearer ").expect("bearer JWT");
        let data = decode_jwt(jwt);
        assert_eq!(data.claims.iss, "12345");
        assert_eq!(h["accept"], "application/vnd.github+json");
        assert_eq!(h["x-github-api-version"], "2022-11-28");
        assert_eq!(h["user-agent"], "cliplite-diagnostics");
        assert_eq!(calls[1].1, "Bearer ghs_installtoken_1");
        assert_eq!(calls[2].1, "Bearer ghs_installtoken_1");
        assert_eq!(calls[1].2["x-github-api-version"], "2022-11-28");
    }

    #[tokio::test]
    async fn a_cached_token_is_reused() {
        let fake = fake_state(3600);
        let gh = client(&spawn_fake(fake.clone()).await);
        gh.create_issue("a", "b", &[]).await.unwrap();
        gh.create_issue("c", "d", &[]).await.unwrap();
        gh.comment("https://github.com/o/r/issues/7", "hi").await.unwrap();
        assert_eq!(fake.exchanges.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_token_expiring_within_five_minutes_is_refreshed() {
        let fake = fake_state(240);
        let gh = client(&spawn_fake(fake.clone()).await);
        gh.create_issue("a", "b", &[]).await.unwrap();
        assert_eq!(fake.exchanges.load(Ordering::SeqCst), 1);
        gh.create_issue("c", "d", &[]).await.unwrap();
        assert_eq!(fake.exchanges.load(Ordering::SeqCst), 2, "refreshed: expires in under 5 minutes");
        let calls = fake.calls.lock().unwrap();
        assert_eq!(calls.last().unwrap().1, "Bearer ghs_installtoken_2");
    }

    #[tokio::test]
    async fn a_401_clears_the_cache_and_retries_once_with_a_fresh_token() {
        let fake = fake_state(3600);
        let gh = client(&spawn_fake(fake.clone()).await);
        gh.create_issue("a", "b", &[]).await.unwrap();
        assert_eq!(fake.exchanges.load(Ordering::SeqCst), 1);
        fake.revoke_next.store(true, Ordering::SeqCst);
        let url = gh.create_issue("c", "d", &[]).await.unwrap();
        assert_eq!(url, "https://github.com/o/r/issues/7");
        assert_eq!(fake.exchanges.load(Ordering::SeqCst), 2);
        let calls = fake.calls.lock().unwrap();
        let last = calls.last().unwrap();
        assert_eq!((last.0.as_str(), last.1.as_str()), ("issue", "Bearer ghs_installtoken_2"));
    }

    #[tokio::test]
    async fn a_second_401_is_an_error_and_is_not_retried_again() {
        let fake = fake_state(3600);
        let gh = client(&spawn_fake(fake.clone()).await);
        fake.revoke_all.store(true, Ordering::SeqCst);
        let e = gh.create_issue("a", "b", &[]).await.unwrap_err().to_string();
        assert!(e.contains("401"), "{e}");
        assert_eq!(fake.exchanges.load(Ordering::SeqCst), 2, "one exchange, one re-exchange");
        let issue_calls = fake.calls.lock().unwrap().iter().filter(|c| c.0 == "issue").count();
        assert_eq!(issue_calls, 2);
    }

    #[derive(Clone, Default)]
    struct LogBuf(Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for LogBuf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn secrets_never_reach_logs_or_errors() {
        let logs = LogBuf::default();
        let sink = logs.clone();
        let sub = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || sink.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(sub);

        let fake = fake_state(3600);
        let base = spawn_fake(fake.clone()).await;
        let gh = client(&base);
        let mut errors = Vec::new();
        // Success, then a server failure that echoes the installation token back in its body.
        gh.create_issue("a", "b", &[]).await.unwrap();
        fake.fail_issues.store(true, Ordering::SeqCst);
        errors.push(format!("{:#}", gh.create_issue("a", "b", &[]).await.unwrap_err()));
        errors.push(format!("{:?}", gh.comment("https://github.com/o/r/issues/7", "x").await));
        errors.push(format!("{:?}", gh.comment("https://github.com/x/y/issues/7", "x").await.unwrap_err()));
        // An unreachable API.
        let dead = client("http://127.0.0.1:1");
        errors.push(format!("{:#}", dead.create_issue("a", "b", &[]).await.unwrap_err()));

        let jwt = fake.calls.lock().unwrap()[0].1.strip_prefix("Bearer ").unwrap().to_string();
        let pem = &test_key().pkcs1;
        let key_body: Vec<&str> = pem.lines().filter(|l| !l.starts_with("-----")).collect();
        let secrets = [jwt.as_str(), "ghs_installtoken_1", key_body[0], key_body[1]];
        let logged = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
        for s in secrets {
            assert!(!logged.contains(s), "log contains a secret: {s}");
            for e in &errors {
                assert!(!e.contains(s), "error contains a secret {s}: {e}");
            }
        }
        assert!(errors[0].contains("500"), "{}", errors[0]);
        // The key is also redacted when the client itself is debug-printed.
        assert!(!format!("{gh:?}").contains(key_body[0]));
    }
}
