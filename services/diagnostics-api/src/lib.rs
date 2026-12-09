//! ClipLite diagnostics ingestion API.
//!
//! Wire contract: `cliplite_diag::api` (shared with the desktop client).
//! Privacy rules enforced here:
//! - The fingerprint is always computed server-side from `manifest.fingerprint_inputs`.
//! - Stored manifests go through `redact_leaks_json`; every bundle is re-scanned on
//!   `complete` and only a scanned copy is ever kept (see [`bundle`]).
//! - The bearer secret, its hash and presigned URLs are never logged.

pub mod auth;
pub mod bundle;
pub mod config;
pub mod db;
pub mod error;
pub mod grouping;
pub mod ratelimit;
pub mod reaper;
pub mod routes;
pub mod storage;

use std::sync::Arc;

use axum::Router;
use sqlx::PgPool;
use tokio::sync::Semaphore;

pub use ratelimit::RateLimiter;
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
/// How long a complete waits for a scan slot before answering 429.
pub const SCAN_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub storage: Arc<dyn Storage>,
    pub limiter: Arc<RateLimiter>,
    /// Trust `Fly-Client-IP` from any peer (`TRUST_FLY_CLIENT_IP`); otherwise only from
    /// Fly's private network.
    pub trust_fly_client_ip: bool,
    /// Bounds concurrent bundle downloads and scans in `complete`.
    pub scan_permits: Arc<Semaphore>,
    pub scan_wait: std::time::Duration,
}

impl AppState {
    pub fn new(db: PgPool, storage: Arc<dyn Storage>) -> Self {
        AppState {
            db,
            storage,
            limiter: Arc::new(RateLimiter::new(PER_INSTALL_PER_HOUR, PER_IP_PER_HOUR)),
            trust_fly_client_ip: false,
            scan_permits: Arc::new(Semaphore::new(SCAN_PERMITS)),
            scan_wait: SCAN_WAIT,
        }
    }
}

/// The full HTTP app (ingest routes plus `/healthz`).
pub fn router(state: AppState) -> Router {
    routes::router(state)
}
