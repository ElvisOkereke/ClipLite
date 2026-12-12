//! Shared helpers for the model-proxy DB tests: a fake upstream on localhost, runs with
//! tokens, and request builders.
#![allow(dead_code)]

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::response::Response;
use cliplite_diagnostics_api::auth::secret_hash;
use cliplite_diagnostics_api::llm_proxy::{default_prices, LlmProxy};
use http_body_util::BodyExt;
use sqlx::PgPool;
use tower::ServiceExt;

use crate::common::oidc::{self as oidc, key1};
use crate::common::*;

pub const LEDGER: &str = "ledger-token-0123456789-abcdefghijkl";
pub const KEY: &str = "fuelix-real-gateway-key-9f8e7d6c5b4a";
pub const BUDGET_BODY: &str =
    r#"{"type":"error","error":{"type":"rate_limit_error","message":"agent run budget reached"}}"#;

pub const SSE: &str = concat!(
    "event: message_start\n",
    r#"data: {"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude-sonnet-5-5","content":[],"usage":{"input_tokens":378,"output_tokens":1,"cache_creation_input_tokens":10,"cache_read_input_tokens":20}}}"#,
    "\n\n",
    "event: content_block_delta\n",
    r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"usage message_delta \"output_tokens\":999999"}}"#,
    "\n\n",
    "event: message_delta\n",
    r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":54}}"#,
    "\n\n",
    "event: message_stop\n",
    r#"data: {"type":"message_stop"}"#,
    "\n\n",
);
/// sonnet: 378 x 2 + 54 x 10 + 20 x 0.10 + 10 x 2.50, per million.
pub const SSE_COST: f64 = 0.001323;

pub const SONNET_BODY: &str = r#"{"model":"claude-sonnet-5-5","max_tokens":1000}"#;
/// The $0.50 floor: the formula gives about $0.01.
pub fn sonnet_reservation() -> f64 {
    (((SONNET_BODY.len() as f64 / 4.0) * 2.0 + 1000.0 * 10.0) / 1e6).max(0.5)
}
pub const OPUS_BODY: &str = r#"{"model":"claude-opus-5-5"}"#;
/// opus with the default 32000 max_tokens: about $0.64.
pub fn opus_reservation() -> f64 {
    ((OPUS_BODY.len() as f64 / 4.0) * 4.0 + 32000.0 * 20.0) / 1e6
}

// ---------------------------------------------------------------------------------------
// Fake upstream

#[derive(Clone, Debug)]
pub struct Seen {
    pub path: String,
    pub headers: HeaderMap,
    pub body: Bytes,
}

pub type Reply = Pin<Box<dyn Future<Output = Response> + Send>>;
pub type Handler = Arc<dyn Fn(usize) -> Reply + Send + Sync>;

pub struct Upstream {
    pub base: String,
    pub seen: Arc<Mutex<Vec<Seen>>>,
}

