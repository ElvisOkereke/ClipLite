//! Configuration from the environment. Required: `DATABASE_URL`, the four storage
//! variables (`S3_ENDPOINT`, `S3_BUCKET`, `S3_ACCESS_KEY_ID`, `S3_SECRET_ACCESS_KEY`; the
//! old `R2_*` names still work as aliases, `S3_*` wins when both are set),
//! `PUBLIC_BASE_URL`, `SESSION_KEY`, `GITHUB_CLIENT_ID` and `GITHUB_CLIENT_SECRET`.
//! Optional: `DASHBOARD_GITHUB_USER_IDS` (empty or unset means nobody may use the
//! dashboard), `DASHBOARD_DIR` (default `dashboard/dist`), `PORT` (default 8080),
//! `CLIENT_IP_SOURCE`, `CLIENT_IP_TRUSTED_HOPS` (default 1), `TRUST_FLY_CLIENT_IP`,
//! `GLOBAL_CREATES_PER_HOUR` (default 30), `PER_IP_CREATES_PER_HOUR` (default 6),
//! `REAPER_MODE` (`internal` default, or `external`) and `REAPER_TOKEN` (at least 32
//! characters, required with `external`), `AGENT_LEDGER_TOKEN` (at least 32 characters;
//! enables the `/api/agent/*` ledger, session and run evidence routes),
//! `AGENT_MIN_CONSENT_VERSION` (default 2), `AGENT_MONTHLY_CAP_USD` (default 50),
//! `FUELIX_API_KEY` (the model gateway key; enables `/api/agent/llm/*`), `FUELIX_BASE_URL`
//! (default `https://api.fuelix.ai`), `AGENT_PRICES_JSON` (a price table replacing the
//! built-in one), `GITHUB_REPOSITORY_ID` (default `1226809013`), `OIDC_AUDIENCE` (default
//! `PUBLIC_BASE_URL` without a trailing slash) and
//! `GITHUB_REPO` (`owner/name`, default `ElvisOkereke/ClipLite`), the GitHub App that opens
//! issues there: `GITHUB_APP_ID`, `GITHUB_APP_INSTALLATION_ID` (both numeric) and
//! `GITHUB_APP_PRIVATE_KEY` (a PKCS#1 or PKCS#8 PEM; literal `\n` escapes are accepted). All
//! three enable `POST /internal/triage` with the external reaper; setting only some is an
//! error. `TRIAGE_MIN_INSTALLS` (default 2) and `TRIAGE_MIN_REPORTS` (default 3).
//! Startup fails with a list of every missing or
//! invalid variable. The retired `AGENT_EVIDENCE_TOKEN` is ignored (with a startup warning).
//!
//! `CLIENT_IP_SOURCE` (`peer`, `fly` or `cloud_run`) decides where the per-IP rate limit
//! gets the client address; see [`client_ip_source`] for how it is resolved when unset.
//! The server listens dual-stack on `[::]:PORT`, so IPv4 peers appear as IPv4 addresses.

use std::fmt;

/// Where the rate limiter reads the client address from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientIpSource {
    /// The TCP peer address; every forwarding header is ignored.
    Peer,
    /// `Fly-Client-IP`, set by Fly's proxy (the app is only reachable through it).
    Fly,
    /// The last parsable entry of `X-Forwarded-For`, appended by Google's front end.
    CloudRun,
}

/// Whether the background reaper runs inside the process or is triggered from outside.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReaperMode {
    /// An hourly loop in the process.
    #[default]
    Internal,
    /// `POST /internal/reap` with the `REAPER_TOKEN` bearer (e.g. from Cloud Scheduler).
    External,
}

pub const DEFAULT_DASHBOARD_DIR: &str = "dashboard/dist";

/// Default for `GLOBAL_CREATES_PER_HOUR`.
pub const DEFAULT_GLOBAL_CREATES_PER_HOUR: u32 = crate::ratelimit::GLOBAL_CREATES_PER_HOUR;
/// Default for `PER_IP_CREATES_PER_HOUR`.
pub const DEFAULT_PER_IP_CREATES_PER_HOUR: u32 = crate::ratelimit::PER_IP_CREATES_PER_HOUR;

/// The global create ceiling must be at least this many times the per-IP one.
pub const MIN_GLOBAL_TO_PER_IP_RATIO: u32 = 5;

/// Shortest accepted `REAPER_TOKEN` when the external reaper is on.
pub const MIN_REAPER_TOKEN_LEN: usize = 32;

/// Shortest accepted `AGENT_LEDGER_TOKEN`.
pub const MIN_AGENT_TOKEN_LEN: usize = 32;
/// Default for `AGENT_MIN_CONSENT_VERSION`: reports that agreed to an older consent text
/// (or none) are never shown to the agent.
pub const DEFAULT_AGENT_MIN_CONSENT_VERSION: i32 = 2;
/// Default for `GITHUB_REPO`.
pub const DEFAULT_GITHUB_REPO: &str = "ElvisOkereke/ClipLite";
/// Defaults for `TRIAGE_MIN_INSTALLS` and `TRIAGE_MIN_REPORTS`: a group needs at least this
/// many installs and reports before it becomes a GitHub issue.
pub const DEFAULT_TRIAGE_MIN_INSTALLS: i64 = 2;
pub const DEFAULT_TRIAGE_MIN_REPORTS: i64 = 3;
/// Default for `AGENT_MONTHLY_CAP_USD`.
pub const DEFAULT_AGENT_MONTHLY_CAP_USD: f64 = 50.0;
/// Default for `FUELIX_BASE_URL`.
pub const DEFAULT_FUELIX_BASE_URL: &str = "https://api.fuelix.ai";
/// Default for `GITHUB_REPOSITORY_ID` (the numeric id of `ElvisOkereke/ClipLite`).
pub const DEFAULT_GITHUB_REPOSITORY_ID: &str = "1226809013";

/// Shortest accepted `SESSION_KEY` (bytes).
pub const MIN_SESSION_KEY_LEN: usize = 32;

