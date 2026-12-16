//! GitHub Actions OIDC: the agent job proves which workflow run it is with a GitHub-signed
//! JWT, which the server exchanges for a run token.
//!
//! Only RS256 is accepted, with a key from GitHub's JWKS (cached for an hour, refetched once
//! when a token names an unknown key, at most once per [`MISS_REFETCH_INTERVAL`]). The
//! token must come from GitHub's issuer, be meant for this service (`aud`), be current (60 s
//! leeway on `exp`/`nbf`), and come from the configured repository id, the agent workflow on
//! `main` (`job_workflow_ref`, compared exactly) and the `agent` environment. The run id and
//! attempt it carries are returned; the caller matches both to the ledger row.

use std::sync::Arc;
use std::time::{Duration, Instant};

use jsonwebtoken::jwk::{AlgorithmParameters, JwkSet, KeyAlgorithm};
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde::Deserialize;

/// GitHub Actions' OIDC issuer.
pub const GITHUB_ISSUER: &str = "https://token.actions.githubusercontent.com";
/// Where GitHub publishes its signing keys.
pub const GITHUB_JWKS_URL: &str = "https://token.actions.githubusercontent.com/.well-known/jwks";
/// How long a fetched JWKS is trusted.
pub const JWKS_TTL: Duration = Duration::from_secs(3600);
/// A token with an unknown `kid` triggers at most one refetch per this interval, so junk
/// tokens cannot make the server hammer GitHub.
pub const MISS_REFETCH_INTERVAL: Duration = Duration::from_secs(60);
/// A JWKS not refreshed for this long is no longer used (fetches keep failing).
pub const MAX_STALE: Duration = Duration::from_secs(24 * 3600);
/// Clock skew allowed on `exp` and `nbf`.
pub const LEEWAY_SECS: u64 = 60;
/// The GitHub environment the agent job runs in.
pub const AGENT_ENVIRONMENT: &str = "agent";
/// The agent workflow on the default branch, after `owner/name/`.
pub const AGENT_WORKFLOW: &str = ".github/workflows/agent.yml@refs/heads/main";
/// Longest token looked at.
const MAX_TOKEN_LEN: usize = 16 * 1024;

/// Where signing keys come from (GitHub in production, a fake in tests).
#[async_trait::async_trait]
pub trait JwksSource: Send + Sync {
    async fn fetch(&self) -> anyhow::Result<JwkSet>;
}

/// GitHub's JWKS over HTTPS.
pub struct HttpJwks {
    client: reqwest::Client,
    url: String,
}

impl HttpJwks {
    pub fn new() -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .user_agent("cliplite-diagnostics-api")
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(HttpJwks { client, url: GITHUB_JWKS_URL.to_string() })
    }
}

#[async_trait::async_trait]
impl JwksSource for HttpJwks {
    async fn fetch(&self) -> anyhow::Result<JwkSet> {
        let resp = self.client.get(&self.url).send().await?.error_for_status()?;
        Ok(serde_json::from_slice::<JwkSet>(&resp.bytes().await?)?)
    }
}

/// What a token must say.
#[derive(Debug, Clone)]
pub struct OidcPolicy {
    /// Accepted `aud` values: the configured audience with and without a trailing slash.
    pub audiences: Vec<String>,
    pub repository_id: String,
    pub job_workflow_ref: String,
    pub environment: String,
}

impl OidcPolicy {
    /// The policy for `github_repo` (`owner/name`) with id `repository_id`.
    pub fn new(audience: &str, repository_id: &str, github_repo: &str) -> Self {
        let bare = audience.trim().trim_end_matches('/').to_string();
        OidcPolicy {
            audiences: vec![bare.clone(), format!("{bare}/")],
            repository_id: repository_id.to_string(),
            job_workflow_ref: format!("{github_repo}/{AGENT_WORKFLOW}"),
            environment: AGENT_ENVIRONMENT.to_string(),
        }
    }
}

/// Why a token was refused. Carries no token content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OidcError {
    /// Not a JWT, or claims of the wrong type.
    Malformed,
    /// Any algorithm but RS256.
    Algorithm,
    /// No `kid`, or a `kid` the JWKS does not have (as an RSA key).
    UnknownKey,
    Signature,
    /// Past `exp` or before `nbf` (beyond the leeway).
    Expired,
    /// A claim has the wrong value (named).
    Claims(&'static str),
    /// The JWKS could not be fetched.
    Jwks,
}

impl std::fmt::Display for OidcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OidcError::Malformed => write!(f, "malformed token"),
            OidcError::Algorithm => write!(f, "algorithm not allowed"),
            OidcError::UnknownKey => write!(f, "unknown signing key"),
            OidcError::Signature => write!(f, "bad signature"),
            OidcError::Expired => write!(f, "expired or not yet valid"),
            OidcError::Claims(c) => write!(f, "claim {c} does not match"),
            OidcError::Jwks => write!(f, "signing keys unavailable"),
        }
    }
}

#[derive(Deserialize)]
struct Claims {
    repository_id: Option<String>,
    job_workflow_ref: Option<String>,
    environment: Option<String>,
    run_id: Option<String>,
    run_attempt: Option<String>,
}

/// The GitHub workflow run (and attempt) a verified token was issued to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunIdentity {
    pub run_id: i64,
    pub run_attempt: i32,
}

#[derive(Default)]
struct Cache {
    set: Option<JwkSet>,
    fetched_at: Option<Instant>,
    last_miss_refetch: Option<Instant>,
    last_failure: Option<Instant>,
}

pub struct OidcVerifier {
    source: Arc<dyn JwksSource>,
    policy: OidcPolicy,
    ttl: Duration,
    cache: tokio::sync::Mutex<Cache>,
}

