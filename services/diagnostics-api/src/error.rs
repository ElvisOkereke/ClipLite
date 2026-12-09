//! [`AppError`]: every non-2xx response, rendered as a `cliplite_diag::ApiError` body.

use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use cliplite_diag::ApiError;

#[derive(Debug)]
pub struct AppError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    pub retry_after_s: Option<u32>,
}

impl AppError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        AppError { status, code, message: message.into(), retry_after_s: None }
    }
    pub fn bad_request(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, message)
    }
    pub fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "unauthorized", "missing or invalid install secret")
    }
    pub fn not_found(what: &str) -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", format!("unknown {what}"))
    }
    pub fn gone() -> Self {
        Self::new(StatusCode::GONE, "gone", "install deleted")
    }
    pub fn too_large(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::PAYLOAD_TOO_LARGE, code, message)
    }
    pub fn rate_limited(retry_after_s: u32) -> Self {
        AppError {
            status: StatusCode::TOO_MANY_REQUESTS,
            code: "rate_limited",
            message: "too many requests".into(),
            retry_after_s: Some(retry_after_s),
        }
    }
    /// 429 `busy`: the server is occupied with this install or other reports.
    pub fn busy() -> Self {
        AppError {
            status: StatusCode::TOO_MANY_REQUESTS,
            code: "busy",
            message: "busy, try again later".into(),
            retry_after_s: Some(30),
        }
    }
    /// A 500 that logs the cause (which must not contain secrets or presigned URLs)
    /// and tells the client nothing about internals.
    pub fn internal(context: &str, err: impl std::fmt::Display) -> Self {
        tracing::error!("{context}: {err}");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", "internal error")
    }
}

/// Postgres `lock_not_available` (a `lock_timeout` expired).
const LOCK_NOT_AVAILABLE: &str = "55P03";

impl From<sqlx::Error> for AppError {
    fn from(e: sqlx::Error) -> Self {
        if let sqlx::Error::Database(d) = &e {
            if d.code().as_deref() == Some(LOCK_NOT_AVAILABLE) {
                return AppError::busy();
            }
        }
        AppError::internal("database", e)
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let body = ApiError { code: self.code.to_string(), message: self.message, retry_after_s: self.retry_after_s };
        let mut resp = (self.status, Json(body)).into_response();
        if let Some(s) = self.retry_after_s {
            resp.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(s));
        }
        resp
    }
}

pub type AppResult<T> = Result<T, AppError>;