#[derive(Clone)]
pub struct Config {
    pub database_url: String,
    pub s3_endpoint: url::Url,
    pub s3_bucket: String,
    pub s3_access_key_id: String,
    pub s3_secret_access_key: String,
    pub public_base_url: url::Url,
    pub session_key: String,
    pub github_client_id: String,
    pub github_client_secret: String,
    /// Numeric GitHub user ids allowed into the dashboard; empty = everyone rejected.
    pub dashboard_github_user_ids: Vec<u64>,
    /// The built dashboard (`DASHBOARD_DIR`, default `dashboard/dist`).
    pub dashboard_dir: String,
    pub port: u16,
    pub client_ip_source: ClientIpSource,
    /// With `CloudRun`: the Nth `X-Forwarded-For` entry from the right is the client.
    pub client_ip_trusted_hops: u32,
    /// Creates accepted per hour across all clients (`GLOBAL_CREATES_PER_HOUR`).
    pub global_creates_per_hour: u32,
    /// Creates accepted per hour from one client IP (`PER_IP_CREATES_PER_HOUR`).
    pub per_ip_creates_per_hour: u32,
    pub reaper_mode: ReaperMode,
    /// Bearer token for `POST /internal/reap`; unset disables the endpoint.
    pub reaper_token: Option<String>,
    /// `AGENT_EVIDENCE_TOKEN` was set: it is retired and ignored (main warns).
    pub agent_evidence_token_ignored: bool,
    /// The retired `GITHUB_ISSUES_TOKEN` is set (and ignored).
    pub github_issues_token_ignored: bool,
    /// Bearer token for the agent budget and run-ledger routes; unset disables them (and
    /// the session and run evidence routes).
    pub agent_ledger_token: Option<String>,
    /// The model gateway key (a secret); unset disables `/api/agent/llm/*`.
    pub fuelix_api_key: Option<String>,
    /// The model gateway.
    pub fuelix_base_url: url::Url,
    /// Model prices (USD per million tokens).
    pub agent_prices: crate::llm_proxy::Prices,
    /// Numeric id of `github_repo`, which OIDC tokens must carry.
    pub github_repository_id: String,
    /// The `aud` OIDC tokens must carry.
    pub oidc_audience: String,
    /// Lowest `reports.consent_version` the evidence route returns.
    pub agent_min_consent_version: i32,
    /// Monthly spending cap of the agent, in USD (UTC calendar month).
    pub agent_monthly_cap_usd: f64,
    /// The GitHub repository (`owner/name`) that groups' issue links must point into.
    pub github_repo: String,
    /// The GitHub App (id, installation id and private key PEM) that opens and comments on
    /// issues in `github_repo`. All three are set or none; unset disables
    /// `POST /internal/triage`. The key has real newlines and is known to parse.
    pub github_app_id: Option<u64>,
    pub github_app_installation_id: Option<u64>,
    pub github_app_private_key: Option<String>,
    /// Installs a group needs before triage opens an issue for it.
    pub triage_min_installs: i64,
    /// Reports a group needs before triage opens an issue for it.
    pub triage_min_reports: i64,
    /// `PUBLIC_BASE_URL` without a trailing slash: where issue bodies link the dashboard.
    pub dashboard_base: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError(pub Vec<String>);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid configuration:")?;
        for p in &self.0 {
            write!(f, "\n  - {p}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ConfigError {}

impl Config {
    pub fn from_env() -> Result<Config, ConfigError> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Config, ConfigError> {
        let mut problems = Vec::new();
        let trimmed = |k: &str| get(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let mut req = |k: &str| match trimmed(k) {
            Some(v) => v,
            None => {
                problems.push(format!("{k} is required but not set"));
                String::new()
            }
        };
        let database_url = req("DATABASE_URL");
        let public_base_url = req("PUBLIC_BASE_URL");
        let session_key = req("SESSION_KEY");
        let github_client_id = req("GITHUB_CLIENT_ID");
        let github_client_secret = req("GITHUB_CLIENT_SECRET");
        // `S3_*` is preferred, `R2_*` is the older alias.
        let mut storage = |s3: &str, r2: &str| match trimmed(s3).or_else(|| trimmed(r2)) {
            Some(v) => v,
            None => {
                problems.push(format!("{s3} (or {r2}) is required but not set"));
                String::new()
            }
        };
        let s3_endpoint = storage("S3_ENDPOINT", "R2_ENDPOINT");
        let s3_bucket = storage("S3_BUCKET", "R2_BUCKET");
        let s3_access_key_id = storage("S3_ACCESS_KEY_ID", "R2_ACCESS_KEY_ID");
        let s3_secret_access_key = storage("S3_SECRET_ACCESS_KEY", "R2_SECRET_ACCESS_KEY");

        // Values are never echoed: some of them are secrets.
        let mut url = |k: &str, v: &str| -> url::Url {
            match url::Url::parse(v) {
                Ok(u) if matches!(u.scheme(), "http" | "https") && u.host().is_some() => u,
                _ => {
                    if !v.is_empty() {
                        problems.push(format!("{k} must be an http(s) URL"));
                    }
                    url::Url::parse("http://invalid.invalid").expect("static URL")
                }
            }
        };
        let s3_endpoint = url("S3_ENDPOINT (or R2_ENDPOINT)", &s3_endpoint);
        let public_base_url = url("PUBLIC_BASE_URL", &public_base_url);
        if !session_key.is_empty() && session_key.len() < MIN_SESSION_KEY_LEN {
            problems.push(format!("SESSION_KEY must be at least {MIN_SESSION_KEY_LEN} bytes"));
        }
        let dashboard_github_user_ids = match get("DASHBOARD_GITHUB_USER_IDS") {
            None => Vec::new(),
            Some(v) => v
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::parse::<u64>)
                .collect::<Result<Vec<_>, _>>()
                .unwrap_or_else(|_| {
                    problems.push("DASHBOARD_GITHUB_USER_IDS must be comma-separated numeric GitHub user ids".into());
                    Vec::new()
                }),
        };
        let dashboard_dir = trimmed("DASHBOARD_DIR").unwrap_or_else(|| DEFAULT_DASHBOARD_DIR.to_string());
        let port = match trimmed("PORT") {
            None => 8080,
            Some(v) => v.parse().unwrap_or_else(|_| {
                problems.push("PORT must be a port number".into());
                0
            }),
        };
        let client_ip_source = client_ip_source(
            get("CLIENT_IP_SOURCE").as_deref(),
            get("TRUST_FLY_CLIENT_IP").as_deref(),
            get("K_SERVICE").as_deref(),
            get("FLY_APP_NAME").as_deref(),
        )
        .unwrap_or_else(|e| {
            problems.push(e);
            ClientIpSource::Peer
        });
        let mut positive = |k: &str, default: u32| match trimmed(k) {
            None => default,
            Some(v) => match v.parse::<u32>() {
                Ok(n) if n >= 1 => n,
                _ => {
                    problems.push(format!("{k} must be a whole number, at least 1"));
                    default
                }
            },
        };
        let client_ip_trusted_hops = positive("CLIENT_IP_TRUSTED_HOPS", 1);
        let global_creates_per_hour = positive("GLOBAL_CREATES_PER_HOUR", DEFAULT_GLOBAL_CREATES_PER_HOUR);
        let per_ip_creates_per_hour = positive("PER_IP_CREATES_PER_HOUR", DEFAULT_PER_IP_CREATES_PER_HOUR);
        if u64::from(global_creates_per_hour)
            < u64::from(MIN_GLOBAL_TO_PER_IP_RATIO) * u64::from(per_ip_creates_per_hour)
        {
            problems.push(format!(
                "GLOBAL_CREATES_PER_HOUR must be at least {MIN_GLOBAL_TO_PER_IP_RATIO} times PER_IP_CREATES_PER_HOUR"
            ));
        }
        let reaper_mode = match trimmed("REAPER_MODE").map(|v| v.to_ascii_lowercase()).as_deref() {
            None | Some("internal") => ReaperMode::Internal,
            Some("external") => ReaperMode::External,
            Some(_) => {
                problems.push("REAPER_MODE must be internal or external".into());
                ReaperMode::Internal
            }
        };
        let reaper_token = trimmed("REAPER_TOKEN");
        if reaper_mode == ReaperMode::External {
            match &reaper_token {
                None => problems.push("REAPER_TOKEN is required when REAPER_MODE=external".into()),
                Some(t) if t.len() < MIN_REAPER_TOKEN_LEN => {
                    problems.push(format!("REAPER_TOKEN must be at least {MIN_REAPER_TOKEN_LEN} characters"))
                }
                Some(_) => {}
            }
        }
        let mut agent_token = |k: &str| {
            let t = trimmed(k);
            if t.as_ref().is_some_and(|t| t.len() < MIN_AGENT_TOKEN_LEN) {
                problems.push(format!("{k} must be at least {MIN_AGENT_TOKEN_LEN} characters"));
            }
            t
        };
        let agent_evidence_token_ignored = trimmed("AGENT_EVIDENCE_TOKEN").is_some();
        let github_issues_token_ignored = trimmed("GITHUB_ISSUES_TOKEN").is_some();
        let agent_ledger_token = agent_token("AGENT_LEDGER_TOKEN");
        let fuelix_api_key = trimmed("FUELIX_API_KEY");
        if fuelix_api_key.as_ref().is_some_and(|k| k.chars().any(|c| c.is_control())) {
            problems.push("FUELIX_API_KEY contains control characters".into());
        }
        let fuelix_base_url = trimmed("FUELIX_BASE_URL").unwrap_or_else(|| DEFAULT_FUELIX_BASE_URL.to_string());
        let fuelix_base_url = match url::Url::parse(&fuelix_base_url) {
            Ok(u) if matches!(u.scheme(), "http" | "https") && u.host().is_some() => u,
            _ => {
                problems.push("FUELIX_BASE_URL must be an http(s) URL".into());
                url::Url::parse(DEFAULT_FUELIX_BASE_URL).expect("static URL")
            }
        };
        let agent_prices = match get("AGENT_PRICES_JSON").filter(|v| !v.trim().is_empty()) {
            None => crate::llm_proxy::default_prices(),
            Some(v) => crate::llm_proxy::parse_prices(&v).unwrap_or_else(|e| {
                problems.push(format!("AGENT_PRICES_JSON: {e}"));
                crate::llm_proxy::default_prices()
            }),
        };
        let github_repository_id =
            trimmed("GITHUB_REPOSITORY_ID").unwrap_or_else(|| DEFAULT_GITHUB_REPOSITORY_ID.to_string());
        if !github_repository_id.bytes().all(|b| b.is_ascii_digit()) {
            problems.push("GITHUB_REPOSITORY_ID must be a numeric GitHub repository id".into());
        }
        let agent_min_consent_version = match trimmed("AGENT_MIN_CONSENT_VERSION") {
            None => DEFAULT_AGENT_MIN_CONSENT_VERSION,
            Some(v) => v.parse::<i32>().ok().filter(|n| *n >= 1).unwrap_or_else(|| {
                problems.push("AGENT_MIN_CONSENT_VERSION must be a whole number, at least 1".into());
                DEFAULT_AGENT_MIN_CONSENT_VERSION
            }),
        };
        let agent_monthly_cap_usd = match trimmed("AGENT_MONTHLY_CAP_USD") {
            None => DEFAULT_AGENT_MONTHLY_CAP_USD,
            Some(v) => v.parse::<f64>().ok().filter(|n| n.is_finite() && *n > 0.0).unwrap_or_else(|| {
                problems.push("AGENT_MONTHLY_CAP_USD must be a number greater than 0".into());
                DEFAULT_AGENT_MONTHLY_CAP_USD
            }),
        };
        let github_repo = trimmed("GITHUB_REPO").unwrap_or_else(|| DEFAULT_GITHUB_REPO.to_string());
        if !valid_repo(&github_repo) {
            problems.push("GITHUB_REPO must look like owner/name".into());
        }
        let mut app_number = |k: &str| {
            let v = trimmed(k)?;
            match v.parse::<u64>().ok().filter(|n| *n >= 1) {
                Some(n) => Some(n),
                None => {
                    problems.push(format!("{k} must be a whole number, at least 1"));
                    None
                }
            }
        };
        let github_app_id = app_number("GITHUB_APP_ID");
        let github_app_installation_id = app_number("GITHUB_APP_INSTALLATION_ID");
        // Not `trimmed`: the PEM is multi-line, and the key's text must never reach an error.
        let github_app_private_key = match get("GITHUB_APP_PRIVATE_KEY").filter(|v| !v.trim().is_empty()) {
            None => None,
            Some(v) => match crate::github::parse_private_key(&v) {
                Ok(_) => Some(crate::github::normalize_pem(&v)),
                Err(e) => {
                    problems.push(format!("GITHUB_APP_PRIVATE_KEY is {e}"));
                    None
                }
            },
        };
        let app_set = [
            ("GITHUB_APP_ID", trimmed("GITHUB_APP_ID").is_some()),
            ("GITHUB_APP_INSTALLATION_ID", trimmed("GITHUB_APP_INSTALLATION_ID").is_some()),
            ("GITHUB_APP_PRIVATE_KEY", get("GITHUB_APP_PRIVATE_KEY").is_some_and(|v| !v.trim().is_empty())),
        ];
        if app_set.iter().any(|(_, set)| *set) && !app_set.iter().all(|(_, set)| *set) {
            let missing: Vec<&str> = app_set.iter().filter(|(_, set)| !*set).map(|(k, _)| *k).collect();
            problems.push(format!(
                "the GitHub App needs GITHUB_APP_ID, GITHUB_APP_INSTALLATION_ID and GITHUB_APP_PRIVATE_KEY together; missing {}",
                missing.join(", ")
            ));
        }
        let mut min_count = |k: &str, default: i64| match trimmed(k) {
            None => default,
            Some(v) => v.parse::<i64>().ok().filter(|n| *n >= 1).unwrap_or_else(|| {
                problems.push(format!("{k} must be a whole number, at least 1"));
                default
            }),
        };
        let triage_min_installs = min_count("TRIAGE_MIN_INSTALLS", DEFAULT_TRIAGE_MIN_INSTALLS);
        let triage_min_reports = min_count("TRIAGE_MIN_REPORTS", DEFAULT_TRIAGE_MIN_REPORTS);
        let dashboard_base = public_base_url.as_str().trim_end_matches('/').to_string();
        let oidc_audience = trimmed("OIDC_AUDIENCE").unwrap_or_else(|| dashboard_base.clone());
        let tokens = [
            ("AGENT_LEDGER_TOKEN", &agent_ledger_token),
            ("FUELIX_API_KEY", &fuelix_api_key),
            ("REAPER_TOKEN", &reaper_token),
        ];
        for (i, (a, ta)) in tokens.iter().enumerate() {
            for (b, tb) in &tokens[i + 1..] {
                if ta.is_some() && ta == tb {
                    problems.push(format!("{a} and {b} must be different"));
                }
            }
        }
        if !problems.is_empty() {
            return Err(ConfigError(problems));
        }
        Ok(Config {
            database_url,
            s3_endpoint,
            s3_bucket,
            s3_access_key_id,
            s3_secret_access_key,
            public_base_url,
            session_key,
            github_client_id,
            github_client_secret,
            dashboard_github_user_ids,
            dashboard_dir,
            port,
            client_ip_source,
            client_ip_trusted_hops,
            global_creates_per_hour,
            per_ip_creates_per_hour,
            reaper_mode,
            reaper_token,
            agent_evidence_token_ignored,
            github_issues_token_ignored,
            agent_ledger_token,
            fuelix_api_key,
            fuelix_base_url,
            agent_prices,
            github_repository_id,
            oidc_audience,
            agent_min_consent_version,
            agent_monthly_cap_usd,
            github_repo,
            github_app_id,
            github_app_installation_id,
            github_app_private_key,
            triage_min_installs,
            triage_min_reports,
            dashboard_base,
        })
    }
}

/// `owner/name`: two non-empty parts of letters, digits, `.`, `_` and `-`.
fn valid_repo(s: &str) -> bool {
    let part = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    s.split_once('/').is_some_and(|(o, n)| part(o) && part(n))
}

/// Where to read the client address from, in order of precedence:
/// 1. an explicit `CLIENT_IP_SOURCE` (`peer`, `fly`, `cloud_run`);
/// 2. the legacy `TRUST_FLY_CLIENT_IP=true` means `Fly`;
/// 3. `K_SERVICE` set (Cloud Run sets it) means `CloudRun`;
/// 4. `FLY_APP_NAME` set (Fly sets it) means `Fly`;
/// 5. otherwise `Peer`.
///
/// Only a platform's own proxy can reach the app there, and it writes the header, so the
/// guesses in 3 and 4 are safe; anywhere else the headers could be forged.
pub fn client_ip_source(
    explicit: Option<&str>,
    legacy_trust_fly: Option<&str>,
    k_service: Option<&str>,
    fly_app_name: Option<&str>,
) -> Result<ClientIpSource, String> {
    let set = |v: Option<&str>| v.is_some_and(|v| !v.trim().is_empty());
    let norm = |v: &str| v.trim().to_ascii_lowercase().replace('-', "_");
    if let Some(v) = explicit.map(norm).filter(|v| !v.is_empty()) {
        return match v.as_str() {
            "peer" => Ok(ClientIpSource::Peer),
            "fly" => Ok(ClientIpSource::Fly),
            "cloud_run" | "cloudrun" => Ok(ClientIpSource::CloudRun),
            _ => Err("CLIENT_IP_SOURCE must be peer, fly or cloud_run".into()),
        };
    }
    match legacy_trust_fly.map(norm).as_deref() {
        Some("true") | Some("1") => return Ok(ClientIpSource::Fly),
        None | Some("") | Some("false") | Some("0") => {}
        Some(_) => return Err("TRUST_FLY_CLIENT_IP must be true or false".into()),
    }
    Ok(if set(k_service) {
        ClientIpSource::CloudRun
    } else if set(fly_app_name) {
        ClientIpSource::Fly
    } else {
        ClientIpSource::Peer
    })
}

/// A startup warning when the service runs on Cloud Run (`K_SERVICE` set) but the client
/// address would not come from `X-Forwarded-For`: every client would then share the
/// proxy's rate-limit key (peer) or be trusted on a header Google does not set (fly).
pub fn source_warning(k_service: Option<&str>, source: ClientIpSource) -> Option<&'static str> {
    let on_cloud_run = k_service.is_some_and(|v| !v.trim().is_empty());
    (on_cloud_run && source != ClientIpSource::CloudRun).then_some(
        "K_SERVICE is set (Cloud Run) but CLIENT_IP_SOURCE is not cloud_run: per-IP rate limits will not key on the real client address",
    )
}

/// Never prints secrets.
impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("database_url", &"<redacted>")
            .field("s3_endpoint", &self.s3_endpoint.as_str())
            .field("s3_bucket", &self.s3_bucket)
            .field("s3_access_key_id", &"<redacted>")
            .field("s3_secret_access_key", &"<redacted>")
            .field("public_base_url", &self.public_base_url.as_str())
            .field("session_key", &"<redacted>")
            .field("github_client_id", &self.github_client_id)
            .field("github_client_secret", &"<redacted>")
            .field("dashboard_github_user_ids", &self.dashboard_github_user_ids)
            .field("dashboard_dir", &self.dashboard_dir)
            .field("port", &self.port)
            .field("client_ip_source", &self.client_ip_source)
            .field("client_ip_trusted_hops", &self.client_ip_trusted_hops)
            .field("global_creates_per_hour", &self.global_creates_per_hour)
            .field("per_ip_creates_per_hour", &self.per_ip_creates_per_hour)
            .field("reaper_mode", &self.reaper_mode)
            .field("reaper_token", &self.reaper_token.as_ref().map(|_| "<redacted>"))
            .field("agent_evidence_token_ignored", &self.agent_evidence_token_ignored)
            .field("github_issues_token_ignored", &self.github_issues_token_ignored)
            .field("agent_ledger_token", &self.agent_ledger_token.as_ref().map(|_| "<redacted>"))
            .field("fuelix_api_key", &self.fuelix_api_key.as_ref().map(|_| "<redacted>"))
            .field("fuelix_base_url", &self.fuelix_base_url.as_str())
            .field("agent_prices", &self.agent_prices)
            .field("github_repository_id", &self.github_repository_id)
            .field("oidc_audience", &self.oidc_audience)
            .field("agent_min_consent_version", &self.agent_min_consent_version)
            .field("agent_monthly_cap_usd", &self.agent_monthly_cap_usd)
            .field("github_repo", &self.github_repo)
            .field("github_app_id", &self.github_app_id)
            .field("github_app_installation_id", &self.github_app_installation_id)
            .field("github_app_private_key", &self.github_app_private_key.as_ref().map(|_| "<redacted>"))
            .field("triage_min_installs", &self.triage_min_installs)
            .field("triage_min_reports", &self.triage_min_reports)
            .field("dashboard_base", &self.dashboard_base)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn full() -> HashMap<&'static str, String> {
        HashMap::from([
            ("DATABASE_URL", "postgres://u:dbpass@localhost/db".to_string()),
            ("R2_ENDPOINT", "https://acct.r2.cloudflarestorage.com".to_string()),
            ("R2_BUCKET", "cliplite-diagnostics".to_string()),
            ("R2_ACCESS_KEY_ID", "AKIDSECRETISH".to_string()),
            ("R2_SECRET_ACCESS_KEY", "r2-secret-value".to_string()),
            ("PUBLIC_BASE_URL", "https://diag.example.com".to_string()),
            ("SESSION_KEY", "k".repeat(64)),
            ("GITHUB_CLIENT_ID", "gh-client".to_string()),
            ("GITHUB_CLIENT_SECRET", "gh-secret-value".to_string()),
            ("DASHBOARD_GITHUB_USER_IDS", "123, 456".to_string()),
        ])
    }

