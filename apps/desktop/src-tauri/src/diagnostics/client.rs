//! The diagnostics API client (see `cliplite_diag::api` for the contract).
//!
//! Upload: `POST /v1/reports` (manifest + `install_secret_hash`), `PUT` the
//! zip to `upload_url` with every `upload_headers` entry, then
//! `POST /v1/reports/{id}/complete`. Every API request carries
//! `Authorization: Bearer <install_secret>`; the bucket PUT never does.
//!
//! All I/O goes through [`Transport`] so the queue logic is tested with a fake.
//! The real [`HttpTransport`] is blocking (10 s connect timeout, 20 s per API
//! call, 65 s for complete, [`put_timeout`] for the bundle) and only ever runs on the diagnostics
//! uploader thread or a dedicated command thread, never the UI thread.
use std::time::Duration;

use cliplite_diag::{
    bearer, complete_path, delete_install_path, ApiError, CreateReportRequest, CreateReportResponse, ReportManifest,
    SeenAgainRequest, AUTH_HEADER, PATH_REPORTS, PATH_SEEN_AGAIN,
};

use super::identity::Identity;

/// Connect timeout (and the base of the bundle PUT's timeout).
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// Whole-request timeout of API calls; longer than [`TIMEOUT`], so a server
/// that accepts connections but never answers is told apart from a slow connect.
pub const API_TIMEOUT: Duration = Duration::from_secs(20);
/// Whole-request timeout of `complete`: the server may wait up to 10 s for a scan
/// slot, then download and scan a bundle of up to 5 MB.
pub const COMPLETE_TIMEOUT: Duration = Duration::from_secs(65);
/// Slowest upload speed the bundle PUT allows for (bytes per second).
pub const MIN_UPLOAD_BYTES_PER_S: u64 = 64 * 1024;
/// Wait after a `429` without `retry_after_s`.
pub const DEFAULT_RETRY_AFTER_S: u32 = 60;

/// The whole-request timeout of the API call to `path`: `None` = [`API_TIMEOUT`].
pub fn timeout_for(path: &str) -> Option<Duration> {
    (path.starts_with(PATH_REPORTS) && path.ends_with("/complete")).then_some(COMPLETE_TIMEOUT)
}

/// The bundle PUT's whole-request timeout: 10 s plus the time at 64 KB/s.
pub fn put_timeout(bytes: u64) -> Duration {
    TIMEOUT + Duration::from_secs(bytes / MIN_UPLOAD_BYTES_PER_S)
}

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
    /// Whole-request timeout; `None` = the client's [`API_TIMEOUT`].
    pub timeout: Option<Duration>,
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    /// The `Retry-After` header in seconds, when present.
    pub retry_after: Option<u32>,
    pub body: Vec<u8>,
}

/// A request that got no HTTP response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    /// Could not connect (DNS, refused, connect timeout): the server is unreachable.
    Unreachable(String),
    /// Connected, then failed (timeout mid-transfer, reset, unreadable body).
    Failed(String),
}

/// Sends one request.
pub trait Transport: Send + Sync {
    fn send(&self, req: HttpRequest) -> Result<HttpResponse, TransportError>;
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClientError {
    /// The server could not be reached at all.
    Unreachable(String),
    /// A failure of this request: mid-transfer timeout, 5xx, failed bucket PUT, unreadable body.
    Retryable(String),
    /// Stopped between steps (Delete my data or consent off): write nothing back.
    Cancelled,
    /// A non-2xx API response.
    Api { status: u16, error: Option<ApiError>, retry_after_s: Option<u32> },
}

impl From<TransportError> for ClientError {
    fn from(e: TransportError) -> Self {
        match e {
            TransportError::Unreachable(m) => ClientError::Unreachable(m),
            TransportError::Failed(m) => ClientError::Retryable(m),
        }
    }
}

/// What the queue does after a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disposition {
    /// The server is unreachable: the whole queue backs off.
    Unreachable,
    /// Back off this report and try again later; go on with the next.
    Retry,
    /// Drop the report, never retry (`400`, `404`, `413`, other 4xx).
    Drop,
    /// `401`: the server refuses this secret; wait until the identity rotates.
    AuthRejected,
    /// `410`: the install was deleted; rotate the identity, drop the queue.
    InstallGone,
    /// `429`: wait this many seconds.
    RateLimited(u32),
    /// Cancelled mid-flow: stop, write nothing.
    Cancelled,
}

