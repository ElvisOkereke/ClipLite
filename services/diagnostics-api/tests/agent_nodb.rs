//! `/api/agent/*` without a database: routing, token separation and the evidence builder.
mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use cliplite_diagnostics_api::config::Config;
use cliplite_diagnostics_api::evidence::{build_evidence, EvidenceRow};
use common::*;
use serde_json::json;

const EVIDENCE: &str = "evidence-token-0123456789-abcdefghij";
const LEDGER: &str = "ledger-token-0123456789-abcdefghijkl";

fn agent_req(method: &str, uri: &str, token: Option<&str>) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header("fly-client-ip", "203.0.113.7")
        .header("content-type", "application/json");
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    b.body(Body::from("{}")).unwrap()
}

/// The four routes: (method, uri, which token they want).
const ROUTES: [(&str, &str, &str); 4] = [
    ("GET", "/api/agent/issues/7/evidence", EVIDENCE),
    ("GET", "/api/agent/budget", LEDGER),
    ("POST", "/api/agent/runs", LEDGER),
    ("POST", "/api/agent/runs/1/finish", LEDGER),
];

fn app_with(evidence: Option<&str>, ledger: Option<&str>) -> TestApp {
    let (e, l) = (evidence.map(Arc::<str>::from), ledger.map(Arc::<str>::from));
    app_custom(lazy_pool(), move |s| {
        s.agent_evidence_token = e;
        s.agent_ledger_token = l;
    })
}

#[tokio::test]
async fn routes_are_404_when_the_tokens_are_unset() {
    let t = app_with(None, None);
    for (m, uri, token) in ROUTES {
        for bearer in [None, Some(token)] {
            assert_eq!(send(&t.router, agent_req(m, uri, bearer)).await.0, StatusCode::NOT_FOUND, "{uri}");
        }
    }
}

#[tokio::test]
async fn only_the_routes_of_a_set_token_exist() {
    let only_evidence = app_with(Some(EVIDENCE), None);
    for (m, uri, token) in &ROUTES[1..] {
        assert_eq!(send(&only_evidence.router, agent_req(m, uri, Some(token))).await.0, StatusCode::NOT_FOUND);
    }
    let only_ledger = app_with(None, Some(LEDGER));
    let (m, uri, token) = ROUTES[0];
    assert_eq!(send(&only_ledger.router, agent_req(m, uri, Some(token))).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_wrong_or_missing_token_is_401() {
    let t = app_with(Some(EVIDENCE), Some(LEDGER));
    for (m, uri, token) in ROUTES {
        for bad in [None, Some("wrong"), Some(""), Some(&token[..token.len() - 1])] {
            assert_eq!(send(&t.router, agent_req(m, uri, bad)).await.0, StatusCode::UNAUTHORIZED, "{uri} {bad:?}");
        }
    }
}

#[tokio::test]
async fn the_two_tokens_are_not_interchangeable() {
    let t = app_with(Some(EVIDENCE), Some(LEDGER));
    let (m, uri, _) = ROUTES[0];
    assert_eq!(send(&t.router, agent_req(m, uri, Some(LEDGER))).await.0, StatusCode::UNAUTHORIZED);
    for (m, uri, _) in &ROUTES[1..] {
        assert_eq!(send(&t.router, agent_req(m, uri, Some(EVIDENCE))).await.0, StatusCode::UNAUTHORIZED, "{uri}");
    }
}

#[tokio::test]
async fn one_ip_shares_thirty_requests_an_hour_across_agent_routes() {
    let t = app_with(Some(EVIDENCE), Some(LEDGER));
    let mut last = StatusCode::OK;
    for i in 0..31 {
        let (m, uri, _) = ROUTES[i % 4];
        last = send(&t.router, agent_req(m, uri, Some("wrong"))).await.0;
        if i < 30 {
            assert_eq!(last, StatusCode::UNAUTHORIZED, "request {i}");
        }
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
}

#[test]
fn a_short_agent_token_is_a_config_error() {
    let env = |extra: (&'static str, String)| {
        let base = [
            ("DATABASE_URL", "postgres://u:p@localhost/db".to_string()),
            ("S3_ENDPOINT", "https://storage.googleapis.com".to_string()),
            ("S3_BUCKET", "b".to_string()),
            ("S3_ACCESS_KEY_ID", "k".to_string()),
            ("S3_SECRET_ACCESS_KEY", "s".to_string()),
            ("PUBLIC_BASE_URL", "https://diag.example.com".to_string()),
            ("SESSION_KEY", "k".repeat(64)),
            ("GITHUB_CLIENT_ID", "id".to_string()),
            ("GITHUB_CLIENT_SECRET", "secret".to_string()),
        ];
        Config::from_lookup(move |k| {
            if k == extra.0 {
                Some(extra.1.clone())
            } else {
                base.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone())
            }
        })
    };
    for name in ["AGENT_EVIDENCE_TOKEN", "AGENT_LEDGER_TOKEN"] {
        let e = env((name, "short".into())).unwrap_err().to_string();
        assert!(e.contains(name), "{e}");
        assert!(env((name, "t".repeat(32))).is_ok());
    }
}

#[test]
fn evidence_is_redacted_again_and_carries_no_ids() {
    let manifest = json!({
        "app_version": "1.4.0",
        "install_id": "11111111-2222-3333-4444-555555555555",
        "report_local_id": "local-1",
        "note": "crashed opening C:\\Users\\alice\\Videos\\a.mp4",
        "system": { "cpu": "Test CPU" }
    });
    let rows = vec![EvidenceRow { app_version: "1.4.0".into(), trigger: "low_fps".into(), manifest }];
    let tails = vec![vec!["ERROR cannot open C:\\Users\\alice\\Videos\\a.mp4".to_string(), "INFO ok".to_string()]];
    let out = build_evidence(rows, tails);
    let s = out.to_string();
    assert!(!s.contains("alice"), "{s}");
    assert!(!s.contains("11111111-2222"), "{s}");
    assert!(!s.contains("local-1"), "{s}");
    assert_eq!(out[0]["app_version"], "1.4.0");
    assert_eq!(out[0]["trigger"], "low_fps");
    assert_eq!(out[0]["manifest"]["system"]["cpu"], "Test CPU");
    assert_eq!(out[0]["log_tail"][1], "INFO ok");
}
