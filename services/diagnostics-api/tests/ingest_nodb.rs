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
async fn complete_with_a_bad_report_id_is_404() {
    let t = app(lazy_pool());
    let i = Install::new();
    let (st, _, _) =
        send(&t.router, req("POST", "/v1/reports/not-a-uuid/complete", Some(&i.secret), Some(json!({})))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}