impl Upstream {
    pub fn count(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
    pub fn first(&self) -> Seen {
        self.seen.lock().unwrap()[0].clone()
    }
}

pub async fn upstream(handler: Handler) -> Upstream {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = seen.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let app = axum::Router::new().fallback(move |req: Request<Body>| {
        let (s, handler, calls) = (s.clone(), handler.clone(), calls.clone());
        async move {
            let (parts, body) = req.into_parts();
            let body = body.collect().await.unwrap().to_bytes();
            let path = parts.uri.path_and_query().map(|p| p.to_string()).unwrap_or_default();
            s.lock().unwrap().push(Seen { path, headers: parts.headers, body });
            handler(calls.fetch_add(1, Ordering::SeqCst)).await
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Upstream { base: format!("http://{addr}"), seen }
}

pub fn reply(f: impl Fn(usize) -> Response + Send + Sync + 'static) -> Handler {
    let f = Arc::new(f);
    Arc::new(move |i| {
        let f = f.clone();
        Box::pin(async move { f(i) })
    })
}

pub fn json_reply(status: u16, body: &'static str) -> Handler {
    reply(move |_| {
        Response::builder().status(status).header("content-type", "application/json").body(Body::from(body)).unwrap()
    })
}

/// The SSE above, in two chunks split mid-event, with a pause between them.
pub fn sse_handler() -> Handler {
    Arc::new(|_| {
        Box::pin(async {
            let chunks = futures_util::stream::unfold(0u8, |i| async move {
                match i {
                    0 => Some((Ok::<_, std::io::Error>(Bytes::from(&SSE[..50])), 1)),
                    1 => {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        Some((Ok(Bytes::from(&SSE[50..])), 2))
                    }
                    _ => None,
                }
            });
            Response::builder().header("content-type", "text/event-stream").body(Body::from_stream(chunks)).unwrap()
        })
    })
}

/// A port nothing listens on.
pub async fn dead_base() -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    drop(l);
    format!("http://{addr}")
}

// ---------------------------------------------------------------------------------------
// App, runs and requests

pub fn llm_app(db: PgPool, base: &str) -> TestApp {
    let proxy = LlmProxy::new(KEY.to_string(), url::Url::parse(base).unwrap(), default_prices()).unwrap();
    app_custom(db, move |s| {
        s.agent_ledger_token = Some(Arc::from(LEDGER));
        s.llm = Some(Arc::new(proxy));
        s.oidc = Some(Arc::new(oidc::verifier(oidc::FakeJwks::new(oidc::jwks(&[key1()])))));
    })
}

/// A run with an open session: (row id, run token).
pub async fn make_run(db: &PgPool, cap: f64) -> (i64, String) {
    make_run_for(db, cap, 1).await
}

pub async fn make_run_for(db: &PgPool, cap: f64, issue: i32) -> (i64, String) {
    let token = hex::encode(uuid::Uuid::new_v4().as_bytes()) + &hex::encode(uuid::Uuid::new_v4().as_bytes());
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO agent_runs (issue_number, label, model, github_run_id, cap_usd, token_hash, token_expires_at,
                                 session_opened_at)
         VALUES ($1, 'agent:fix', 'claude-sonnet-5-5', 1, $2::float8, $3, now() + interval '3 hours', now())
         RETURNING id",
    )
    .bind(issue)
    .bind(cap)
    .bind(secret_hash(&token))
    .fetch_one(db)
    .await
    .unwrap();
    (id, token)
}

#[derive(Debug, PartialEq)]
pub struct Spend {
    pub usd: f64,
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_write: i64,
    pub requests: i32,
}

pub async fn spend(db: &PgPool, id: i64) -> Spend {
    let r: (f64, i64, i64, i64, i64, i32) = sqlx::query_as(
        "SELECT COALESCE(est_usd, 0)::float8, COALESCE(input_tokens, 0), COALESCE(output_tokens, 0),
                COALESCE(cache_read_tokens, 0), COALESCE(cache_write_tokens, 0), llm_requests
         FROM agent_runs WHERE id = $1",
    )
    .bind(id)
    .fetch_one(db)
    .await
    .unwrap();
    Spend { usd: r.0, input: r.1, output: r.2, cache_read: r.3, cache_write: r.4, requests: r.5 }
}

/// Waits until no metered call is in flight (settlement runs on a spawned task).
pub async fn settled(t: &TestApp) {
    for _ in 0..300 {
        if t.state.meter.in_flight().await == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("metered calls never settled");
}

pub fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 2e-6
}

pub enum Auth<'a> {
    Bearer(&'a str),
    XApiKey(&'a str),
    None,
}

pub fn llm_req(path: &str, auth: Auth, body: impl Into<Body>) -> Request<Body> {
    let mut b = Request::builder()
        .method("POST")
        .uri(format!("/api/agent/llm{path}"))
        .header("fly-client-ip", "203.0.113.7")
        .header("content-type", "application/json")
        .header("anthropic-version", "2023-06-01")
        .header("anthropic-beta", "claude-code-20250219, foo")
        .header("user-agent", "curl/8")
        .header("cookie", "cl_session=dummy-cookie")
        .header("x-forwarded-for", "dummy-xff");
    b = match auth {
        Auth::Bearer(t) => b.header("authorization", format!("Bearer {t}")),
        Auth::XApiKey(t) => b.header("x-api-key", t),
        Auth::None => b,
    };
    b.body(body.into()).unwrap()
}

pub async fn call(t: &TestApp, r: Request<Body>) -> (StatusCode, HeaderMap, String) {
    let resp = t.router.clone().oneshot(r).await.unwrap();
    let (status, headers) = (resp.status(), resp.headers().clone());
    let body = resp.into_body().collect().await.map(|b| b.to_bytes()).unwrap_or_default();
    (status, headers, String::from_utf8_lossy(&body).into_owned())
}
