//! Wire contract between the desktop app and the diagnostics server.
//!
//! Paths: `POST /v1/reports`, `POST /v1/reports/{id}/complete`,
//! `POST /v1/reports/seen-again`, `DELETE /v1/installs/{install_id}`.
//!
//! # Authentication
//! Every request sends `Authorization: Bearer <install_secret>` ([`AUTH_HEADER`],
//! [`BEARER_PREFIX`], [`bearer`]), including create and complete. The server verifies the
//! bearer against the stored SHA-256 hash; the first create for an install registers
//! `install_secret_hash` (so the hash in the body must match the bearer).
//!
//! # Upload
//! The client PUTs the bundle to `upload_url` and must send every header in
//! `upload_headers` (for example a signed content-length) unchanged.
//!
//! # Errors
//! Non-2xx responses carry an [`ApiError`] JSON body:
//! - `400` invalid input or unsupported `schema_version`: drop the report, never retry.
//! - `401` bad or missing secret.
//! - `404` unknown report or install.
//! - `410` the install was deleted: the client rotates its install id and secret.
//! - `413` too large (manifest or bundle).
//! - `429` rate limited: honour `retry_after_s` (and the `Retry-After` header).
//!   Complete is limited per IP only (its create already paid the per-install limit), so
//!   a client may retry the complete of an uploaded report within its upload window.

use crate::schema::ReportManifest;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const PATH_REPORTS: &str = "/v1/reports";
pub const PATH_SEEN_AGAIN: &str = "/v1/reports/seen-again";
pub const AUTH_HEADER: &str = "Authorization";
pub const BEARER_PREFIX: &str = "Bearer ";

/// The `Authorization` header value for an install secret.
pub fn bearer(install_secret: &str) -> String {
    format!("{BEARER_PREFIX}{install_secret}")
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateReportRequest {
    pub manifest: ReportManifest,
    pub bundle_bytes: u64,
    /// Hex SHA-256 of the install secret; the first report registers it.
    pub install_secret_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateReportResponse {
    pub report_id: String,
    pub upload_url: String,
    pub expires_in_s: u32,
    /// Headers the client must send with the PUT to `upload_url`.
    #[serde(default)]
    pub upload_headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompleteRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeenAgainRequest {
    pub install_id: String,
    pub fingerprint: String,
    pub app_version: String,
    pub count: u32,
}

/// Error body for every non-2xx response; see the module docs for status codes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_s: Option<u32>,
}

pub fn complete_path(report_id: &str) -> String {
    format!("/v1/reports/{report_id}/complete")
}

pub fn delete_install_path(install_id: &str) -> String {
    format!("/v1/installs/{install_id}")
}