    fn load(m: &HashMap<&'static str, String>) -> Result<Config, ConfigError> {
        Config::from_lookup(|k| m.get(k).cloned())
    }

    #[test]
    fn triage_settings_default_and_validate() {
        let mut m = full();
        let c = load(&m).unwrap();
        assert_eq!((c.triage_min_installs, c.triage_min_reports), (2, 3));
        assert_eq!((c.github_app_id, c.github_app_private_key.as_deref()), (None, None));
        assert_eq!(c.dashboard_base.as_str(), "https://diag.example.com");
        m.insert("TRIAGE_MIN_INSTALLS", "5".into());
        m.insert("TRIAGE_MIN_REPORTS", "9".into());
        let c = load(&m).unwrap();
        assert_eq!((c.triage_min_installs, c.triage_min_reports), (5, 9));
        for bad in ["0", "x", "-1"] {
            m.insert("TRIAGE_MIN_REPORTS", bad.into());
            assert!(load(&m).unwrap_err().to_string().contains("TRIAGE_MIN_REPORTS"), "{bad}");
        }
    }

    fn with_app(m: &mut HashMap<&'static str, String>) {
        m.insert("GITHUB_APP_ID", " 12345 ".into());
        m.insert("GITHUB_APP_INSTALLATION_ID", "678".into());
        m.insert("GITHUB_APP_PRIVATE_KEY", crate::github::tests::test_key().pkcs1.clone());
    }

