//! `POST /internal/reap`: one reaper pass on demand, for `REAPER_MODE=external` (Cloud
//! Scheduler calls it, because an instance that scales to zero cannot run an hourly loop).
//! The route is only registered with `REAPER_MODE=external` and a `REAPER_TOKEN`.

use std::sync::atomic::{AtomicBool, Ordering};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use chrono::Utc;

use crate::auth::{bearer_secret, constant_time_eq, secret_hash, ClientIp};
use crate::config::ReaperMode;
use crate::error::{AppError, AppResult};
use crate::reaper::{reap_once, ReapStats};
use crate::AppState;

/// Holds the "a pass is running" flag; releases it when dropped (also on cancellation).
struct RunGuard<'a>(&'a AtomicBool);

impl<'a> RunGuard<'a> {
    fn acquire(flag: &'a AtomicBool) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).ok().map(|_| RunGuard(flag))
    }
}

impl Drop for RunGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// 404 unless the mode is `external` and `REAPER_TOKEN` is set; 429 per client IP (its own
/// limiter); 401 for a wrong token; 409 while another pass is running. Any outcome but
/// 200 does no work.
pub async fn reap(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
) -> AppResult<Json<ReapStats>> {
    let token = match (&state.reaper_mode, &state.reaper_token) {
        (ReaperMode::External, Some(t)) => t,
        _ => return Err(AppError::not_found("endpoint")),
    };
    state.limiter.per_ip_reap.check(&ip).map_err(AppError::rate_limited)?;
    // Compare digests: constant time, and independent of the token's length.
    let ok = bearer_secret(&headers).is_some_and(|s| constant_time_eq(&secret_hash(s), &secret_hash(token)));
    if !ok {
        return Err(AppError::new(StatusCode::UNAUTHORIZED, "unauthorized", "missing or invalid token"));
    }
    let Some(_running) = RunGuard::acquire(&state.reap_running) else {
        return Err(AppError::new(StatusCode::CONFLICT, "busy", "a reaper pass is already running"));
    };
    let stats = reap_once(&state, Utc::now()).await.map_err(|e| AppError::internal("reaper", format!("{e:#}")))?;
    tracing::info!(
        pending = stats.pending_reports,
        expired = stats.expired_reports,
        orphans = stats.orphan_objects,
        groups = stats.empty_groups,
        "reaper run (external)"
    );
    Ok(Json(stats))
}
