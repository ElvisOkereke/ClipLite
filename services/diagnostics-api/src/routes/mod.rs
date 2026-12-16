//! HTTP routes: the ingest API (`/v1/*`), and the owner-only dashboard (`/auth/*`,
//! `/api/*`, pages and static files).

pub mod agent;
pub mod auth;
pub mod dashboard_api;
pub mod ingest;
pub mod internal;
pub mod static_files;

use std::time::Duration;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, post};
use axum::Router;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;

use crate::config::ReaperMode;
use crate::dashboard::{check_csrf, Session};
use crate::error::AppError;
use crate::llm_proxy;
use crate::AppState;

/// Whole-request timeout; `complete` downloads and scans a bundle, so it gets longer
/// (as does the dashboard log viewer, which downloads and unzips one).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
pub const COMPLETE_TIMEOUT: Duration = Duration::from_secs(60);

/// Content-Security-Policy for dashboard responses: same-origin everything, no framing.
pub const DASHBOARD_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
     img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; \
     frame-ancestors 'none'; form-action 'self'";

/// `Strict-Transport-Security` when `PUBLIC_BASE_URL` is https.
pub const HSTS: &str = "max-age=31536000";

fn timeout(d: Duration) -> TimeoutLayer {
    TimeoutLayer::with_status_code(StatusCode::SERVICE_UNAVAILABLE, d)
}

pub fn router(state: AppState) -> Router {
    let complete = Router::new()
        .route("/v1/reports/{id}/complete", post(ingest::complete_report))
        .layer(timeout(COMPLETE_TIMEOUT));
    let rest = Router::new()
        .route("/healthz", get(healthz))
        // Alias: Cloud Run's front end reserves paths ending in `z`, so external checks use this.
        .route("/health", get(healthz))
        .route(cliplite_diag::PATH_REPORTS, post(ingest::create_report))
        .route(cliplite_diag::PATH_SEEN_AGAIN, post(ingest::seen_again))
        .route("/v1/installs/{id}", delete(ingest::delete_install))
        .layer(timeout(REQUEST_TIMEOUT));
    // The agent routes are always registered: the dashboard's `/api` fallback would answer
    // 401 for them otherwise. A handler answers 404 while its token is unset, and every
    // other `/api/agent/*` path is 404.
    let agent = Router::new()
        .route("/api/agent/budget", get(agent::budget))
        .route("/api/agent/runs", post(agent::start_run))
        .route("/api/agent/runs/{id}/finish", post(agent::finish_run))
        .route("/api/agent/runs/{id}/session", post(agent::open_session))
        .route("/api/agent/runs/{id}/evidence", get(agent::run_evidence))
        .route("/api/agent/runs/{id}/evidence-snapshot", get(agent::evidence_snapshot))
        .route("/api/agent/{*rest}", any(agent::not_found))
        .layer(timeout(COMPLETE_TIMEOUT));
    // The model proxy: exactly two POST paths, 404 for anything else under it. Responses
    // stream; the timeout covers the wait for the gateway's headers.
    let llm = Router::new()
        .route("/api/agent/llm/v1/messages", post(llm_proxy::messages).fallback(llm_proxy::not_found))
        .route("/api/agent/llm/v1/messages/count_tokens", post(llm_proxy::count_tokens).fallback(llm_proxy::not_found))
        .route("/api/agent/llm", any(llm_proxy::not_found))
        .route("/api/agent/llm/", any(llm_proxy::not_found))
        .route("/api/agent/llm/{*rest}", any(llm_proxy::not_found))
        .layer(timeout(llm_proxy::LLM_TIMEOUT));
    let mut app = complete.merge(rest).merge(agent).merge(llm).merge(dashboard(&state));
    // Only with `REAPER_MODE=external` and a token: otherwise the path does not exist
    // (404 for every method). One pass lists and deletes objects, so it gets the longer timeout.
    if state.reaper_mode == ReaperMode::External && state.reaper_token.is_some() {
        app = app.merge(Router::new().route("/internal/reap", post(internal::reap)).layer(timeout(COMPLETE_TIMEOUT)));
    }
    // Triage needs the same token plus a GitHub token (the tracker).
    if state.reaper_mode == ReaperMode::External && state.reaper_token.is_some() && state.issues.is_some() {
        app =
            app.merge(Router::new().route("/internal/triage", post(internal::triage)).layer(timeout(COMPLETE_TIMEOUT)));
    }
    // Served over HTTPS (the platform terminates TLS): browsers must never fall back to HTTP.
    if state.dashboard.public_base_url.scheme() == "https" {
        app = app.layer(SetResponseHeaderLayer::overriding(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static(HSTS),
        ));
    }
    app
        // Method and path only: no query (OAuth codes), headers (bearer, cookies) or bodies.
        .layer(TraceLayer::new_for_http().make_span_with(
            |req: &Request<Body>| tracing::info_span!("http", method = %req.method(), path = %req.uri().path()),
        ))
        .with_state(state)
}