    #[test]
    fn github_app_settings_load_and_the_key_is_redacted() {
        let k = crate::github::tests::test_key();
        let mut m = full();
        with_app(&mut m);
        let c = load(&m).unwrap();
        assert_eq!((c.github_app_id, c.github_app_installation_id), (Some(12345), Some(678)));
        assert_eq!(c.github_app_private_key.as_deref(), Some(k.pkcs1.trim()));
        let dbg = format!("{c:?}");
        let body = k.pkcs1.lines().nth(1).unwrap();
        assert!(!dbg.contains(body) && dbg.contains("<redacted>"));
        // PKCS#8, and a key whose newlines arrive as literal `\n` escapes.
        m.insert("GITHUB_APP_PRIVATE_KEY", k.pkcs8.replace('\n', "\\n"));
        let c = load(&m).unwrap();
        assert_eq!(c.github_app_private_key.as_deref(), Some(k.pkcs8.trim()));
    }

    #[test]
    fn the_retired_issues_token_is_flagged_and_ignored() {
        let mut m = full();
        assert!(!load(&m).unwrap().github_issues_token_ignored);
        m.insert("GITHUB_ISSUES_TOKEN", "ghp_old_secret".into());
        let c = load(&m).unwrap();
        assert!(c.github_issues_token_ignored);
        assert_eq!(c.github_app_id, None);
        assert!(!format!("{c:?}").contains("ghp_old_secret"));
    }

