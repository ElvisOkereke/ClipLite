//! The built dashboard (`dashboard/dist`) and the privacy notice.
//!
//! - Public: `/login` (the app shell, which renders the login page), `/assets/*` (hashed
//!   JS/CSS/fonts, no data), `/favicon.svg` and `/privacy`.
//! - Every other page route (`/`, `/groups/{id}`, `/reports/{id}`) needs a session and
//!   redirects to `/login` without one.

use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::dashboard::Session;
use crate::AppState;

/// `docs/privacy.md`, shown at `/privacy` and linked from the login page.
pub const PRIVACY_NOTICE: &str = include_str!("../../../../docs/privacy.md");

/// Signed-in page: the app shell, or a redirect to `/login`.
pub async fn page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if Session::from_headers(&headers, &state.dashboard).is_none() {
        let mut r = StatusCode::FOUND.into_response();
        r.headers_mut().insert(header::LOCATION, HeaderValue::from_static("/login"));
        r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return r;
    }
    index(&state).await
}

/// `GET /login`
pub async fn login_page(State(state): State<AppState>) -> Response {
    index(&state).await
}

async fn index(state: &AppState) -> Response {
    let unavailable = || (StatusCode::SERVICE_UNAVAILABLE, "dashboard not built").into_response();
    let Some(dir) = &state.dashboard.static_dir else {
        return unavailable();
    };
    match tokio::fs::read(dir.join("index.html")).await {
        Ok(html) => {
            let mut r = html.into_response();
            let h = r.headers_mut();
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            r
        }
        Err(e) => {
            tracing::error!("dashboard index.html unreadable: {e}");
            unavailable()
        }
    }
}

/// `GET /privacy`
pub async fn privacy() -> Response {
    let mut r = PRIVACY_NOTICE.into_response();
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    r
}
