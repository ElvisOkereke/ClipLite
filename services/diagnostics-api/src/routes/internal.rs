//! `POST /internal/reap`: one reaper pass on demand, for `REAPER_MODE=external` (Cloud
//! Scheduler calls it, because an instance that scales to zero cannot run an hourly loop).

use axum::extract::State;
use axum::http::HeaderMap;
use axum::Json;
use chrono::Utc;

use crate::auth::{bearer_secret, constant_time_eq, secret_hash, ClientIp};
use crate::config::ReaperMode;
use crate::error::{AppError, AppResult};
use crate::reaper::{reap_once, ReapStats};
use crate::AppState;

/// 404 unless the mode is `external` and `REAPER_TOKEN` is set (the route then does not
/// exist as far as a caller can tell); 429 per client IP; 401 for a wrong token. Any
/// outcome but 200 does no work. The per-install limiter does not apply.
pub async fn reap(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
) -> AppResult<Json<ReapStats>> {
    let token = match (&state.reaper_mode, &state.reaper_token) {
        (ReaperMode::External, Some(t)) => t,
        _ => return Err(AppError::not_found("endpoint")),
    };
    state.limiter.per_ip.check(&ip).map_err(AppError::rate_limited)?;
    // Compare digests: constant time, and independent of the token's length.
    let ok = bearer_secret(&headers).is_some_and(|s| constant_time_eq(&secret_hash(s), &secret_hash(token)));
    if !ok {
        return Err(AppError::new(axum::http::StatusCode::UNAUTHORIZED, "unauthorized", "missing or invalid token"));
    }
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