    #[test]
    fn github_app_settings_are_all_or_none_and_validated() {
        let k = crate::github::tests::test_key();
        for drop in ["GITHUB_APP_ID", "GITHUB_APP_INSTALLATION_ID", "GITHUB_APP_PRIVATE_KEY"] {
            let mut m = full();
            with_app(&mut m);
            m.remove(drop);
            let e = load(&m).unwrap_err().to_string();
            assert!(e.contains("together") && e.contains(drop), "{drop}: {e}");
        }
        for (name, bad) in [("GITHUB_APP_ID", "abc"), ("GITHUB_APP_ID", "0"), ("GITHUB_APP_INSTALLATION_ID", "-3")] {
            let mut m = full();
            with_app(&mut m);
            m.insert(name, bad.into());
            assert!(load(&m).unwrap_err().to_string().contains(name), "{name}={bad}");
        }
        let body = k.pkcs1.lines().nth(1).unwrap().to_string();
        let corrupt = k.pkcs1.replace(&body, "AAAA");
        let junk = "-----BEGIN RSA PRIVATE KEY-----\\nQUJD\\n-----END RSA PRIVATE KEY-----".to_string();
        for bad in ["not a pem".to_string(), junk, corrupt] {
            let mut m = full();
            with_app(&mut m);
            m.insert("GITHUB_APP_PRIVATE_KEY", bad);
            let e = load(&m).unwrap_err().to_string();
            assert!(e.contains("GITHUB_APP_PRIVATE_KEY"), "{e}");
            assert!(!e.contains(&body) && !e.contains("QUJD") && !e.contains("not a pem"), "key echoed: {e}");
        }
    }

