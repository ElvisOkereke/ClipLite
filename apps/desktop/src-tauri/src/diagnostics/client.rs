//! The diagnostics API client (see `cliplite_diag::api` for the contract).
//!
//! Upload: `POST /v1/reports` (manifest + `install_secret_hash`), `PUT` the
//! zip to `upload_url` with every `upload_headers` entry, then
//! `POST /v1/reports/{id}/complete`. Every API request carries
//! `Authorization: Bearer <install_secret>`; the bucket PUT never does.
//!
//! All I/O goes through [`Transport`] so the queue logic is tested with a fake.
//! The real [`HttpTransport`] is blocking with 10 s timeouts and only ever runs
//! on the diagnostics uploader thread or a blocking task, never the UI thread.
use std::time::Duration;

use cliplite_diag::{
    bearer, complete_path, delete_install_path, ApiError, CreateReportRequest, CreateReportResponse, ReportManifest,
    SeenAgainRequest, AUTH_HEADER, PATH_REPORTS, PATH_SEEN_AGAIN,
};

use super::identity::Identity;

/// Connect and whole-request timeout.
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// Wait after a `429` without `retry_after_s`.
pub const DEFAULT_RETRY_AFTER_S: u32 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Post,
    Put,
    Delete,
}

#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    /// The `Retry-After` header in seconds, when present.
    pub retry_after: Option<u32>,
    pub body: Vec<u8>,
}

/// Sends one request; `Err` is a network failure (no response).
pub trait Transport: Send + Sync {
    fn send(&self, req: HttpRequest) -> Result<HttpResponse, String>;
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClientError {
    /// No response, a timeout, a 5xx, a failed bucket PUT or an unreadable body.
    Retryable(String),
    /// A non-2xx API response.
    Api { status: u16, error: Option<ApiError>, retry_after_s: Option<u32> },
}

/// What the queue does after a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disposition {
    /// Back off and try again later.
    Retry,
    /// Drop the report, never retry (`400`, `404`, `413`, other 4xx).
    Drop,
    /// `401`: the server refuses this secret; wait until the identity rotates.
    AuthRejected,
    /// `410`: the install was deleted; rotate the identity, drop the queue.
    InstallGone,
    /// `429`: wait this many seconds.
    RateLimited(u32),
}

impl ClientError {
    pub fn disposition(&self) -> Disposition {
        match self {
            ClientError::Retryable(_) => Disposition::Retry,
            ClientError::Api { status, error, retry_after_s } => match *status {
                401 => Disposition::AuthRejected,
                410 => Disposition::InstallGone,
                429 => Disposition::RateLimited(
                    error.as_ref().and_then(|e| e.retry_after_s).or(*retry_after_s).unwrap_or(DEFAULT_RETRY_AFTER_S),
                ),
                s if s >= 500 => Disposition::Retry,
                _ => Disposition::Drop,
            },
        }
    }
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::Retryable(m) => write!(f, "{m}"),
            ClientError::Api { status, error: Some(e), .. } => write!(f, "HTTP {status} {}: {}", e.code, e.message),
            ClientError::Api { status, .. } => write!(f, "HTTP {status}"),
        }
    }
}

/// Is uploading configured at all? (An empty endpoint disables it.)
pub fn upload_enabled(endpoint: &str) -> bool {
    !endpoint.trim().is_empty()
}

/// The API for one install identity at one endpoint.
pub struct ApiClient<'a> {
    transport: &'a dyn Transport,
    base: String,
    identity: &'a Identity,
}

impl<'a> ApiClient<'a> {
    pub fn new(transport: &'a dyn Transport, endpoint: &str, identity: &'a Identity) -> Self {
        ApiClient { transport, base: endpoint.trim().trim_end_matches('/').to_string(), identity }
    }

    fn api(&self, method: Method, path: &str, body: Vec<u8>) -> Result<Vec<u8>, ClientError> {
        let req = HttpRequest {
            method,
            url: format!("{}{path}", self.base),
            headers: vec![
                (AUTH_HEADER.to_string(), bearer(&self.identity.install_secret)),
                ("Content-Type".to_string(), "application/json".to_string()),
            ],
            body,
        };
        let resp = self.transport.send(req).map_err(ClientError::Retryable)?;
        if (200..300).contains(&resp.status) {
            return Ok(resp.body);
        }
        if resp.status >= 500 {
            return Err(ClientError::Retryable(format!("HTTP {} from {path}", resp.status)));
        }
        Err(ClientError::Api {
            status: resp.status,
            error: serde_json::from_slice::<ApiError>(&resp.body).ok(),
            retry_after_s: resp.retry_after,
        })
    }

    fn json<T: serde::Serialize>(v: &T) -> Result<Vec<u8>, ClientError> {
        serde_json::to_vec(v).map_err(|e| ClientError::Retryable(format!("encode request: {e}")))
    }

