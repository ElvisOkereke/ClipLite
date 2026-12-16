//! ClipLite diagnostics ingestion API and owner-only triage dashboard.
//!
//! Wire contract: `cliplite_diag::api` (shared with the desktop client).
//! Privacy rules enforced here:
//! - The fingerprint is always computed server-side from `manifest.fingerprint_inputs`.
//! - Stored manifests go through `redact_leaks_json`; every bundle is re-scanned on
//!   `complete` and only a scanned copy is ever kept (see [`bundle`]).
//! - The bearer secret, its hash and presigned URLs are never logged.
//! - The model gateway key never leaves the server (see [`llm_proxy`]).

pub mod auth;
pub mod bundle;
pub mod config;
pub mod dashboard;
pub mod db;
pub mod error;
pub mod evidence;
pub mod github;
pub mod grouping;
pub mod llm_proxy;
pub mod logs;
pub mod oidc;
pub mod ratelimit;
pub mod reaper;
pub mod regress;
pub mod routes;
pub mod storage;
pub mod triage;

use std::sync::Arc;

use axum::Router;
use sqlx::PgPool;
use tokio::sync::Semaphore;

pub use ratelimit::{RateLimiter, PER_IP_CREATES_PER_HOUR, REAP_PER_IP_PER_HOUR, TRIAGE_PER_IP_PER_HOUR};
pub use storage::Storage;

/// Largest accepted `manifest` (serialized JSON).
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
/// Largest accepted report bundle (matches the client's 5 MB limit).
pub const MAX_BUNDLE_BYTES: u64 = 5 * 1024 * 1024;
/// Presigned upload URL lifetime.
pub const UPLOAD_URL_EXPIRY: std::time::Duration = std::time::Duration::from_secs(600);
/// Pending reports (and unreferenced bucket objects) older than this are reaped.
pub const PENDING_TTL_HOURS: i64 = 24;
/// Rate limits (requests per hour).
pub const PER_INSTALL_PER_HOUR: u32 = 30;
pub const PER_IP_PER_HOUR: u32 = 120;

/// Bundle downloads and scans that may run at once.
pub const SCAN_PERMITS: usize = 3;
/// How long a complete waits for a scan slot before answering 429 (well inside the
/// client's 65 s complete timeout, with room for the scan itself).
pub const SCAN_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub storage: Arc<dyn Storage>,
    pub limiter: Arc<RateLimiter>,
    /// Where the per-IP limiter reads the client address from (`CLIENT_IP_SOURCE`).
    pub client_ip_source: config::ClientIpSource,
    /// With `CloudRun`: which `X-Forwarded-For` entry from the right is the client
    /// (`CLIENT_IP_TRUSTED_HOPS`, at least 1).
    pub client_ip_hops: usize,
    /// `REAPER_MODE`: with `External`, `POST /internal/reap` runs a pass.
    pub reaper_mode: config::ReaperMode,
    /// `REAPER_TOKEN`; the reap endpoint answers 404 while it is unset.
    pub reaper_token: Option<Arc<str>>,
    /// `AGENT_LEDGER_TOKEN`; the budget, run-ledger, session and run evidence routes answer
    /// 404 while it is unset.
    pub agent_ledger_token: Option<Arc<str>>,
    /// Verifies GitHub Actions OIDC tokens for `POST /api/agent/runs/{id}/session` (404 while
    /// `None`).
    pub oidc: Option<Arc<oidc::OidcVerifier>>,
    /// The model gateway (`FUELIX_API_KEY`); the `/api/agent/llm/*` routes answer 404 while
    /// it is `None`.
    pub llm: Option<Arc<llm_proxy::LlmProxy>>,
    /// In-flight model-call reservations of this instance.
    pub meter: Arc<llm_proxy::Meter>,
    /// Lowest `reports.consent_version` the evidence route returns.
    pub agent_min_consent_version: i32,
    /// `GITHUB_REPO` (`owner/name`): the repository whose issues groups are linked to.
    pub github_repo: String,
    /// The issue tracker `POST /internal/triage` uses (set when the GitHub App settings are);
    /// the route answers 404 while it is `None`.
    pub issues: Option<Arc<dyn github::IssueTracker>>,
    /// Installs and reports a group needs before triage opens an issue for it.
    pub triage_min_installs: i64,
    pub triage_min_reports: i64,
    /// The dashboard's base URL without a trailing slash, for links in issue bodies.
    pub dashboard_base: String,
    /// Set while a triage pass runs, so passes never overlap.
    pub triage_running: Arc<std::sync::atomic::AtomicBool>,
    /// Monthly agent spending cap (USD).
    pub agent_monthly_cap_usd: f64,
    /// Set while a reap pass runs, so passes never overlap.
    pub reap_running: Arc<std::sync::atomic::AtomicBool>,
    /// Bounds concurrent bundle downloads and scans in `complete`.
    pub scan_permits: Arc<Semaphore>,
    pub scan_wait: std::time::Duration,
    /// Owner-only dashboard (OAuth, sessions, static files); disabled by default.
    pub dashboard: Arc<dashboard::Dashboard>,
}

