//! Handler tests whose requests are rejected before any database access.
mod common;

use axum::http::StatusCode;
use cliplite_diag::PATH_REPORTS;
use common::*;
use serde_json::json;

#[tokio::test]
async fn unknown_schema_400() {
    let t = app(lazy_pool());
    let i = Install::new();
    let mut body = create_body(&manifest(&i.id), 1000, &i.hash());
    body["manifest"]["schema_version"] = json!(99);
    let (st, v, _) = send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(body))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(v["code"], "unsupported_schema");
    assert!(t.storage.keys().is_empty());
}

#[tokio::test]
async fn unknown_schema_with_a_different_shape_is_still_unsupported_schema() {
    let t = app(lazy_pool());
    let i = Install::new();
    let body = json!({ "manifest": { "schema_version": 2, "something": "new" }, "bundle_bytes": 10, "install_secret_hash": i.hash() });
    let (st, v, _) = send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(body))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(v["code"], "unsupported_schema");
}

#[tokio::test]
async fn malformed_json_400() {
    let t = app(lazy_pool());
    let i = Install::new();
    let (st, v, _) = send(&t.router, raw_req(PATH_REPORTS, Some(&i.secret), b"{not json".to_vec())).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(v["code"], "invalid_request");
}

#[tokio::test]
async fn oversized_manifest_413() {
    let t = app(lazy_pool());
    let i = Install::new();
    let mut m = manifest(&i.id);
    m.note = Some("x".repeat(70 * 1024));
    let (st, v, _) =
        send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(create_body(&m, 1000, &i.hash())))).await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(v["code"], "manifest_too_large");
    assert!(t.storage.keys().is_empty());
}

#[tokio::test]
async fn manifest_just_over_the_cap_413_even_when_the_body_fits() {
    // The cap applies to the manifest, not only to the raw request body.
    let t = app(lazy_pool());
    let i = Install::new();
    let mut m = manifest(&i.id);
    let base = serde_json::to_vec(&m).unwrap().len();
    m.note = Some("y".repeat(64 * 1024 - base + 10));
    let (st, v, _) =
        send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(create_body(&m, 1000, &i.hash())))).await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(v["code"], "manifest_too_large");
}

#[tokio::test]
async fn oversized_bundle_413() {
    let t = app(lazy_pool());
    let i = Install::new();
    let body = create_body(&manifest(&i.id), 5 * 1024 * 1024 + 1, &i.hash());
    let (st, v, _) = send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(body))).await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(v["code"], "bundle_too_large");
}

