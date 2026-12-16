//! `/api/agent/*` without a database: routing, token separation and the evidence builder.
mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use cliplite_diagnostics_api::config::Config;
use cliplite_diagnostics_api::evidence::{build_evidence, EvidenceRow};
use common::*;
use serde_json::json;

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

/// The ledger routes: (method, uri).
const LEDGER_ROUTES: [(&str, &str); 4] = [
    ("GET", "/api/agent/budget"),
    ("POST", "/api/agent/runs"),
    ("POST", "/api/agent/runs/1/finish"),
    ("GET", "/api/agent/runs/1/evidence-snapshot"),
];
/// The run-session routes (OIDC or run token), which exist only alongside the ledger.
const RUN_ROUTES: [(&str, &str); 2] = [("GET", "/api/agent/runs/1/evidence"), ("POST", "/api/agent/runs/1/session")];

fn app_with(ledger: Option<&str>) -> TestApp {
    let l = ledger.map(Arc::<str>::from);
    app_custom(lazy_pool(), move |s| {
        s.agent_ledger_token = l;
        s.oidc = Some(Arc::new(common::oidc::verifier(common::oidc::FakeJwks::new(common::oidc::jwks(&[])))));
    })
}

#[tokio::test]
async fn routes_are_404_when_the_ledger_token_is_unset() {
    let t = app_with(None);
    for (m, uri) in LEDGER_ROUTES.iter().chain(&RUN_ROUTES) {
        for bearer in [None, Some(LEDGER)] {
            assert_eq!(send(&t.router, agent_req(m, uri, bearer)).await.0, StatusCode::NOT_FOUND, "{uri}");
        }
    }
}

#[tokio::test]
async fn the_evidence_token_route_is_gone() {
    let t = app_with(Some(LEDGER));
    for token in [None, Some(LEDGER), Some("evidence-token-0123456789-abcdefghij")] {
        let st = send(&t.router, agent_req("GET", "/api/agent/issues/7/evidence", token)).await.0;
        assert_eq!(st, StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn a_wrong_or_missing_token_is_401() {
    let t = app_with(Some(LEDGER));
    for (m, uri) in LEDGER_ROUTES {
        for bad in [None, Some("wrong"), Some(""), Some(&LEDGER[..LEDGER.len() - 1])] {
            assert_eq!(send(&t.router, agent_req(m, uri, bad)).await.0, StatusCode::UNAUTHORIZED, "{uri} {bad:?}");
        }
    }
    // Evidence without any run token is refused before the database is touched.
    assert_eq!(send(&t.router, agent_req("GET", "/api/agent/runs/1/evidence", None)).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_session_needs_a_verifiable_oidc_token() {
    let t = app_with(Some(LEDGER));
    for body in [r#"{"oidc_token":"garbage"}"#, r#"{"oidc_token":""}"#] {
        let r = Request::builder()
            .method("POST")
            .uri("/api/agent/runs/1/session")
            .header("fly-client-ip", "203.0.113.7")
            .header("content-type", "application/json")
            .body(Body::from(body))
            .unwrap();
        assert_eq!(send(&t.router, r).await.0, StatusCode::UNAUTHORIZED, "{body}");
    }
    let st = send(&t.router, agent_req("POST", "/api/agent/runs/1/session", None)).await.0;
    assert_eq!(st, StatusCode::BAD_REQUEST, "no oidc_token field");
}

#[tokio::test]
async fn llm_routes_are_404_without_a_gateway_key_and_401_without_a_run_token() {
    let t = app_with(Some(LEDGER));
    for uri in ["/api/agent/llm/v1/messages", "/api/agent/llm/v1/messages/count_tokens", "/api/agent/llm/v1/models"] {
        assert_eq!(send(&t.router, agent_req("POST", uri, None)).await.0, StatusCode::NOT_FOUND, "{uri}");
    }
    let proxy = cliplite_diagnostics_api::llm_proxy::LlmProxy::new(
        "fuelix-key-0123456789".into(),
        url::Url::parse("http://127.0.0.1:1").unwrap(),
        cliplite_diagnostics_api::llm_proxy::default_prices(),
    )
    .unwrap();
    let t = app_custom(lazy_pool(), move |s| {
        s.agent_ledger_token = Some(Arc::from(LEDGER));
        s.llm = Some(Arc::new(proxy));
    });
    for uri in ["/api/agent/llm/v1/messages", "/api/agent/llm/v1/messages/count_tokens"] {
        assert_eq!(send(&t.router, agent_req("POST", uri, None)).await.0, StatusCode::UNAUTHORIZED, "{uri}");
    }
    for uri in ["/api/agent/llm/v1/models", "/api/agent/llm/v1/messages/", "/api/agent/llm"] {
        assert_eq!(send(&t.router, agent_req("POST", uri, None)).await.0, StatusCode::NOT_FOUND, "{uri}");
    }
}

#[tokio::test]
async fn one_ip_shares_thirty_requests_an_hour_across_agent_routes() {
    let t = app_with(Some(LEDGER));
    let mut last = StatusCode::OK;
    for i in 0..31 {
        let (m, uri) = LEDGER_ROUTES[i % 3];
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
    let e = env(("AGENT_LEDGER_TOKEN", "short".into())).unwrap_err().to_string();
    assert!(e.contains("AGENT_LEDGER_TOKEN"), "{e}");
    assert!(env(("AGENT_LEDGER_TOKEN", "t".repeat(32))).is_ok());
    // The retired evidence token is ignored, whatever its value.
    assert!(env(("AGENT_EVIDENCE_TOKEN", "short".into())).is_ok());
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
