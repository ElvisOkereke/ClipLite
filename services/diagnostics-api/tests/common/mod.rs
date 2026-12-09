//! Shared helpers for the handler tests: an app over the in-memory storage fake,
//! request builders, synthetic manifests and zip bundles.
#![allow(dead_code)]

use std::io::Write;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use cliplite_diag::{
    bearer, FingerprintInputs, FpsBucket, GpuInfo, GpuVendor, ReportManifest, SystemInfo, Trigger, TriggerKind,
    SCHEMA_VERSION,
};
use cliplite_diagnostics_api::storage::MemoryStorage;
use cliplite_diagnostics_api::{AppState, RateLimiter};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tower::ServiceExt;

pub struct TestApp {
    pub router: Router,
    pub storage: Arc<MemoryStorage>,
    pub state: AppState,
}

/// An app over the in-memory fake; `tune` adjusts the state. Tests trust `Fly-Client-IP`
/// (as if behind Fly's proxy) unless `tune` turns it off.
pub fn app_custom(db: PgPool, tune: impl FnOnce(&mut AppState)) -> TestApp {
    let storage = Arc::new(MemoryStorage::new());
    let mut state = AppState::new(db, storage.clone());
    state.limiter = Arc::new(RateLimiter::with_global(1000, 1000, 1000));
    state.trust_fly_client_ip = true;
    tune(&mut state);
    TestApp { router: cliplite_diagnostics_api::router(state.clone()), storage, state }
}

pub fn app_with_limits(db: PgPool, per_install: u32, per_ip: u32) -> TestApp {
    app_custom(db, |s| s.limiter = Arc::new(RateLimiter::with_global(per_install, per_ip, 1000)))
}

pub fn app(db: PgPool) -> TestApp {
    app_with_limits(db, 1000, 1000)
}

/// A pool that never connects: for tests whose requests are rejected before any DB access.
pub fn lazy_pool() -> PgPool {
    PgPool::connect_lazy("postgres://nobody:nothing@127.0.0.1:1/none").unwrap()
}

pub struct Install {
    pub id: String,
    pub secret: String,
}

impl Install {
    pub fn new() -> Self {
        Install { id: uuid::Uuid::new_v4().to_string(), secret: hex::encode(uuid::Uuid::new_v4().as_bytes()) }
    }
    pub fn hash(&self) -> String {
        hex::encode(Sha256::digest(self.secret.as_bytes()))
    }
}

pub fn inputs() -> FingerprintInputs {
    FingerprintInputs {
        trigger: TriggerKind::LowFps,
        fps_bucket: FpsBucket::B25_50,
        gpu_vendor: GpuVendor::Nvidia,
        hybrid: false,
        encoder: "h264_nvenc".into(),
        capture_source: "ddagrab".into(),
        error_template: None,
    }
}

pub fn manifest(install_id: &str) -> ReportManifest {
    ReportManifest {
        schema_version: SCHEMA_VERSION,
        report_local_id: "local-1".into(),
        install_id: install_id.into(),
        app_version: "1.4.0".into(),
        git_sha: "abc1234".into(),
        created_at: "2026-12-09T12:00:00Z".into(),
        trigger: Trigger { kind: TriggerKind::LowFps, detail: "fps 70/144 for 30 s".into() },
        system: SystemInfo {
            os_build: "10.0.19045".into(),
            cpu: "Test CPU".into(),
            ram_mb: 16384,
            gpus: vec![GpuInfo {
                vendor: GpuVendor::Nvidia,
                name: "Test GPU".into(),
                driver_version: "31.0.15.3742".into(),
                drives_display: true,
            }],
            displays: vec![],
            hybrid: false,
            encoder_detected: "h264_nvenc".into(),
            encoder_used: "h264_nvenc".into(),
            capture_source: "ddagrab".into(),
        },
        settings: json!({ "buffer_secs": 30 }),
        health: vec![],
        clip_timing: None,
        note: None,
        fingerprint_inputs: inputs(),
    }
}

pub fn create_body(m: &ReportManifest, bundle_bytes: u64, secret_hash: &str) -> Value {
    json!({ "manifest": m, "bundle_bytes": bundle_bytes, "install_secret_hash": secret_hash })
}

pub fn req(method: &str, uri: &str, secret: Option<&str>, body: Option<Value>) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(uri).header("fly-client-ip", "203.0.113.7");
    if let Some(s) = secret {
        b = b.header("authorization", bearer(s));
    }
    match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    }
}

pub fn raw_req(uri: &str, secret: Option<&str>, body: Vec<u8>) -> Request<Body> {
    let mut b = Request::builder()
        .method("POST")
        .uri(uri)
        .header("fly-client-ip", "203.0.113.7")
        .header("content-type", "application/json");
    if let Some(s) = secret {
        b = b.header("authorization", bearer(s));
    }
    b.body(Body::from(body)).unwrap()
}

pub async fn send(router: &Router, r: Request<Body>) -> (StatusCode, Value, axum::http::HeaderMap) {
    let resp = router.clone().oneshot(r).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let v = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap_or(Value::Null) };
    (status, v, headers)
}

pub fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in entries {
        z.start_file(*name, opts).unwrap();
        z.write_all(data).unwrap();
    }
    z.finish().unwrap().into_inner()
}

pub fn unzip(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut a = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    let mut out = vec![];
    for i in 0..a.len() {
        let mut f = a.by_index(i).unwrap();
        let mut data = vec![];
        std::io::Read::read_to_end(&mut f, &mut data).unwrap();
        out.push((f.name().to_string(), data));
    }
    out
}

/// A clean bundle like the desktop builds (its manifest.json has an empty install_id).
pub fn clean_bundle(m: &ReportManifest) -> Vec<u8> {
    let mut bm = m.clone();
    bm.install_id = String::new();
    let manifest = serde_json::to_vec_pretty(&bm).unwrap();
    zip(&[
        ("manifest.json", &manifest),
        ("logs/app.log", b"INFO started capture at <home>\\Videos\\clip.mp4\nWARN fps low\n"),
    ])
}