impl OidcVerifier {
    pub fn new(source: Arc<dyn JwksSource>, policy: OidcPolicy) -> Self {
        Self::with_ttl(source, policy, JWKS_TTL)
    }

    pub fn with_ttl(source: Arc<dyn JwksSource>, policy: OidcPolicy, ttl: Duration) -> Self {
        OidcVerifier { source, policy, ttl, cache: tokio::sync::Mutex::new(Cache::default()) }
    }

    pub fn policy(&self) -> &OidcPolicy {
        &self.policy
    }

    /// Verifies `token` and returns the GitHub run (and attempt) it was issued to.
    pub async fn verify(&self, token: &str) -> Result<RunIdentity, OidcError> {
        if token.is_empty() || token.len() > MAX_TOKEN_LEN {
            return Err(OidcError::Malformed);
        }
        // `alg: none` (and every other unknown name) does not parse as a header at all.
        let header = jsonwebtoken::decode_header(token).map_err(|_| OidcError::Malformed)?;
        if header.alg != Algorithm::RS256 {
            return Err(OidcError::Algorithm);
        }
        let kid = header.kid.ok_or(OidcError::UnknownKey)?;
        let key = self.key(&kid).await?;

        let mut v = Validation::new(Algorithm::RS256);
        v.leeway = LEEWAY_SECS;
        v.validate_exp = true;
        v.validate_nbf = true;
        v.validate_aud = true;
        v.set_issuer(&[GITHUB_ISSUER]);
        v.set_audience(&self.policy.audiences);
        v.set_required_spec_claims(&["exp", "iss", "aud"]);
        let data = jsonwebtoken::decode::<Claims>(token, &key, &v).map_err(|e| {
            use jsonwebtoken::errors::ErrorKind as K;
            match e.kind() {
                K::InvalidSignature => OidcError::Signature,
                K::ExpiredSignature | K::ImmatureSignature => OidcError::Expired,
                K::InvalidAlgorithm | K::InvalidAlgorithmName => OidcError::Algorithm,
                K::InvalidIssuer => OidcError::Claims("iss"),
                K::InvalidAudience => OidcError::Claims("aud"),
                K::MissingRequiredClaim(_) => OidcError::Claims("required"),
                _ => OidcError::Malformed,
            }
        })?;
        let c = data.claims;
        if c.repository_id.as_deref() != Some(self.policy.repository_id.as_str()) {
            return Err(OidcError::Claims("repository_id"));
        }
        if c.job_workflow_ref.as_deref() != Some(self.policy.job_workflow_ref.as_str()) {
            return Err(OidcError::Claims("job_workflow_ref"));
        }
        if c.environment.as_deref() != Some(self.policy.environment.as_str()) {
            return Err(OidcError::Claims("environment"));
        }
        let run_id = positive::<i64>(c.run_id.as_deref()).ok_or(OidcError::Claims("run_id"))?;
        let run_attempt = positive::<i32>(c.run_attempt.as_deref()).ok_or(OidcError::Claims("run_attempt"))?;
        Ok(RunIdentity { run_id, run_attempt })
    }

    /// The RSA key `kid`, from the cache or a fetch.
    async fn key(&self, kid: &str) -> Result<DecodingKey, OidcError> {
        let mut cache = self.cache.lock().await;
        let now = Instant::now();
        let fresh = cache.fetched_at.is_some_and(|t| now.duration_since(t) < self.ttl);
        if !fresh {
            // After a failed fetch, wait before trying again (the stale set may still serve).
            let backing_off = cache.last_failure.is_some_and(|t| now.duration_since(t) < MISS_REFETCH_INTERVAL);
            if !backing_off || cache.set.is_none() {
                self.refresh(&mut cache, now).await?;
            }
        } else if find_rsa(cache.set.as_ref(), kid).is_none() {
            let may_refetch = cache.last_miss_refetch.is_none_or(|t| now.duration_since(t) >= MISS_REFETCH_INTERVAL);
            if may_refetch {
                cache.last_miss_refetch = Some(now);
                self.refresh(&mut cache, now).await?;
            }
        }
        // A set GitHub has not confirmed for a day is no longer trusted.
        if cache.fetched_at.is_none_or(|t| now.duration_since(t) > MAX_STALE) {
            return Err(OidcError::Jwks);
        }
        find_rsa(cache.set.as_ref(), kid).ok_or(OidcError::UnknownKey)
    }

    async fn refresh(&self, cache: &mut Cache, now: Instant) -> Result<(), OidcError> {
        match self.source.fetch().await {
            Ok(set) => {
                cache.set = Some(set);
                cache.fetched_at = Some(now);
                cache.last_failure = None;
                Ok(())
            }
            Err(e) => {
                cache.last_failure = Some(now);
                tracing::warn!("OIDC: JWKS fetch failed: {e:#}");
                // A stale set still serves until a fetch succeeds.
                if cache.set.is_some() {
                    Ok(())
                } else {
                    Err(OidcError::Jwks)
                }
            }
        }
    }
}

/// A positive decimal claim (digits only).
fn positive<T: std::str::FromStr + PartialOrd + Default>(v: Option<&str>) -> Option<T> {
    let v = v.filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))?;
    v.parse::<T>().ok().filter(|n| *n > T::default())
}

/// An RSA signing key with this `kid` (and, when the JWK names one, algorithm RS256).
fn find_rsa(set: Option<&JwkSet>, kid: &str) -> Option<DecodingKey> {
    let jwk = set?.find(kid)?;
    if jwk.common.key_algorithm.is_some_and(|a| a != KeyAlgorithm::RS256) {
        return None;
    }
    match &jwk.algorithm {
        AlgorithmParameters::RSA(p) => DecodingKey::from_rsa_components(&p.n, &p.e).ok(),
        _ => None,
    }
}