    /// The Terraform deploy before `agent_loop_enabled` (R21): the plain agent env is set,
    /// the five agent-loop secrets are not mounted. The server must start with every agent
    /// feature off.
    #[test]
    fn starts_with_agent_features_off_when_no_agent_secret_is_mounted() {
        let mut m = full();
        m.insert("REAPER_MODE", "external".into());
        m.insert("REAPER_TOKEN", "r".repeat(40));
        for (k, v) in [
            ("TRIAGE_MIN_INSTALLS", "2"),
            ("TRIAGE_MIN_REPORTS", "3"),
            ("AGENT_MIN_CONSENT_VERSION", "2"),
            ("AGENT_MONTHLY_CAP_USD", "50"),
            ("GITHUB_REPO", "ElvisOkereke/ClipLite"),
            ("GITHUB_REPOSITORY_ID", "1226809013"),
            ("FUELIX_BASE_URL", "https://api.fuelix.ai"),
        ] {
            m.insert(k, v.into());
        }
        let c = load(&m).unwrap();
        assert_eq!((c.agent_ledger_token.as_deref(), c.fuelix_api_key.as_deref()), (None, None));
        assert_eq!((c.github_app_id, c.github_app_installation_id), (None, None));
        assert_eq!(c.github_app_private_key.as_deref(), None);
    }

    #[test]
    fn loads_a_full_environment() {
        let c = load(&full()).unwrap();
        assert_eq!(c.s3_bucket, "cliplite-diagnostics");
        assert_eq!(c.dashboard_github_user_ids, vec![123, 456]);
        assert_eq!(c.port, 8080);
        assert_eq!(c.dashboard_dir, "dashboard/dist");
        assert_eq!(c.client_ip_source, ClientIpSource::Peer, "peer by default");
        assert_eq!(c.global_creates_per_hour, 30);
        assert_eq!(c.reaper_mode, ReaperMode::Internal);
        assert_eq!(c.reaper_token, None);
        assert_eq!((c.agent_evidence_token_ignored, c.agent_ledger_token), (false, None));
        assert_eq!((c.agent_min_consent_version, c.agent_monthly_cap_usd), (2, 50.0));
        assert_eq!(c.fuelix_api_key, None);
        assert_eq!(c.fuelix_base_url.as_str(), "https://api.fuelix.ai/");
        assert_eq!(c.agent_prices, crate::llm_proxy::default_prices());
        assert_eq!(c.github_repository_id, "1226809013");
        assert_eq!(c.oidc_audience, "https://diag.example.com");
    }

