//! Dashboard sign-in: GitHub OAuth web flow (`/auth/login` → GitHub → `/auth/callback`),
//! `/auth/logout` and `/api/me`. See [`crate::dashboard`] for the cookie and CSRF rules.

use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;

use crate::dashboard::{
    check_csrf, clear_cookie, cookie, now_unix, random_bytes, set_cookie, Session, SESSION_COOKIE, SESSION_TTL,
    STATE_COOKIE, STATE_TTL,
};
use crate::error::AppError;
use crate::AppState;

const STATE_PATH: &str = "/auth/callback";

fn redirect(to: &str) -> Response {
    let mut r = StatusCode::FOUND.into_response();
    r.headers_mut().insert(header::LOCATION, HeaderValue::from_str(to).expect("static redirect target"));
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// `GET /auth/login`: a fresh `state` in a short-lived signed cookie, then GitHub.
pub async fn login(State(state): State<AppState>) -> Response {
    let dash = &state.dashboard;
    let oauth_state = hex::encode(random_bytes::<32>());
    let mut authorize = url::Url::parse("https://github.com/login/oauth/authorize").expect("static URL");
    authorize
        .query_pairs_mut()
        .append_pair("client_id", &dash.github_client_id)
        .append_pair("redirect_uri", &dash.redirect_uri())
        .append_pair("state", &oauth_state)
        .append_pair("allow_signup", "false");
    let mut r = redirect(authorize.as_str());
    let c = set_cookie(STATE_COOKIE, &dash.issue_state(&oauth_state, now_unix()), STATE_PATH, STATE_TTL);
    r.headers_mut().append(header::SET_COOKIE, c);
    r
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

/// `GET /auth/callback`: checks `state`, exchanges the code, checks the allowlist.
pub async fn callback(State(state): State<AppState>, Query(q): Query<CallbackQuery>, headers: HeaderMap) -> Response {
    let dash = &state.dashboard;
    let clear_state = clear_cookie(STATE_COOKIE, STATE_PATH);
    let with_cleared = |mut r: Response| {
        r.headers_mut().append(header::SET_COOKIE, clear_state.clone());
        r
    };
    if q.error.is_some() {
        return with_cleared(redirect("/login?error=denied"));
    }
    let now = now_unix();
    let state_ok = match (cookie(&headers, STATE_COOKIE), q.state.as_deref()) {
        (Some(c), Some(s)) => dash.verify_state(c, s, now),
        _ => false,
    };
    let Some(code) = q.code.filter(|c| state_ok && !c.is_empty() && c.len() <= 256) else {
        tracing::warn!("dashboard login: missing or mismatched OAuth state");
        let e = AppError::bad_request("invalid_state", "sign-in expired or was not started here; try again");
        return with_cleared(e.into_response());
    };
    // The code and token are never logged.
    let user = match dash.github.exchange_code(&code, &dash.redirect_uri()).await {
        Ok(token) => dash.github.user(&token).await,
        Err(e) => Err(e),
    };
    let user = match user {
        Ok(u) => u,
        Err(e) => {
            tracing::warn!("dashboard login: GitHub sign-in failed: {e:#}");
            return with_cleared(redirect("/login?error=github"));
        }
    };
    if !dash.is_allowed(user.id) {
        tracing::warn!(github_id = user.id, "dashboard login rejected: not on the allowlist");
        return with_cleared(redirect("/login?error=not_allowed"));
    }
    tracing::info!(github_id = user.id, "dashboard login");
    let mut r = with_cleared(redirect("/"));
    r.headers_mut()
        .append(header::SET_COOKIE, set_cookie(SESSION_COOKIE, &dash.issue_session(&user, now), "/", SESSION_TTL));
    r
}

/// `POST /auth/logout` (CSRF-checked): clears the session cookie.
pub async fn logout(State(state): State<AppState>, method: Method, headers: HeaderMap) -> Response {
    if let Err(e) = check_csrf(&method, &headers, &state.dashboard) {
        return e.into_response();
    }
    let mut r = StatusCode::NO_CONTENT.into_response();
    r.headers_mut().append(header::SET_COOKIE, clear_cookie(SESSION_COOKIE, "/"));
    r
}

/// `GET /api/me`
pub async fn me(session: Session) -> Json<serde_json::Value> {
    Json(json!({ "github_id": session.github_id, "login": session.login }))
}