impl AppState {
    pub fn new(db: PgPool, storage: Arc<dyn Storage>) -> Self {
        AppState {
            db,
            storage,
            limiter: Arc::new(RateLimiter::new(PER_INSTALL_PER_HOUR, PER_IP_PER_HOUR)),
            client_ip_source: config::ClientIpSource::Peer,
            client_ip_hops: 1,
            reaper_mode: config::ReaperMode::Internal,
            reaper_token: None,
            agent_ledger_token: None,
            oidc: None,
            llm: None,
            meter: Arc::new(llm_proxy::Meter::default()),
            agent_min_consent_version: config::DEFAULT_AGENT_MIN_CONSENT_VERSION,
            github_repo: config::DEFAULT_GITHUB_REPO.to_string(),
            issues: None,
            triage_min_installs: config::DEFAULT_TRIAGE_MIN_INSTALLS,
            triage_min_reports: config::DEFAULT_TRIAGE_MIN_REPORTS,
            dashboard_base: String::new(),
            triage_running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            agent_monthly_cap_usd: config::DEFAULT_AGENT_MONTHLY_CAP_USD,
            reap_running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            scan_permits: Arc::new(Semaphore::new(SCAN_PERMITS)),
            scan_wait: SCAN_WAIT,
            dashboard: Arc::new(dashboard::Dashboard::disabled()),
        }
    }
}

/// A listener on `addr` (normally `[::]:PORT`) with `IPV6_V6ONLY` off: IPv6 peers (e.g. a
/// platform proxy on a private IPv6 network) and IPv4 peers (as IPv4-mapped addresses) both reach the app,
/// with their real address as the peer.
pub fn dual_stack_listener(addr: std::net::SocketAddr) -> std::io::Result<tokio::net::TcpListener> {
    use socket2::{Domain, Socket, Type};
    let socket = Socket::new(Domain::IPV6, Type::STREAM, None)?;
    socket.set_only_v6(false)?;
    socket.set_reuse_address(true)?;
    socket.bind(&addr.into())?;
    socket.listen(1024)?;
    socket.set_nonblocking(true)?;
    tokio::net::TcpListener::from_std(socket.into())
}

/// The full HTTP app: ingest routes, `/healthz`, dashboard auth, API and pages.
pub fn router(state: AppState) -> Router {
    routes::router(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn listener_accepts_ipv4_and_ipv6() {
        let l = dual_stack_listener("[::]:0".parse().unwrap()).unwrap();
        let port = l.local_addr().unwrap().port();
        for target in [format!("127.0.0.1:{port}"), format!("[::1]:{port}")] {
            let connect = tokio::net::TcpStream::connect(target.clone());
            let (c, a) = tokio::join!(connect, l.accept());
            c.unwrap();
            let peer = a.unwrap().1.ip();
            let key = ratelimit::ip_key(peer);
            assert!(key == "127.0.0.1" || key == "::/64", "{target}: peer {peer} keyed {key}");
        }
    }
}
