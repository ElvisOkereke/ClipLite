//! Configuration from the environment. Every variable is required except
//! `DASHBOARD_GITHUB_USER_IDS` (empty or unset means nobody may use the dashboard),
//! `DASHBOARD_DIR` (the built dashboard, default `dashboard/dist`), `PORT` (default 8080)
//! and `TRUST_FLY_CLIENT_IP`. Startup fails with a list of every
//! missing or invalid variable.
//!
//! `TRUST_FLY_CLIENT_IP` decides whether the per-IP rate limit keys on the
//! `Fly-Client-IP` header from any peer. Unset, it defaults to true on Fly (`FLY_APP_NAME`
//! is set) and false elsewhere; an explicit `true`/`false` always wins. Without it the
//! header is trusted only from Fly's private network (`fdaa::/16`). The server listens
//! dual-stack on `[::]:PORT`, so IPv4 peers appear as IPv4 addresses too.

use std::fmt;

pub const REQUIRED: &[&str] = &[
    "DATABASE_URL",
    "R2_ENDPOINT",
    "R2_BUCKET",
    "R2_ACCESS_KEY_ID",
    "R2_SECRET_ACCESS_KEY",
    "PUBLIC_BASE_URL",
    "SESSION_KEY",
    "GITHUB_CLIENT_ID",
    "GITHUB_CLIENT_SECRET",
];

pub const DEFAULT_DASHBOARD_DIR: &str = "dashboard/dist";

/// Shortest accepted `SESSION_KEY` (bytes).
pub const MIN_SESSION_KEY_LEN: usize = 32;

#[derive(Clone)]
pub struct Config {
    pub database_url: String,
    pub r2_endpoint: url::Url,
    pub r2_bucket: String,
    pub r2_access_key_id: String,
    pub r2_secret_access_key: String,
    pub public_base_url: url::Url,
    pub session_key: String,
    pub github_client_id: String,
    pub github_client_secret: String,
    /// Numeric GitHub user ids allowed into the dashboard; empty = everyone rejected.
    pub dashboard_github_user_ids: Vec<u64>,
    /// The built dashboard (`DASHBOARD_DIR`, default `dashboard/dist`).
    pub dashboard_dir: String,
    pub port: u16,
    /// Trust `Fly-Client-IP` from any peer (see [`trust_fly_client_ip`]).
    pub trust_fly_client_ip: bool,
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
        let mut req = |k: &str| match get(k).map(|v| v.trim().to_string()) {
            Some(v) if !v.is_empty() => v,
            _ => {
                problems.push(format!("{k} is required but not set"));
                String::new()
            }
        };
        let database_url = req("DATABASE_URL");
        let r2_endpoint = req("R2_ENDPOINT");
        let r2_bucket = req("R2_BUCKET");
        let r2_access_key_id = req("R2_ACCESS_KEY_ID");
        let r2_secret_access_key = req("R2_SECRET_ACCESS_KEY");
        let public_base_url = req("PUBLIC_BASE_URL");
        let session_key = req("SESSION_KEY");
        let github_client_id = req("GITHUB_CLIENT_ID");
        let github_client_secret = req("GITHUB_CLIENT_SECRET");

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
        let r2_endpoint = url("R2_ENDPOINT", &r2_endpoint);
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
        let dashboard_dir = get("DASHBOARD_DIR")
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| DEFAULT_DASHBOARD_DIR.to_string());
        let port = match get("PORT").map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
            None => 8080,
            Some(v) => v.parse().unwrap_or_else(|_| {
                problems.push("PORT must be a port number".into());
                0
            }),
        };
        let trust_fly_client_ip =
            trust_fly_client_ip(get("TRUST_FLY_CLIENT_IP").as_deref(), get("FLY_APP_NAME").as_deref()).unwrap_or_else(
                |e| {
                    problems.push(e);
                    false
                },
            );
        if !problems.is_empty() {
            return Err(ConfigError(problems));
        }
        Ok(Config {
            database_url,
            r2_endpoint,
            r2_bucket,
            r2_access_key_id,
            r2_secret_access_key,
            public_base_url,
            session_key,
            github_client_id,
            github_client_secret,
            dashboard_github_user_ids,
            dashboard_dir,
            port,
            trust_fly_client_ip,
        })
    }
}

