//! HTTP routes.

pub mod ingest;

use axum::routing::{delete, get, post};
use axum::Router;
use tower_http::trace::TraceLayer;

use crate::AppState;

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route(cliplite_diag::PATH_REPORTS, post(ingest::create_report))
        .route(cliplite_diag::PATH_SEEN_AGAIN, post(ingest::seen_again))
        .route("/v1/reports/{id}/complete", post(ingest::complete_report))
        .route("/v1/installs/{id}", delete(ingest::delete_install))
        // Logs method, path and status only: no headers (the bearer), no bodies.
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn healthz() -> &'static str {
    "ok"
}