impl ClientError {
    pub fn disposition(&self) -> Disposition {
        match self {
            ClientError::Unreachable(_) => Disposition::Unreachable,
            ClientError::Retryable(_) => Disposition::Retry,
            ClientError::Cancelled => Disposition::Cancelled,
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
            ClientError::Unreachable(m) => write!(f, "unreachable: {m}"),
            ClientError::Retryable(m) => write!(f, "{m}"),
            ClientError::Cancelled => write!(f, "cancelled"),
            ClientError::Api { status, error: Some(e), .. } => write!(f, "HTTP {status} {}: {}", e.code, e.message),
            ClientError::Api { status, .. } => write!(f, "HTTP {status}"),
        }
    }
}

/// Is uploading configured? Needs an `https://` endpoint; plain `http://` only
/// for `localhost` / `127.0.0.1` (development). Empty disables uploading.
/// No credentials in the URL (`user:pw@host`): they would hide the real host.
pub fn upload_enabled(endpoint: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(endpoint.trim()) else { return false };
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    match (url.scheme(), url.host_str()) {
        ("https", Some(host)) => !host.is_empty(),
        ("http", Some(host)) => host == "localhost" || host == "127.0.0.1",
        _ => false,
    }
}

/// How a request without an HTTP response failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Unreachable,
    Failed,
}

/// Classify a transport error: connect failures, and API calls that time out
/// before any response, mean the server is unreachable. A bundle PUT timing out
/// (`upload`) is a slow upload of that report; errors after a response arrived
/// (reading the body) are failures of that request.
pub fn classify_error(is_connect: bool, is_timeout: bool, response_received: bool, upload: bool) -> ErrorKind {
    if is_connect || (is_timeout && !response_received && !upload) {
        ErrorKind::Unreachable
    } else {
        ErrorKind::Failed
    }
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
            timeout: timeout_for(path),
        };
        let resp = self.transport.send(req)?;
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
        let timeout = Some(put_timeout(bundle.len() as u64));
        let req = HttpRequest { method: Method::Put, url: created.upload_url.clone(), headers, body: bundle, timeout };
        let resp = self.transport.send(req)?;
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

    /// The full flow; returns the server's report id. `cancelled` is checked
    /// before each step, so a Delete my data mid-upload never completes the
    /// old install's report. `uploaded` is told the created report once its
    /// bundle is in the bucket, so a failed complete can be retried alone.
    pub fn upload(
        &self,
        manifest: &ReportManifest,
        bundle: Vec<u8>,
        cancelled: &dyn Fn() -> bool,
        uploaded: &mut dyn FnMut(&CreateReportResponse),
    ) -> Result<String, ClientError> {
        let check = || if cancelled() { Err(ClientError::Cancelled) } else { Ok(()) };
        check()?;
        let created = self.create(manifest, bundle.len() as u64)?;
        check()?;
        self.put(&created, bundle)?;
        uploaded(&created);
        check()?;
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
    fn send(&self, _: HttpRequest) -> Result<HttpResponse, TransportError> {
        Err(TransportError::Unreachable("offline".into()))
    }
}

/// The real transport: `reqwest`'s blocking client (Windows TLS via SChannel),
/// no redirects, 10 s connect timeout, 10 s per request unless the request sets
/// its own. Must not be used on the UI thread or inside an async task.
pub struct HttpTransport {
    client: reqwest::blocking::Client,
}

impl HttpTransport {
    pub fn new() -> anyhow::Result<Self> {
        let client = reqwest::blocking::Client::builder()
            .timeout(API_TIMEOUT)
            .connect_timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("ClipLite/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(HttpTransport { client })
    }
}

fn transport_error(e: reqwest::Error, response_received: bool, upload: bool) -> TransportError {
    let kind = classify_error(e.is_connect(), e.is_timeout(), response_received, upload);
    let msg = e.without_url().to_string();
    match kind {
        ErrorKind::Unreachable => TransportError::Unreachable(msg),
        ErrorKind::Failed => TransportError::Failed(msg),
    }
}

impl Transport for HttpTransport {
    fn send(&self, req: HttpRequest) -> Result<HttpResponse, TransportError> {
        let method = match req.method {
            Method::Post => reqwest::Method::POST,
            Method::Put => reqwest::Method::PUT,
            Method::Delete => reqwest::Method::DELETE,
        };
        let mut b = self.client.request(method, &req.url);
        for (k, v) in &req.headers {
            b = b.header(k, v);
        }
        if let Some(t) = req.timeout {
            b = b.timeout(t);
        }
        let upload = req.method == Method::Put;
        let resp = b.body(req.body).send().map_err(|e| transport_error(e, false, upload))?;
        let status = resp.status().as_u16();
        let retry_after = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u32>().ok());
        let body = resp.bytes().map_err(|e| transport_error(e, true, upload))?.to_vec();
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