    pub fn create(&self, manifest: &ReportManifest, bundle_bytes: u64) -> Result<CreateReportResponse, ClientError> {
        let req = CreateReportRequest {
            manifest: manifest.clone(),
            bundle_bytes,
            install_secret_hash: self.identity.secret_hash(),
        };
        let body = self.api(Method::Post, PATH_REPORTS, Self::json(&req)?)?;
        serde_json::from_slice(&body).map_err(|e| ClientError::Retryable(format!("create response: {e}")))
    }

    /// PUT the bundle to the presigned URL with the server's headers (no bearer).
    pub fn put(&self, created: &CreateReportResponse, bundle: Vec<u8>) -> Result<(), ClientError> {
        let headers: Vec<(String, String)> = created.upload_headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        let req = HttpRequest { method: Method::Put, url: created.upload_url.clone(), headers, body: bundle };
        let resp = self.transport.send(req).map_err(ClientError::Retryable)?;
        match resp.status {
            200..=299 => Ok(()),
            // The bucket refused the size: retrying cannot help.
            413 => Err(ClientError::Api { status: 413, error: None, retry_after_s: None }),
            // Expired URL, signature mismatch, bucket hiccup: a new create next time.
            s => Err(ClientError::Retryable(format!("upload PUT returned HTTP {s}"))),
        }
    }

    pub fn complete(&self, report_id: &str) -> Result<(), ClientError> {
        self.api(Method::Post, &complete_path(report_id), Self::json(&cliplite_diag::CompleteRequest {})?).map(|_| ())
    }

    /// The full flow; returns the server's report id.
    pub fn upload(&self, manifest: &ReportManifest, bundle: Vec<u8>) -> Result<String, ClientError> {
        let created = self.create(manifest, bundle.len() as u64)?;
        self.put(&created, bundle)?;
        self.complete(&created.report_id)?;
        Ok(created.report_id)
    }

    pub fn seen_again(&self, fingerprint: &str, app_version: &str, count: u32) -> Result<(), ClientError> {
        let req = SeenAgainRequest {
            install_id: self.identity.install_id.clone(),
            fingerprint: fingerprint.to_string(),
            app_version: app_version.to_string(),
            count,
        };
        self.api(Method::Post, PATH_SEEN_AGAIN, Self::json(&req)?).map(|_| ())
    }

    pub fn delete_install(&self) -> Result<(), ClientError> {
        self.api(Method::Delete, &delete_install_path(&self.identity.install_id), Vec::new()).map(|_| ())
    }
}

/// A transport that is always offline (when no HTTP client could be built).
pub struct Offline;

impl Transport for Offline {
    fn send(&self, _: HttpRequest) -> Result<HttpResponse, String> {
        Err("offline".into())
    }
}

/// The real transport: `reqwest`'s blocking client (Windows TLS via SChannel),
/// 10 s timeouts. Must not be used on the UI thread or inside an async task
/// (blocking client); the uploader thread and `spawn_blocking` are fine.
pub struct HttpTransport {
    client: reqwest::blocking::Client,
}

impl HttpTransport {
    pub fn new() -> anyhow::Result<Self> {
        let client = reqwest::blocking::Client::builder()
            .timeout(TIMEOUT)
            .connect_timeout(TIMEOUT)
            .user_agent(concat!("ClipLite/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(HttpTransport { client })
    }
}

impl Transport for HttpTransport {
    fn send(&self, req: HttpRequest) -> Result<HttpResponse, String> {
        let method = match req.method {
            Method::Post => reqwest::Method::POST,
            Method::Put => reqwest::Method::PUT,
            Method::Delete => reqwest::Method::DELETE,
        };
        let mut b = self.client.request(method, &req.url);
        for (k, v) in &req.headers {
            b = b.header(k, v);
        }
        let resp = b.body(req.body).send().map_err(|e| e.without_url().to_string())?;
        let status = resp.status().as_u16();
        let retry_after = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u32>().ok());
        let body = resp.bytes().map_err(|e| e.without_url().to_string())?.to_vec();
        Ok(HttpResponse { status, retry_after, body })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api(status: u16, body: Option<ApiError>, header: Option<u32>) -> ClientError {
        ClientError::Api { status, error: body, retry_after_s: header }
    }

    #[test]
    fn dispositions_follow_the_contract() {
        assert_eq!(ClientError::Retryable("x".into()).disposition(), Disposition::Retry);
        assert_eq!(api(400, None, None).disposition(), Disposition::Drop);
        assert_eq!(api(401, None, None).disposition(), Disposition::AuthRejected);
        assert_eq!(api(404, None, None).disposition(), Disposition::Drop);
        assert_eq!(api(410, None, None).disposition(), Disposition::InstallGone);
        assert_eq!(api(413, None, None).disposition(), Disposition::Drop);
        let e = ApiError { code: "rate".into(), message: "m".into(), retry_after_s: Some(120) };
        assert_eq!(api(429, Some(e), Some(5)).disposition(), Disposition::RateLimited(120));
        assert_eq!(api(429, None, Some(30)).disposition(), Disposition::RateLimited(30), "Retry-After header");
        assert_eq!(api(429, None, None).disposition(), Disposition::RateLimited(DEFAULT_RETRY_AFTER_S));
        assert!(upload_enabled("https://x") && !upload_enabled(" "));
    }
}