#[tokio::test]
async fn empty_bundle_400() {
    let t = app(lazy_pool());
    let i = Install::new();
    let (st, _, _) =
        send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(create_body(&manifest(&i.id), 0, &i.hash()))))
            .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn missing_bearer_401() {
    let t = app(lazy_pool());
    let i = Install::new();
    let (st, v, _) =
        send(&t.router, req("POST", PATH_REPORTS, None, Some(create_body(&manifest(&i.id), 1000, &i.hash())))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(v["code"], "unauthorized");
}

#[tokio::test]
async fn bearer_not_matching_the_registered_hash_401() {
    let t = app(lazy_pool());
    let i = Install::new();
    let other = Install::new();
    let (st, _, _) = send(
        &t.router,
        req("POST", PATH_REPORTS, Some(&other.secret), Some(create_body(&manifest(&i.id), 1000, &i.hash()))),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn install_id_must_be_a_uuid() {
    let t = app(lazy_pool());
    let i = Install::new();
    let (st, v, _) = send(
        &t.router,
        req("POST", PATH_REPORTS, Some(&i.secret), Some(create_body(&manifest("not-a-uuid"), 1000, &i.hash()))),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(v["code"], "invalid_install_id");
}

#[tokio::test]
async fn rate_limit_429_per_ip() {
    let t = app_with_limits(lazy_pool(), 1000, 2);
    let i = Install::new();
    let mut body = create_body(&manifest(&i.id), 1000, &i.hash());
    body["manifest"]["schema_version"] = json!(99);
    for _ in 0..2 {
        let (st, _, _) = send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(body.clone()))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }
    let (st, v, h) = send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(body))).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(v["code"], "rate_limited");
    let retry = v["retry_after_s"].as_u64().unwrap();
    assert!((1..=1800).contains(&retry), "retry_after_s {retry}");
    assert_eq!(h["retry-after"].to_str().unwrap(), retry.to_string());
}

#[tokio::test]
async fn healthz_ok() {
    let t = app(lazy_pool());
    let (st, _, _) = send(&t.router, req("GET", "/healthz", None, None)).await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn health_alias_ok() {
    let t = app(lazy_pool());
    let (st, _, _) = send(&t.router, req("GET", "/health", None, None)).await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn complete_with_a_bad_report_id_is_404() {
    let t = app(lazy_pool());
    let i = Install::new();
    let (st, _, _) =
        send(&t.router, req("POST", "/v1/reports/not-a-uuid/complete", Some(&i.secret), Some(json!({})))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

fn with_ip(mut r: axum::http::Request<axum::body::Body>, ip: &str) -> axum::http::Request<axum::body::Body> {
    r.headers_mut().insert("fly-client-ip", ip.parse().unwrap());
    r
}

fn bad_schema_create(i: &Install) -> serde_json::Value {
    let mut body = create_body(&manifest(&i.id), 1000, &i.hash());
    body["manifest"]["schema_version"] = json!(99);
    body
}

#[tokio::test]
async fn untrusted_fly_header_cannot_dodge_the_ip_limit() {
    let t = app_custom(lazy_pool(), |s| {
        s.client_ip_source = cliplite_diagnostics_api::config::ClientIpSource::Peer;
        s.limiter = std::sync::Arc::new(cliplite_diagnostics_api::RateLimiter::with_global(1000, 1, 1000));
    });
    let i = Install::new();
    let r1 = with_ip(req("POST", PATH_REPORTS, Some(&i.secret), Some(bad_schema_create(&i))), "203.0.113.1");
    assert_eq!(send(&t.router, r1).await.0, StatusCode::BAD_REQUEST);
    let r2 = with_ip(req("POST", PATH_REPORTS, Some(&i.secret), Some(bad_schema_create(&i))), "203.0.113.2");
    assert_eq!(send(&t.router, r2).await.0, StatusCode::TOO_MANY_REQUESTS, "a spoofed header is ignored");
}

#[tokio::test]
async fn trusted_fly_header_separates_clients() {
    let t = app_custom(lazy_pool(), |s| {
        s.limiter = std::sync::Arc::new(cliplite_diagnostics_api::RateLimiter::with_global(1000, 1, 1000));
    });
    let i = Install::new();
    for ip in ["203.0.113.1", "203.0.113.2"] {
        let r = with_ip(req("POST", PATH_REPORTS, Some(&i.secret), Some(bad_schema_create(&i))), ip);
        assert_eq!(send(&t.router, r).await.0, StatusCode::BAD_REQUEST);
    }
    // Same /64: one client.
    let t = app_custom(lazy_pool(), |s| {
        s.limiter = std::sync::Arc::new(cliplite_diagnostics_api::RateLimiter::with_global(1000, 1, 1000));
    });
    let r = with_ip(req("POST", PATH_REPORTS, Some(&i.secret), Some(bad_schema_create(&i))), "2001:db8:5:6::1");
    assert_eq!(send(&t.router, r).await.0, StatusCode::BAD_REQUEST);
    let r = with_ip(req("POST", PATH_REPORTS, Some(&i.secret), Some(bad_schema_create(&i))), "2001:db8:5:6:ffff::2");
    assert_eq!(send(&t.router, r).await.0, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn version_fields_are_restricted() {
    let t = app(lazy_pool());
    let i = Install::new();
    for (field, value) in [
        ("app_version", "1.4.0 <script>"),
        ("app_version", "1.4.0\n"),
        ("git_sha", "abc def"),
        ("git_sha", "../../etc"),
        ("app_version", &"9".repeat(65)),
    ] {
        let mut body = create_body(&manifest(&i.id), 1000, &i.hash());
        body["manifest"][field] = json!(value);
        let (st, v, _) = send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(body))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{field}={value:?} {v}");
    }
    let seen = json!({ "install_id": i.id, "fingerprint": cliplite_diag::fingerprint(&inputs()), "app_version": "1.4 beta", "count": 1 });
    let (st, _, _) = send(&t.router, req("POST", cliplite_diag::PATH_SEEN_AGAIN, Some(&i.secret), Some(seen))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn seen_again_count_over_1000_is_rejected() {
    let t = app(lazy_pool());
    let i = Install::new();
    let seen = json!({ "install_id": i.id, "fingerprint": cliplite_diag::fingerprint(&inputs()), "app_version": "1.4.0", "count": 1001 });
    let (st, _, _) = send(&t.router, req("POST", cliplite_diag::PATH_SEEN_AGAIN, Some(&i.secret), Some(seen))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}