    #[test]
    fn upload_requires_https_except_local_dev() {
        for ok in ["https://diag.example", " https://diag.example/ ", "HTTPS://diag.example", "http://localhost",
                   "http://localhost:8080", "http://127.0.0.1:3000/", "http://localhost/api"] {
            assert!(upload_enabled(ok), "{ok}");
        }
        for bad in ["", "   ", "http://diag.example", "http://localhost.evil.example", "http://127.0.0.1.evil.example",
                    "ftp://diag.example", "diag.example", "https://"] {
            assert!(!upload_enabled(bad), "{bad}");
        }
        // Userinfo tricks: the real host is evil.example.
        for bad in ["http://localhost:1@evil.example", "http://localhost@evil.example", "http://127.0.0.1:80@evil.example/x",
                    "http://user:pw@localhost", "http://user@127.0.0.1:3000", "https://user:pw@diag.example"] {
            assert!(!upload_enabled(bad), "{bad}");
        }
        assert!(upload_enabled("http://LOCALHOST:8080/v1"));
    }

    #[test]
    fn timeout_before_any_response_means_unreachable() {
        use ErrorKind::*;
        // Connect failures: unreachable.
        assert_eq!(classify_error(true, false, false, false), Unreachable);
        assert_eq!(classify_error(true, true, false, true), Unreachable);
        // A hanging API call (connected, nothing back within 20 s): unreachable.
        assert_eq!(classify_error(false, true, false, false), Unreachable);
        // A bundle PUT timing out is a slow upload of that report, not a dead server.
        assert_eq!(classify_error(false, true, false, true), Failed);
        // Anything after a response arrived, or a non-timeout error: that request failed.
        assert_eq!(classify_error(false, true, true, false), Failed);
        assert_eq!(classify_error(false, false, false, false), Failed);
        assert!(API_TIMEOUT > TIMEOUT, "the API total timeout must exceed the connect timeout");
        assert_eq!(API_TIMEOUT, Duration::from_secs(20));
    }

    #[test]
    fn put_timeout_scales_with_size() {
        assert_eq!(put_timeout(0), TIMEOUT);
        assert_eq!(put_timeout(64 * 1024), TIMEOUT + Duration::from_secs(1));
        // A full 5 MB bundle gets 10 s + 80 s: enough at 64 KB/s.
        assert_eq!(put_timeout(5 * 1024 * 1024), Duration::from_secs(90));
    }

    #[test]
    fn transport_failures_split_unreachable_from_the_rest() {
        let unreachable = ClientError::from(TransportError::Unreachable("dns".into()));
        assert_eq!(unreachable.disposition(), Disposition::Unreachable);
        let other = ClientError::from(TransportError::Failed("timed out mid-upload".into()));
        assert_eq!(other.disposition(), Disposition::Retry);
        assert_eq!(api(503, None, None).disposition(), Disposition::Retry);
    }

    struct Recorder(std::sync::Mutex<Vec<HttpRequest>>);

    impl Transport for Recorder {
        fn send(&self, req: HttpRequest) -> Result<HttpResponse, TransportError> {
            self.0.lock().unwrap().push(req);
            Ok(HttpResponse { status: 200, retry_after: None, body: b"{}".to_vec() })
        }
    }

    #[test]
    fn complete_gets_its_own_longer_timeout() {
        let t = Recorder(std::sync::Mutex::new(Vec::new()));
        let id = Identity { install_id: "i".into(), install_secret: "s".into() };
        let c = ApiClient::new(&t, "https://diag.example", &id);
        c.complete("rep-1").unwrap();
        c.seen_again("v1:aa", "1.0.0", 1).unwrap();
        let reqs = t.0.lock().unwrap();
        assert_eq!(reqs[0].timeout, Some(COMPLETE_TIMEOUT));
        assert_eq!(reqs[1].timeout, None, "other API calls keep API_TIMEOUT");
        assert_eq!(COMPLETE_TIMEOUT, Duration::from_secs(65));
        assert_eq!(timeout_for(&complete_path("x")), Some(COMPLETE_TIMEOUT));
        assert_eq!(timeout_for(PATH_REPORTS), None);
    }
}