    #[test]
    fn model_proxy_and_oidc_settings() {
        let mut m = full();
        m.insert("FUELIX_API_KEY", " fx-secret-gateway-key ".into());
        m.insert("FUELIX_BASE_URL", "http://127.0.0.1:9999/".into());
        m.insert("GITHUB_REPOSITORY_ID", "42".into());
        m.insert("OIDC_AUDIENCE", "https://aud.example".into());
        let prices = r#"{"claude-sonnet-5-5":{"input":3,"output":15,"cache_read":0.3,"cache_write":3.75},
                         "claude-opus-5-5":{"input":4,"output":20,"cache_read":0.2,"cache_write":5},
                         "claude-haiku-5-5":{"input":0.1,"output":0.5,"cache_read":0.01,"cache_write":0.125}}"#;
        m.insert("AGENT_PRICES_JSON", prices.into());
        let c = load(&m).unwrap();
        assert_eq!(c.fuelix_api_key.as_deref(), Some("fx-secret-gateway-key"));
        assert_eq!(c.fuelix_base_url.as_str(), "http://127.0.0.1:9999/");
        assert_eq!((c.github_repository_id.as_str(), c.oidc_audience.as_str()), ("42", "https://aud.example"));
        assert_eq!(c.agent_prices["claude-sonnet-5-5"].input, 3.0);
        assert!(!format!("{c:?}").contains("fx-secret-gateway-key"));
        for (k, bad) in [
            ("FUELIX_BASE_URL", "not a url"),
            ("GITHUB_REPOSITORY_ID", "ElvisOkereke/ClipLite"),
            ("GITHUB_REPOSITORY_ID", "-1"),
            ("AGENT_PRICES_JSON", "{}"),
            ("AGENT_PRICES_JSON", "not json"),
            ("FUELIX_API_KEY", "fx-part-one\nfx-part-two"),
        ] {
            let mut m = full();
            m.insert(k, bad.into());
            let e = load(&m).unwrap_err().to_string();
            assert!(e.contains(k), "{k}={bad}: {e}");
            assert!(!e.contains("fx-part"), "{e}");
        }
    }

    #[test]
    fn the_retired_evidence_token_is_ignored() {
        let mut m = full();
        m.insert("AGENT_EVIDENCE_TOKEN", "short".into());
        let c = load(&m).unwrap();
        assert!(c.agent_evidence_token_ignored);
        assert!(!format!("{c:?}").contains("short"));
        m.insert("AGENT_EVIDENCE_TOKEN", " ".into());
        assert!(!load(&m).unwrap().agent_evidence_token_ignored);
    }

    #[test]
    fn github_repo_defaults_and_is_validated() {
        let mut m = full();
        assert_eq!(load(&m).unwrap().github_repo, "ElvisOkereke/ClipLite");
        m.insert("GITHUB_REPO", " octo/hello-world.rs ".into());
        assert_eq!(load(&m).unwrap().github_repo, "octo/hello-world.rs");
        for bad in ["octo", "a/b/c", "/x", "x/", "a b/c", "a/b?x", "https://github.com/a/b"] {
            m.insert("GITHUB_REPO", bad.into());
            assert!(load(&m).unwrap_err().to_string().contains("GITHUB_REPO"), "{bad}");
        }
    }

    #[test]
    fn the_bearer_tokens_must_differ() {
        let mut m = full();
        let t = "t".repeat(32);
        m.insert("FUELIX_API_KEY", t.clone());
        m.insert("AGENT_LEDGER_TOKEN", t.clone());
        assert!(load(&m).unwrap_err().to_string().contains("must be different"));
        m.insert("AGENT_LEDGER_TOKEN", "u".repeat(32));
        assert!(load(&m).is_ok());
        m.insert("REAPER_TOKEN", t);
        assert!(load(&m).unwrap_err().to_string().contains("REAPER_TOKEN"));
    }

    #[test]
    fn agent_settings() {
        let mut m = full();
        let l = "l".repeat(40);
        m.insert("AGENT_LEDGER_TOKEN", format!(" {l} "));
        m.insert("AGENT_MIN_CONSENT_VERSION", "3".into());
        m.insert("AGENT_MONTHLY_CAP_USD", "12.5".into());
        let c = load(&m).unwrap();
        assert_eq!(c.agent_ledger_token, Some(l));
        assert_eq!((c.agent_min_consent_version, c.agent_monthly_cap_usd), (3, 12.5));
        // Blank means unset.
        m.insert("AGENT_LEDGER_TOKEN", " ".into());
        assert_eq!(load(&m).unwrap().agent_ledger_token, None);
    }

    #[test]
    fn agent_tokens_must_be_long_when_set_and_values_valid() {
        let k = "AGENT_LEDGER_TOKEN";
        let mut m = full();
        m.insert(k, "t".repeat(31));
        let e = load(&m).unwrap_err().to_string();
        assert!(e.contains(k) && e.contains("32"), "{e}");
        m.insert(k, "t".repeat(32));
        assert!(load(&m).is_ok());
        for (k, bad) in [
            ("AGENT_MIN_CONSENT_VERSION", "0"),
            ("AGENT_MIN_CONSENT_VERSION", "x"),
            ("AGENT_MONTHLY_CAP_USD", "0"),
            ("AGENT_MONTHLY_CAP_USD", "-5"),
            ("AGENT_MONTHLY_CAP_USD", "NaN"),
            ("AGENT_MONTHLY_CAP_USD", "inf"),
            ("AGENT_MONTHLY_CAP_USD", "lots"),
        ] {
            let mut m = full();
            m.insert(k, bad.into());
            assert!(load(&m).unwrap_err().to_string().contains(k), "{k}={bad}");
        }
    }

    #[test]
    fn client_ip_source_precedence() {
        use ClientIpSource::*;
        let src = client_ip_source;
        assert_eq!(src(None, None, None, None), Ok(Peer));
        assert_eq!(src(Some(""), Some(""), Some(" "), Some("")), Ok(Peer));
        assert_eq!(src(None, None, Some("diag"), None), Ok(CloudRun));
        assert_eq!(src(None, None, None, Some("cliplite-diag")), Ok(Fly));
        // K_SERVICE beats FLY_APP_NAME.
        assert_eq!(src(None, None, Some("diag"), Some("app")), Ok(CloudRun));
        // Legacy TRUST_FLY_CLIENT_IP=true means Fly, ahead of the platform hints.
        assert_eq!(src(None, Some("true"), Some("diag"), None), Ok(Fly));
        assert_eq!(src(None, Some("1"), None, None), Ok(Fly));
        assert_eq!(src(None, Some("false"), Some("diag"), None), Ok(CloudRun));
        // An explicit CLIENT_IP_SOURCE wins over everything.
        assert_eq!(src(Some("peer"), Some("true"), Some("diag"), Some("app")), Ok(Peer));
        assert_eq!(src(Some("cloud_run"), Some("true"), None, None), Ok(CloudRun));
        assert_eq!(src(Some("Cloud-Run"), None, None, None), Ok(CloudRun));
        assert_eq!(src(Some("FLY"), None, Some("diag"), None), Ok(Fly));
        assert!(src(Some("nginx"), None, None, None).is_err());
        assert!(src(None, Some("maybe"), None, None).is_err());
    }

    #[test]
    fn client_ip_source_from_the_environment() {
        let mut m = full();
        m.insert("K_SERVICE", "cliplite-diag".into());
        assert_eq!(load(&m).unwrap().client_ip_source, ClientIpSource::CloudRun);
        m.insert("CLIENT_IP_SOURCE", "peer".into());
        assert_eq!(load(&m).unwrap().client_ip_source, ClientIpSource::Peer);
        m.insert("CLIENT_IP_SOURCE", "bogus".into());
        assert!(load(&m).unwrap_err().to_string().contains("CLIENT_IP_SOURCE"));
        let mut m = full();
        m.insert("TRUST_FLY_CLIENT_IP", "true".into());
        assert_eq!(load(&m).unwrap().client_ip_source, ClientIpSource::Fly);
        m.insert("TRUST_FLY_CLIENT_IP", "yes please".into());
        assert!(load(&m).unwrap_err().to_string().contains("TRUST_FLY_CLIENT_IP"));
        let mut m = full();
        m.insert("FLY_APP_NAME", "cliplite-diag".into());
        assert_eq!(load(&m).unwrap().client_ip_source, ClientIpSource::Fly);
    }

    #[test]
    fn global_ceiling_is_configurable_and_at_least_one() {
        let mut m = full();
        m.insert("GLOBAL_CREATES_PER_HOUR", "75".into());
        assert_eq!(load(&m).unwrap().global_creates_per_hour, 75);
        m.insert("GLOBAL_CREATES_PER_HOUR", "".into());
        assert_eq!(load(&m).unwrap().global_creates_per_hour, 30);
        for bad in ["0", "-3", "many", "1.5"] {
            m.insert("GLOBAL_CREATES_PER_HOUR", bad.into());
            assert!(load(&m).unwrap_err().to_string().contains("GLOBAL_CREATES_PER_HOUR"), "{bad}");
        }
    }

    #[test]
    fn reaper_mode_and_token() {
        let mut m = full();
        let tok = "t".repeat(32);
        m.insert("REAPER_MODE", "external".into());
        m.insert("REAPER_TOKEN", format!("  {tok} "));
        let c = load(&m).unwrap();
        assert_eq!(c.reaper_mode, ReaperMode::External);
        assert_eq!(c.reaper_token.as_deref(), Some(tok.as_str()));
        m.insert("REAPER_MODE", "Internal".into());
        m.insert("REAPER_TOKEN", "".into());
        let c = load(&m).unwrap();
        assert_eq!((c.reaper_mode, c.reaper_token), (ReaperMode::Internal, None));
        m.insert("REAPER_MODE", "cron".into());
        assert!(load(&m).unwrap_err().to_string().contains("REAPER_MODE"));
    }

    #[test]
    fn external_reaper_needs_a_long_token() {
        let mut m = full();
        m.insert("REAPER_MODE", "external".into());
        let e = load(&m).unwrap_err().to_string();
        assert!(e.contains("REAPER_TOKEN"), "missing: {e}");
        m.insert("REAPER_TOKEN", "t".repeat(31));
        let e = load(&m).unwrap_err().to_string();
        assert!(e.contains("REAPER_TOKEN") && e.contains("32"), "short: {e}");
        m.insert("REAPER_TOKEN", "t".repeat(32));
        assert!(load(&m).is_ok());
        // Internal mode does not need one (the endpoint does not exist).
        let mut m = full();
        m.insert("REAPER_MODE", "internal".into());
        assert!(load(&m).is_ok());
    }

    #[test]
    fn trusted_hops_default_to_one_and_must_be_positive() {
        let mut m = full();
        assert_eq!(load(&m).unwrap().client_ip_trusted_hops, 1);
        m.insert("CLIENT_IP_TRUSTED_HOPS", "2".into());
        assert_eq!(load(&m).unwrap().client_ip_trusted_hops, 2);
        for bad in ["0", "-1", "two", "1.5"] {
            m.insert("CLIENT_IP_TRUSTED_HOPS", bad.into());
            assert!(load(&m).unwrap_err().to_string().contains("CLIENT_IP_TRUSTED_HOPS"), "{bad}");
        }
    }

    #[test]
    fn per_ip_creates_are_configurable_and_the_global_ceiling_must_cover_five_ips() {
        let mut m = full();
        let c = load(&m).unwrap();
        assert_eq!((c.per_ip_creates_per_hour, c.global_creates_per_hour), (6, 30));
        m.insert("PER_IP_CREATES_PER_HOUR", "2".into());
        assert_eq!(load(&m).unwrap().per_ip_creates_per_hour, 2);
        for bad in ["0", "x", "-2"] {
            m.insert("PER_IP_CREATES_PER_HOUR", bad.into());
            assert!(load(&m).unwrap_err().to_string().contains("PER_IP_CREATES_PER_HOUR"), "{bad}");
        }
        // global >= 5 * per-IP, so one client can never take the whole ceiling.
        m.insert("PER_IP_CREATES_PER_HOUR", "7".into());
        let e = load(&m).unwrap_err().to_string();
        assert!(e.contains("GLOBAL_CREATES_PER_HOUR") && e.contains("PER_IP_CREATES_PER_HOUR"), "{e}");
        m.insert("GLOBAL_CREATES_PER_HOUR", "35".into());
        assert!(load(&m).is_ok());
    }

    #[test]
    fn warns_when_cloud_run_is_not_using_the_cloud_run_source() {
        use ClientIpSource::*;
        assert!(source_warning(Some("svc"), Peer).is_some());
        assert!(source_warning(Some("svc"), Fly).is_some());
        assert!(source_warning(Some("svc"), CloudRun).is_none());
        assert!(source_warning(None, Peer).is_none());
        assert!(source_warning(Some(" "), Peer).is_none());
    }

    #[test]
    fn storage_accepts_s3_names_and_r2_aliases() {
        let mut m = full(); // R2_* only
        let c = load(&m).unwrap();
        assert_eq!(c.s3_bucket, "cliplite-diagnostics");
        assert_eq!(c.s3_access_key_id, "AKIDSECRETISH");
        // S3_* wins when both are set.
        m.insert("S3_BUCKET", "other".into());
        assert_eq!(load(&m).unwrap().s3_bucket, "other");
        // S3_* alone is enough.
        for (r2, s3) in [
            ("R2_ENDPOINT", "S3_ENDPOINT"),
            ("R2_BUCKET", "S3_BUCKET"),
            ("R2_ACCESS_KEY_ID", "S3_ACCESS_KEY_ID"),
            ("R2_SECRET_ACCESS_KEY", "S3_SECRET_ACCESS_KEY"),
        ] {
            let v = m.remove(r2).unwrap_or_else(|| "x".into());
            m.insert(s3, if s3 == "S3_ENDPOINT" { "https://storage.googleapis.com".into() } else { v });
        }
        let c = load(&m).unwrap();
        assert_eq!(c.s3_endpoint.as_str(), "https://storage.googleapis.com/");
        // Missing both names: the message names both.
        m.remove("S3_BUCKET");
        let e = load(&m).unwrap_err().to_string();
        assert!(e.contains("S3_BUCKET") && e.contains("R2_BUCKET"), "{e}");
    }

    #[test]
    fn lists_every_missing_variable() {
        let mut m = full();
        m.remove("DATABASE_URL");
        m.remove("GITHUB_CLIENT_SECRET");
        m.insert("R2_BUCKET", "  ".into());
        let e = load(&m).unwrap_err().to_string();
        for k in ["DATABASE_URL", "GITHUB_CLIENT_SECRET", "R2_BUCKET"] {
            assert!(e.contains(k), "{e}");
        }
        assert!(!e.contains("SESSION_KEY"), "{e}");
    }

    #[test]
    fn rejects_invalid_values() {
        let mut m = full();
        m.insert("R2_ENDPOINT", "not a url".into());
        m.insert("SESSION_KEY", "short".into());
        m.insert("DASHBOARD_GITHUB_USER_IDS", "123,octocat".into());
        m.insert("PORT", "http".into());
        let e = load(&m).unwrap_err().to_string();
        for k in ["R2_ENDPOINT", "SESSION_KEY", "DASHBOARD_GITHUB_USER_IDS", "PORT"] {
            assert!(e.contains(k), "{e}");
        }
    }

    #[test]
    fn empty_allowlist_is_allowed_and_means_nobody() {
        let mut m = full();
        m.remove("DASHBOARD_GITHUB_USER_IDS");
        assert!(load(&m).unwrap().dashboard_github_user_ids.is_empty());
        m.insert("DASHBOARD_GITHUB_USER_IDS", "".into());
        assert!(load(&m).unwrap().dashboard_github_user_ids.is_empty());
    }

    #[test]
    fn debug_never_prints_secrets() {
        let mut m = full();
        m.insert("REAPER_TOKEN", "reap-secret-token".into());
        m.insert("AGENT_EVIDENCE_TOKEN", "evid-secret-token-0123456789-abcdefgh".into());
        m.insert("AGENT_LEDGER_TOKEN", "ledg-secret-token-0123456789-abcdefgh".into());
        m.insert("FUELIX_API_KEY", "fuelix-secret-key-0123456789".into());
        let s = format!("{:?}", load(&m).unwrap());
        for secret in [
            "dbpass",
            "AKIDSECRETISH",
            "r2-secret-value",
            "kkkkkkkk",
            "gh-secret-value",
            "reap-secret-token",
            "evid-secret",
            "ledg-secret",
            "fuelix-secret",
        ] {
            assert!(!s.contains(secret), "{s}");
        }
    }
}