/// Whether to trust `Fly-Client-IP` from any peer. An explicit `TRUST_FLY_CLIENT_IP`
/// (`true`/`false`/`1`/`0`) always wins; otherwise it is on when running on Fly
/// (`FLY_APP_NAME` is set by Fly), where only Fly's proxy can reach the app and it
/// overwrites the header, and off elsewhere.
pub fn trust_fly_client_ip(explicit: Option<&str>, fly_app_name: Option<&str>) -> Result<bool, String> {
    match explicit.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("true") | Some("1") => Ok(true),
        Some("false") | Some("0") => Ok(false),
        None | Some("") => Ok(fly_app_name.is_some_and(|n| !n.trim().is_empty())),
        Some(_) => Err("TRUST_FLY_CLIENT_IP must be true or false".into()),
    }
}

/// Never prints secrets.
impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("database_url", &"<redacted>")
            .field("r2_endpoint", &self.r2_endpoint.as_str())
            .field("r2_bucket", &self.r2_bucket)
            .field("r2_access_key_id", &"<redacted>")
            .field("r2_secret_access_key", &"<redacted>")
            .field("public_base_url", &self.public_base_url.as_str())
            .field("session_key", &"<redacted>")
            .field("github_client_id", &self.github_client_id)
            .field("github_client_secret", &"<redacted>")
            .field("dashboard_github_user_ids", &self.dashboard_github_user_ids)
            .field("dashboard_dir", &self.dashboard_dir)
            .field("port", &self.port)
            .field("trust_fly_client_ip", &self.trust_fly_client_ip)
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
    fn loads_a_full_environment() {
        let c = load(&full()).unwrap();
        assert_eq!(c.r2_bucket, "cliplite-diagnostics");
        assert_eq!(c.dashboard_github_user_ids, vec![123, 456]);
        assert_eq!(c.port, 8080);
        assert_eq!(c.dashboard_dir, "dashboard/dist");
        assert!(!c.trust_fly_client_ip, "off by default");
    }

    #[test]
    fn trust_default_depends_on_running_on_fly() {
        assert_eq!(trust_fly_client_ip(None, None), Ok(false));
        assert_eq!(trust_fly_client_ip(None, Some("")), Ok(false));
        assert_eq!(trust_fly_client_ip(None, Some("cliplite-diag")), Ok(true));
        assert_eq!(trust_fly_client_ip(Some(""), Some("cliplite-diag")), Ok(true));
        // An explicit value always wins.
        assert_eq!(trust_fly_client_ip(Some("false"), Some("cliplite-diag")), Ok(false));
        assert_eq!(trust_fly_client_ip(Some("0"), Some("cliplite-diag")), Ok(false));
        assert_eq!(trust_fly_client_ip(Some("TRUE"), None), Ok(true));
        assert!(trust_fly_client_ip(Some("maybe"), Some("x")).is_err());
    }

    #[test]
    fn on_fly_the_header_is_trusted_by_default() {
        let mut m = full();
        m.insert("FLY_APP_NAME", "cliplite-diag".into());
        assert!(load(&m).unwrap().trust_fly_client_ip);
        m.insert("TRUST_FLY_CLIENT_IP", "false".into());
        assert!(!load(&m).unwrap().trust_fly_client_ip);
    }

    #[test]
    fn trust_fly_client_ip_flag() {
        let mut m = full();
        m.insert("TRUST_FLY_CLIENT_IP", "true".into());
        assert!(load(&m).unwrap().trust_fly_client_ip);
        m.insert("TRUST_FLY_CLIENT_IP", "false".into());
        assert!(!load(&m).unwrap().trust_fly_client_ip);
        m.insert("TRUST_FLY_CLIENT_IP", "yes please".into());
        assert!(load(&m).unwrap_err().to_string().contains("TRUST_FLY_CLIENT_IP"));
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
        let s = format!("{:?}", load(&full()).unwrap());
        for secret in ["dbpass", "AKIDSECRETISH", "r2-secret-value", "kkkkkkkk", "gh-secret-value"] {
            assert!(!s.contains(secret), "{s}");
        }
    }
}