/// Dashboard auth, API, pages and static files.
fn dashboard(state: &AppState) -> Router<AppState> {
    let logs =
        Router::new().route("/reports/{id}/logs", get(dashboard_api::report_logs)).layer(timeout(COMPLETE_TIMEOUT));
    let api = Router::new()
        .route("/me", get(auth::me))
        .route("/groups", get(dashboard_api::list_groups))
        .route("/agent-runs", get(dashboard_api::agent_runs))
        .route("/groups/{id}", get(dashboard_api::get_group).patch(dashboard_api::patch_group))
        .route("/reports/{id}", get(dashboard_api::get_report))
        .route("/reports/{id}/download", get(dashboard_api::download_report))
        .layer(timeout(REQUEST_TIMEOUT))
        .merge(logs)
        .fallback(api_fallback)
        .layer(middleware::from_fn_with_state(state.clone(), api_guard));

    let mut r = Router::new()
        .route("/auth/login", get(auth::login))
        .route("/auth/callback", get(auth::callback))
        .route("/auth/logout", post(auth::logout))
        .route("/login", get(static_files::login_page))
        .route("/privacy", get(static_files::privacy))
        .route("/", get(static_files::page))
        .route("/groups/{id}", get(static_files::page))
        .route("/reports/{id}", get(static_files::page))
        .route("/agent", get(static_files::page))
        .nest("/api", api);
    if let Some(dir) = &state.dashboard.static_dir {
        r = r
            .nest_service("/assets", ServeDir::new(dir.join("assets")))
            .route_service("/favicon.svg", ServeFile::new(dir.join("favicon.svg")));
    }
    let header = |name: &'static str, value: &'static str| {
        SetResponseHeaderLayer::if_not_present(header::HeaderName::from_static(name), HeaderValue::from_static(value))
    };
    r.layer(timeout(COMPLETE_TIMEOUT))
        .layer(header("content-security-policy", DASHBOARD_CSP))
        .layer(header("x-content-type-options", "nosniff"))
        .layer(header("x-frame-options", "DENY"))
        .layer(header("referrer-policy", "no-referrer"))
}

/// Every `/api/*` request: CSRF check for state-changing methods, and `no-store`.
async fn api_guard(State(state): State<AppState>, req: Request, next: Next) -> Response {
    if let Err(e) = check_csrf(req.method(), req.headers(), &state.dashboard) {
        return e.into_response();
    }
    let mut resp = next.run(req).await;
    resp.headers_mut().entry(header::CACHE_CONTROL).or_insert(HeaderValue::from_static("no-store"));
    resp
}

/// Unknown `/api/*` paths: 401 without a session, 404 with one.
async fn api_fallback(_s: Session) -> AppError {
    AppError::not_found("endpoint")
}

async fn healthz() -> &'static str {
    "ok"
}
