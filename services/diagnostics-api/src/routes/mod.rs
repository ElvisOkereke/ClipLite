//! HTTP routes.

pub mod ingest;

use axum::routing::{delete, get, post};
use axum::Router;
use std::time::Duration;

use axum::http::StatusCode;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;

use crate::AppState;

/// Whole-request timeout; `complete` downloads and scans a bundle, so it gets longer.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
pub const COMPLETE_TIMEOUT: Duration = Duration::from_secs(60);

pub fn router(state: AppState) -> Router {
    let timeout = |d| TimeoutLayer::with_status_code(StatusCode::SERVICE_UNAVAILABLE, d);
    let complete = Router::new()
        .route("/v1/reports/{id}/complete", post(ingest::complete_report))
        .layer(timeout(COMPLETE_TIMEOUT));
    let rest = Router::new()
        .route("/healthz", get(healthz))
        .route(cliplite_diag::PATH_REPORTS, post(ingest::create_report))
        .route(cliplite_diag::PATH_SEEN_AGAIN, post(ingest::seen_again))
        .route("/v1/installs/{id}", delete(ingest::delete_install))
        .layer(timeout(REQUEST_TIMEOUT));
    complete
        .merge(rest)
        // Logs method, path and status only: no headers (the bearer), no bodies.
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn healthz() -> &'static str {
    "ok"
}
