//! Wire contract between the desktop app and the diagnostics server.
//!
//! Paths: `POST /v1/reports`, `POST /v1/reports/{id}/complete`,
//! `POST /v1/reports/seen-again`, `DELETE /v1/installs/{install_id}`.
//! `seen-again` and `DELETE` require `Authorization: Bearer <install_secret>`.

use crate::schema::ReportManifest;
use serde::{Deserialize, Serialize};

pub const PATH_REPORTS: &str = "/v1/reports";
pub const PATH_SEEN_AGAIN: &str = "/v1/reports/seen-again";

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
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompleteRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeenAgainRequest {
    pub fingerprint: String,
    pub app_version: String,
    pub count: u32,
}

pub fn complete_path(report_id: &str) -> String {
    format!("/v1/reports/{report_id}/complete")
}

pub fn delete_install_path(install_id: &str) -> String {
    format!("/v1/installs/{install_id}")
}
