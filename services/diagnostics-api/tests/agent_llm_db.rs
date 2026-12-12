//! Run sessions (GitHub OIDC -> run token) and the metered model proxy, against a real
//! Postgres and a fake upstream on localhost. Compiled only when `DATABASE_URL` is set.
#![cfg(has_db)]

mod common;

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
use common::oidc::{self as oidc, key1, mint};
use common::*;
use futures_util::StreamExt;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;

const LEDGER: &str = "ledger-token-0123456789-abcdefghijkl";
const KEY: &str = "fuelix-real-gateway-key-9f8e7d6c5b4a";
const BUDGET_BODY: &str =
    r#"{"type":"error","error":{"type":"rate_limit_error","message":"agent run budget reached"}}"#;

const SSE: &str = concat!(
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
const SSE_COST: f64 = 0.001323;

const SONNET_BODY: &str = r#"{"model":"claude-sonnet-5-5","max_tokens":1000}"#;
fn sonnet_reservation() -> f64 {
    ((SONNET_BODY.len() as f64 / 4.0) * 2.0 + 1000.0 * 10.0) / 1e6
}
const OPUS_BODY: &str = r#"{"model":"claude-opus-5-5"}"#;
/// opus with the default 32000 max_tokens: about $0.64.
fn opus_reservation() -> f64 {
    ((OPUS_BODY.len() as f64 / 4.0) * 4.0 + 32000.0 * 20.0) / 1e6
}

// ---------------------------------------------------------------------------------------
// Fake upstream

#[derive(Clone, Debug)]
struct Seen {
    path: String,
    headers: HeaderMap,
    body: Bytes,
}

type Reply = Pin<Box<dyn Future<Output = Response> + Send>>;
type Handler = Arc<dyn Fn(usize) -> Reply + Send + Sync>;

struct Upstream {
    base: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Upstream {
    fn count(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
    fn first(&self) -> Seen {
        self.seen.lock().unwrap()[0].clone()
    }
}

async fn upstream(handler: Handler) -> Upstream {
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

fn reply(f: impl Fn(usize) -> Response + Send + Sync + 'static) -> Handler {
    let f = Arc::new(f);
    Arc::new(move |i| {
        let f = f.clone();
        Box::pin(async move { f(i) })
    })
}

fn json_reply(status: u16, body: &'static str) -> Handler {
    reply(move |_| {
        Response::builder().status(status).header("content-type", "application/json").body(Body::from(body)).unwrap()
    })
}

/// The SSE above, in two chunks split mid-event, with a pause between them.
fn sse_handler() -> Handler {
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
async fn dead_base() -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    drop(l);
    format!("http://{addr}")
}

// ---------------------------------------------------------------------------------------
// App, runs and requests

fn llm_app(db: PgPool, base: &str) -> TestApp {
    let proxy = LlmProxy::new(KEY.to_string(), url::Url::parse(base).unwrap(), default_prices()).unwrap();
    app_custom(db, move |s| {
        s.agent_ledger_token = Some(Arc::from(LEDGER));
        s.llm = Some(Arc::new(proxy));
        s.oidc = Some(Arc::new(oidc::verifier(oidc::FakeJwks::new(oidc::jwks(&[key1()])))));
    })
}

/// A run with an open session: (row id, run token).
async fn make_run(db: &PgPool, cap: f64) -> (i64, String) {
    make_run_for(db, cap, 1).await
}

async fn make_run_for(db: &PgPool, cap: f64, issue: i32) -> (i64, String) {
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
struct Spend {
    usd: f64,
    input: i64,
    output: i64,
    cache_read: i64,
    cache_write: i64,
    requests: i32,
}

async fn spend(db: &PgPool, id: i64) -> Spend {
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
async fn settled(t: &TestApp) {
    for _ in 0..300 {
        if t.state.meter.in_flight().await == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("metered calls never settled");
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 2e-6
}

enum Auth<'a> {
    Bearer(&'a str),
    XApiKey(&'a str),
    None,
}

fn llm_req(path: &str, auth: Auth, body: impl Into<Body>) -> Request<Body> {
    let mut b = Request::builder()
        .method("POST")
        .uri(format!("/api/agent/llm{path}"))
        .header("fly-client-ip", "203.0.113.7")
        .header("content-type", "application/json")
        .header("anthropic-version", "2023-06-01")
        .header("anthropic-beta", "foo")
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

async fn call(t: &TestApp, r: Request<Body>) -> (StatusCode, HeaderMap, String) {
    let resp = t.router.clone().oneshot(r).await.unwrap();
    let (status, headers) = (resp.status(), resp.headers().clone());
    let body = resp.into_body().collect().await.map(|b| b.to_bytes()).unwrap_or_default();
    (status, headers, String::from_utf8_lossy(&body).into_owned())
}

// ---------------------------------------------------------------------------------------
// The proxy

#[sqlx::test]
async fn swaps_auth_streams_and_meters_from_usage_events_only(db: PgPool) {
    let up = upstream(sse_handler()).await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 5.0).await;
    let body = r#"{"model":"claude-sonnet-5-5","stream":true}"#;
    let (st, h, out) = call(&t, llm_req("/v1/messages?beta=true", Auth::Bearer(&token), body)).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(out, SSE);
    assert!(h["content-type"].to_str().unwrap().starts_with("text/event-stream"));
    let s = up.first();
    assert_eq!(s.path, "/v1/messages?beta=true");
    assert_eq!(s.headers["authorization"], format!("Bearer {KEY}").as_str());
    assert_eq!(s.headers["user-agent"], "claude-cli/agent-proxy");
    assert_eq!(s.headers["anthropic-version"], "2023-06-01");
    assert_eq!(s.headers["anthropic-beta"], "foo");
    assert_eq!(s.headers["content-type"], "application/json");
    for never in ["x-api-key", "cookie", "x-forwarded-for", "fly-client-ip"] {
        assert!(s.headers.get(never).is_none(), "{never} forwarded");
    }
    let all = format!("{:?}", s.headers);
    assert!(!all.contains(&token) && !all.contains("dummy"), "{all}");
    assert_eq!(s.body, body.as_bytes());
    settled(&t).await;
    let sp = spend(&db, id).await;
    assert!(close(sp.usd, SSE_COST), "{sp:?}");
    assert_eq!((sp.input, sp.output, sp.cache_read, sp.cache_write, sp.requests), (378, 54, 20, 10, 1));
}

#[sqlx::test]
async fn the_run_token_is_also_accepted_as_x_api_key(db: PgPool) {
    let up = upstream(sse_handler()).await;
    let t = llm_app(db.clone(), &up.base);
    let (_, token) = make_run(&db, 5.0).await;
    let (st, _, _) = call(&t, llm_req("/v1/messages", Auth::XApiKey(&token), SONNET_BODY)).await;
    assert_eq!(st, StatusCode::OK);
    assert!(up.first().headers.get("x-api-key").is_none());
}

#[sqlx::test]
async fn count_tokens_is_forwarded_with_its_query_but_not_metered(db: PgPool) {
    let up = upstream(json_reply(200, r#"{"input_tokens":5000000}"#)).await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 5.0).await;
    let (st, _, out) =
        call(&t, llm_req("/v1/messages/count_tokens?beta=true&x=1", Auth::Bearer(&token), SONNET_BODY)).await;
    assert_eq!((st, out.as_str()), (StatusCode::OK, r#"{"input_tokens":5000000}"#));
    assert_eq!(up.first().path, "/v1/messages/count_tokens?beta=true&x=1");
    settled(&t).await;
    assert_eq!(
        spend(&db, id).await,
        Spend { usd: 0.0, input: 0, output: 0, cache_read: 0, cache_write: 0, requests: 0 }
    );
}

#[sqlx::test]
async fn only_the_two_paths_exist_and_nothing_else_reaches_upstream(db: PgPool) {
    let up = upstream(sse_handler()).await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 5.0).await;
    for path in [
        "",
        "/",
        "/v1",
        "/v1//messages",
        "/v1/messages/",
        "/v1/./messages",
        "/v1/%2e/messages",
        "/v1/models",
        "/v1/messages%2fcount_tokens",
        "/v1/messages/count_tokens/",
        "/V1/messages",
        "/v1/messages/batches",
        "/v1/complete",
    ] {
        let (st, _, out) = call(&t, llm_req(path, Auth::Bearer(&token), SONNET_BODY)).await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{path}");
        assert!(out.contains("not_found_error"), "{path}: {out}");
    }
    for method in ["GET", "PUT", "DELETE"] {
        let r = Request::builder()
            .method(method)
            .uri("/api/agent/llm/v1/messages")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        assert_eq!(call(&t, r).await.0, StatusCode::NOT_FOUND, "{method}");
    }
    assert_eq!(up.count(), 0);
    settled(&t).await;
    assert_eq!(spend(&db, id).await.requests, 0);
}

#[sqlx::test]
async fn the_cap_refuses_without_contacting_upstream(db: PgPool) {
    let big = r#"{"id":"m","model":"claude-opus-5-5","usage":{"input_tokens":1000000,"output_tokens":0}}"#;
    let up = upstream(json_reply(200, big)).await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 1.0).await;
    let (st, _, out) = call(&t, llm_req("/v1/messages", Auth::Bearer(&token), OPUS_BODY)).await;
    assert_eq!((st, out.as_str()), (StatusCode::OK, big));
    settled(&t).await;
    assert!(close(spend(&db, id).await.usd, 4.0));
    let (st, h, out) = call(&t, llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(out, BUDGET_BODY);
    assert_eq!(h["content-type"], "application/json");
    // count_tokens is refused too once the run is over its cap.
    let (st, _, _) = call(&t, llm_req("/v1/messages/count_tokens", Auth::Bearer(&token), SONNET_BODY)).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(up.count(), 1);
}

#[sqlx::test]
async fn the_monthly_cap_counts_every_run_and_in_flight_reservations(db: PgPool) {
    let up =
        upstream(json_reply(200, r#"{"model":"claude-opus-5-5","usage":{"input_tokens":1,"output_tokens":1}}"#)).await;
    let mut t = llm_app(db.clone(), &up.base);
    t.state.agent_monthly_cap_usd = 5.0;
    let t = TestApp { router: cliplite_diagnostics_api::router(t.state.clone()), ..t };
    let (_, token) = make_run(&db, 20.0).await;
    // Another run this month already spent 4.5: 4.5 + 0.64 > 5.
    sqlx::query("INSERT INTO agent_runs (issue_number, label, model, est_usd) VALUES (2, 'agent:fix', 'm', 4.5)")
        .execute(&db)
        .await
        .unwrap();
    let (st, _, out) = call(&t, llm_req("/v1/messages", Auth::Bearer(&token), OPUS_BODY)).await;
    assert_eq!((st, out.as_str()), (StatusCode::TOO_MANY_REQUESTS, BUDGET_BODY));
    // A cheap call still fits.
    let (st, _, _) = call(&t, llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await;
    assert_eq!(st, StatusCode::OK);
    // Last month's spend does not count.
    sqlx::query(
        "UPDATE agent_runs SET started_at = date_trunc('month', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'
                                            - interval '1 hour'
         WHERE est_usd = 4.5",
    )
    .execute(&db)
    .await
    .unwrap();
    settled(&t).await;
    let (st, _, _) = call(&t, llm_req("/v1/messages", Auth::Bearer(&token), OPUS_BODY)).await;
    assert_eq!(st, StatusCode::OK);
}

#[sqlx::test]
async fn concurrent_requests_reservations_stop_the_second(db: PgPool) {
    let slow: Handler = Arc::new(|_| {
        Box::pin(async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            Response::builder()
                .header("content-type", "application/json")
                .body(Body::from(r#"{"model":"claude-opus-5-5","usage":{"input_tokens":1,"output_tokens":1}}"#))
                .unwrap()
        })
    });
    let up = upstream(slow).await;
    let t = llm_app(db.clone(), &up.base);
    // Cap 1 fits one opus reservation (about 0.64), not two.
    assert!(opus_reservation() < 1.0 && 2.0 * opus_reservation() > 1.0);
    let (_, token) = make_run(&db, 1.0).await;
    let a = {
        let (t, token) = (t.router.clone(), token.clone());
        tokio::spawn(async move { t.oneshot(llm_req("/v1/messages", Auth::Bearer(&token), OPUS_BODY)).await })
    };
    // The first is admitted (and waiting on the gateway) before the second arrives.
    for _ in 0..300 {
        if up.count() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(up.count(), 1);
    let (b, _, out) = call(&t, llm_req("/v1/messages", Auth::Bearer(&token), OPUS_BODY)).await;
    assert_eq!((b, out.as_str()), (StatusCode::TOO_MANY_REQUESTS, BUDGET_BODY));
    let a = a.await.unwrap().unwrap();
    assert_eq!(a.status(), StatusCode::OK);
    a.into_body().collect().await.unwrap();
    assert_eq!(up.count(), 1);
    // Once the first settles its reservation is released and a new request fits.
    settled(&t).await;
    let (c, _, _) = call(&t, llm_req("/v1/messages", Auth::Bearer(&token), OPUS_BODY)).await;
    assert_eq!(c, StatusCode::OK);
}

#[sqlx::test]
async fn an_abort_before_upstream_headers_charges_the_reservation_and_releases_it(db: PgPool) {
    let handler: Handler = Arc::new(|i| {
        Box::pin(async move {
            if i == 0 {
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
            Response::builder()
                .header("content-type", "application/json")
                .body(Body::from(r#"{"model":"claude-sonnet-5-5","usage":{"input_tokens":1,"output_tokens":1}}"#))
                .unwrap()
        })
    });
    let up = upstream(handler).await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, sonnet_reservation() * 2.5).await;
    let pending = {
        let (r, token) = (t.router.clone(), token.clone());
        tokio::spawn(async move { r.oneshot(llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(up.count(), 1, "the request reached upstream");
    pending.abort(); // the client goes away before any response header
    let _ = pending.await;
    settled(&t).await;
    let sp = spend(&db, id).await;
    assert!(sp.usd >= sonnet_reservation() - 1e-6, "{sp:?} < {}", sonnet_reservation());
    assert_eq!(sp.requests, 1);
    // Had the reservation leaked, 3 x reservation > cap and this would be 429.
    let (st, _, _) = call(&t, llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await;
    assert_eq!(st, StatusCode::OK);
}

#[sqlx::test]
async fn an_abort_after_message_start_charges_at_least_the_reservation(db: PgPool) {
    let start = SSE[..SSE.find("event: content_block_delta").unwrap()].to_string();
    let handler: Handler = Arc::new(move |_| {
        let start = start.clone();
        Box::pin(async move {
            let s = futures_util::stream::iter([Ok::<_, std::io::Error>(Bytes::from(start))])
                .chain(futures_util::stream::pending());
            Response::builder().header("content-type", "text/event-stream").body(Body::from_stream(s)).unwrap()
        })
    });
    let up = upstream(handler).await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 5.0).await;
    let resp = t.router.clone().oneshot(llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut body = resp.into_body();
    let first = body.frame().await.unwrap().unwrap();
    assert!(first.data_ref().is_some());
    drop(body); // the client disconnects mid-stream
    settled(&t).await;
    let sp = spend(&db, id).await;
    assert!(sp.usd >= sonnet_reservation() - 1e-6, "{sp:?}");
    assert_eq!((sp.input, sp.requests), (378, 1), "usage seen so far is recorded");
}

#[sqlx::test]
async fn an_upstream_reset_mid_stream_charges_the_reservation(db: PgPool) {
    let handler: Handler = Arc::new(|_| {
        Box::pin(async {
            let s = futures_util::stream::iter([
                Ok(Bytes::from_static(b"event: ping\ndata: {\"type\":\"ping\"}\n\n")),
                Err(std::io::Error::other("reset")),
            ]);
            Response::builder().header("content-type", "text/event-stream").body(Body::from_stream(s)).unwrap()
        })
    });
    let up = upstream(handler).await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 5.0).await;
    let _ = call(&t, llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await;
    settled(&t).await;
    assert!(close(spend(&db, id).await.usd, sonnet_reservation()), "{:?}", spend(&db, id).await);
}

#[sqlx::test]
async fn a_refused_connection_is_free_and_releases_the_reservation(db: PgPool) {
    let t = llm_app(db.clone(), &dead_base().await);
    let (id, token) = make_run(&db, sonnet_reservation() * 1.5).await;
    for _ in 0..2 {
        let (st, _, out) = call(&t, llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await;
        assert_eq!(st, StatusCode::BAD_GATEWAY, "{out}");
        assert!(!out.contains(KEY));
    }
    settled(&t).await;
    assert_eq!(
        spend(&db, id).await,
        Spend { usd: 0.0, input: 0, output: 0, cache_read: 0, cache_write: 0, requests: 0 }
    );
}

#[sqlx::test]
async fn json_responses_settle_by_the_task_6_rules(db: PgPool) {
    // 2xx without usage: the reservation.
    let up = upstream(json_reply(200, "not json")).await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 5.0).await;
    call(&t, llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await;
    settled(&t).await;
    assert!(close(spend(&db, id).await.usd, sonnet_reservation()));
    // Non-2xx with usage: counted (haiku from the response model).
    let up = upstream(json_reply(
        529,
        r#"{"type":"error","model":"claude-haiku-5-5","usage":{"input_tokens":1000000,"output_tokens":2}}"#,
    ))
    .await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 5.0).await;
    let (st, _, out) = call(&t, llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await;
    assert_eq!(st.as_u16(), 529);
    assert!(out.contains(r#""type":"error""#));
    settled(&t).await;
    let sp = spend(&db, id).await;
    assert!(close(sp.usd, 0.1 + 2.0 * 0.5 / 1e6), "{sp:?}");
    assert_eq!(sp.input, 1_000_000);
    // Non-2xx without usage: an upstream rejection, free.
    let up = upstream(json_reply(400, r#"{"type":"error","error":{"type":"invalid_request_error"}}"#)).await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 5.0).await;
    assert_eq!(call(&t, llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await.0, StatusCode::BAD_REQUEST);
    settled(&t).await;
    assert_eq!(spend(&db, id).await.usd, 0.0);
}

#[sqlx::test]
async fn the_response_model_is_priced_after_normalisation(db: PgPool) {
    let body = r#"{"model":"claude-haiku-5-5@default","usage":{"input_tokens":1000000,"output_tokens":0}}"#;
    let up = upstream(json_reply(200, body)).await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 5.0).await;
    call(&t, llm_req("/v1/messages", Auth::Bearer(&token), r#"{"model":"claude-haiku-5-5","max_tokens":10}"#)).await;
    settled(&t).await;
    assert!(close(spend(&db, id).await.usd, 0.1));
}

#[sqlx::test]
async fn an_unpriced_request_model_is_refused_before_upstream(db: PgPool) {
    let up = upstream(sse_handler()).await;
    let t = llm_app(db.clone(), &up.base);
    let (_, token) = make_run(&db, 5.0).await;
    for body in [r#"{"model":"claude-opus-4-1"}"#, r#"{"model":"mystery"}"#, "{}", "not json"] {
        let (st, _, out) = call(&t, llm_req("/v1/messages", Auth::Bearer(&token), body)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
        assert!(out.contains("invalid_request_error"), "{out}");
    }
    // Dated and @-suffixed ids of priced models are fine.
    let ok = r#"{"model":"claude-sonnet-5-5-20261201","max_tokens":10}"#;
    assert_eq!(call(&t, llm_req("/v1/messages", Auth::Bearer(&token), ok)).await.0, StatusCode::OK);
    assert_eq!(up.count(), 1);
}

#[sqlx::test]
async fn a_body_over_32_mib_is_413_without_contacting_upstream(db: PgPool) {
    let up = upstream(sse_handler()).await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 5.0).await;
    let (st, _, out) = call(&t, llm_req("/v1/messages", Auth::Bearer(&token), vec![b' '; 33 * 1024 * 1024])).await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(out.contains("request_too_large"), "{out}");
    assert_eq!(up.count(), 0);
    settled(&t).await;
    assert_eq!(spend(&db, id).await.requests, 0);
}

#[sqlx::test]
async fn run_tokens_only_work_while_the_run_is_open(db: PgPool) {
    let up = upstream(sse_handler()).await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 5.0).await;
    let ok = |tok: &str| llm_req("/v1/messages", Auth::Bearer(tok), SONNET_BODY);
    assert_eq!(call(&t, ok(&token)).await.0, StatusCode::OK);
    for bad in ["", "wrong", &token[..token.len() - 1], LEDGER, KEY] {
        let (st, _, out) = call(&t, ok(bad)).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "{bad}");
        assert!(out.contains("authentication_error"), "{out}");
    }
    assert_eq!(call(&t, llm_req("/v1/messages", Auth::None, SONNET_BODY)).await.0, StatusCode::UNAUTHORIZED);
    // The run token is not a ledger token.
    let (st, _, _) = send(&t.router, bearer_req("GET", "/api/agent/budget", &token, None)).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    // Expired.
    sqlx::query("UPDATE agent_runs SET token_expires_at = now() - interval '1 second' WHERE id = $1")
        .bind(id)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(call(&t, ok(&token)).await.0, StatusCode::UNAUTHORIZED);
    // Finished (the finish route itself revokes; here the column alone must be enough).
    let (_, token2) = make_run(&db, 5.0).await;
    sqlx::query("UPDATE agent_runs SET finished_at = now() WHERE token_hash = $1")
        .bind(secret_hash(&token2))
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(call(&t, ok(&token2)).await.0, StatusCode::UNAUTHORIZED);
    // Only the hash is stored.
    let stored: Vec<String> = sqlx::query_scalar("SELECT token_hash FROM agent_runs WHERE token_hash IS NOT NULL")
        .fetch_all(&db)
        .await
        .unwrap();
    assert!(stored.iter().all(|h| h.len() == 64 && *h != token && *h != token2));
}

#[sqlx::test]
async fn llm_routes_are_404_without_the_gateway_key(db: PgPool) {
    let up = upstream(sse_handler()).await;
    let mut t = llm_app(db.clone(), &up.base);
    t.state.llm = None;
    let t = TestApp { router: cliplite_diagnostics_api::router(t.state.clone()), ..t };
    let (_, token) = make_run(&db, 5.0).await;
    for path in ["/v1/messages", "/v1/messages/count_tokens", "/v1/models"] {
        assert_eq!(call(&t, llm_req(path, Auth::Bearer(&token), SONNET_BODY)).await.0, StatusCode::NOT_FOUND);
    }
    assert_eq!(up.count(), 0);
}

/// A tracing writer that keeps everything written to it.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[sqlx::test]
async fn the_gateway_key_never_appears_in_responses_or_logs(db: PgPool) {
    let logs = Captured::default();
    let w = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || w.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let mut seen = String::new();
    let mut record = |(st, h, out): (StatusCode, HeaderMap, String)| {
        seen.push_str(&format!("{st} {h:?} {out}\n"));
    };
    let (_, token) = make_run(&db, 5.0).await;
    // Success, an upstream error, a stream reset, a refused connection, and every refusal.
    for handler in [sse_handler(), json_reply(500, r#"{"type":"error","error":{"type":"api_error"}}"#)] {
        let up = upstream(handler).await;
        let t = llm_app(db.clone(), &up.base);
        record(call(&t, llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await);
        settled(&t).await;
    }
    let t = llm_app(db.clone(), &dead_base().await);
    record(call(&t, llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await);
    record(call(&t, llm_req("/v1/messages/count_tokens", Auth::Bearer(&token), SONNET_BODY)).await);
    record(call(&t, llm_req("/v1/messages", Auth::Bearer("wrong"), SONNET_BODY)).await);
    record(call(&t, llm_req("/v1/models", Auth::Bearer(&token), SONNET_BODY)).await);
    record(call(&t, llm_req("/v1/messages", Auth::Bearer(&token), "{}")).await);
    record(call(&t, llm_req("/v1/messages", Auth::Bearer(&token), vec![b' '; 33 * 1024 * 1024])).await);
    settled(&t).await;
    assert!(!seen.contains(KEY), "{seen}");
    let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(logs.contains("upstream request failed"), "the capture works: {logs}");
    assert!(!logs.contains(KEY), "{logs}");
    assert!(!logs.contains(&token), "{logs}");
    assert!(!format!("{:?}", t.state.llm).contains(KEY));
}

// ---------------------------------------------------------------------------------------
// Sessions, evidence and finish

fn bearer_req(method: &str, uri: &str, token: &str, body: Option<Value>) -> Request<Body> {
    let b = Request::builder()
        .method(method)
        .uri(uri)
        .header("fly-client-ip", "203.0.113.7")
        .header("authorization", format!("Bearer {token}"));
    match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    }
}

fn session_req(id: i64, oidc_token: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(format!("/api/agent/runs/{id}/session"))
        .header("fly-client-ip", "203.0.113.7")
        .header("content-type", "application/json")
        .body(Body::from(json!({ "oidc_token": oidc_token }).to_string()))
        .unwrap()
}

async fn open_run(t: &TestApp, issue: i32, github_run_id: i64) -> i64 {
    let body = json!({"issue_number": issue, "label": "agent:fix", "model": "claude-sonnet-5-5",
                      "github_run_id": github_run_id});
    let (st, v, _) = send(&t.router, bearer_req("POST", "/api/agent/runs", LEDGER, Some(body))).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    v["id"].as_i64().unwrap()
}

async fn link_issue(db: &PgPool, n: i32) {
    sqlx::query("UPDATE groups SET issue_url = $1")
        .bind(format!("https://github.com/ElvisOkereke/ClipLite/issues/{n}"))
        .execute(db)
        .await
        .unwrap();
}

/// Uploads and completes one current-consent report.
async fn upload(t: &TestApp) {
    let i = Install::new();
    let mut m = manifest(&i.id);
    m.consent_version = Some(2);
    let mut bm = m.clone();
    bm.install_id = String::new();
    let bundle = zip(&[("manifest.json", &serde_json::to_vec(&bm).unwrap()), ("logs/app.log", b"INFO ok\n")]);
    let body = create_body(&m, bundle.len() as u64, &i.hash());
    let (st, v, _) = send(&t.router, req("POST", cliplite_diag::PATH_REPORTS, Some(&i.secret), Some(body))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let id = v["report_id"].as_str().unwrap().to_string();
    t.storage.upload_presigned(v["upload_url"].as_str().unwrap(), &bundle).unwrap();
    let (st, _, _) =
        send(&t.router, req("POST", &cliplite_diag::complete_path(&id), Some(&i.secret), Some(json!({})))).await;
    assert_eq!(st, StatusCode::OK);
}

#[sqlx::test]
async fn an_oidc_token_opens_one_session_whose_token_reads_evidence(db: PgPool) {
    let up = upstream(sse_handler()).await;
    let t = llm_app(db.clone(), &up.base);
    upload(&t).await;
    link_issue(&db, 42).await;
    let id = open_run(&t, 42, 777).await;
    let (st, v, _) = send(&t.router, session_req(id, &mint(key1(), &oidc::claims(777)))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let token = v["run_token"].as_str().unwrap().to_string();
    assert_eq!(token.len(), 43, "32 bytes, base64url without padding");
    assert!(token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
    let (hash, expiry_ok): (String, bool) = sqlx::query_as(
        "SELECT token_hash, token_expires_at <= started_at + interval '3 hours'
                         AND token_expires_at > now() + interval '2 hours 59 minutes'
         FROM agent_runs WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(hash, secret_hash(&token));
    assert!(expiry_ok);
    // The run token reads its own run's evidence, same shape as before.
    let (st, v, _) = send(&t.router, bearer_req("GET", &format!("/api/agent/runs/{id}/evidence"), &token, None)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!((v["issue_number"].as_i64(), v["untrusted"].as_bool()), (Some(42), Some(true)));
    assert_eq!(v["reports"][0]["log_tail"], json!(["INFO ok"]));
    // And calls the model.
    assert_eq!(call(&t, llm_req("/v1/messages", Auth::XApiKey(&token), SONNET_BODY)).await.0, StatusCode::OK);
    // One session per run, even with a fresh valid OIDC token.
    let (st, _, _) = send(&t.router, session_req(id, &mint(key1(), &oidc::claims(777)))).await;
    assert_eq!(st, StatusCode::CONFLICT);
}

#[sqlx::test]
async fn sessions_are_refused_for_mismatched_finished_or_expired_runs(db: PgPool) {
    let t = llm_app(db.clone(), &dead_base().await);
    // Wrong run_id.
    let id = open_run(&t, 1, 100).await;
    assert_eq!(send(&t.router, session_req(id, &mint(key1(), &oidc::claims(101)))).await.0, StatusCode::FORBIDDEN);
    // Finished.
    let fin = json!({"outcome": "blocked"});
    let (st, _, _) =
        send(&t.router, bearer_req("POST", &format!("/api/agent/runs/{id}/finish"), LEDGER, Some(fin))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(send(&t.router, session_req(id, &mint(key1(), &oidc::claims(100)))).await.0, StatusCode::FORBIDDEN);
    // Older than 3 h.
    let id = open_run(&t, 1, 200).await;
    sqlx::query("UPDATE agent_runs SET started_at = now() - interval '3 hours 1 minute' WHERE id = $1")
        .bind(id)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(send(&t.router, session_req(id, &mint(key1(), &oidc::claims(200)))).await.0, StatusCode::FORBIDDEN);
    // A row opened before sessions existed (no github_run_id).
    let legacy: i64 = sqlx::query_scalar(
        "INSERT INTO agent_runs (issue_number, label, model) VALUES (1, 'agent:fix', 'm') RETURNING id",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(send(&t.router, session_req(legacy, &mint(key1(), &oidc::claims(1)))).await.0, StatusCode::FORBIDDEN);
    // Unknown run, and an OIDC token that fails verification.
    let id = open_run(&t, 1, 300).await;
    assert_eq!(
        send(&t.router, session_req(id + 1000, &mint(key1(), &oidc::claims(300)))).await.0,
        StatusCode::NOT_FOUND
    );
    let mut bad = oidc::claims(300);
    bad["environment"] = json!("production");
    assert_eq!(send(&t.router, session_req(id, &mint(key1(), &bad))).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(send(&t.router, session_req(id, "garbage")).await.0, StatusCode::UNAUTHORIZED);
    // None of the refusals opened a session.
    let open: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_runs WHERE token_hash IS NOT NULL")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(open, 0);
}

#[sqlx::test]
async fn a_run_token_cannot_read_another_runs_evidence(db: PgPool) {
    let t = llm_app(db.clone(), &dead_base().await);
    upload(&t).await;
    link_issue(&db, 7).await;
    let (a, token_a) = make_run_for(&db, 5.0, 7).await;
    let (b, token_b) = make_run_for(&db, 5.0, 7).await;
    let ev = |id: i64, tok: &str| bearer_req("GET", &format!("/api/agent/runs/{id}/evidence"), tok, None);
    assert_eq!(send(&t.router, ev(a, &token_a)).await.0, StatusCode::OK);
    assert_eq!(send(&t.router, ev(b, &token_b)).await.0, StatusCode::OK);
    assert_eq!(send(&t.router, ev(b, &token_a)).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(send(&t.router, ev(a, &token_b)).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(send(&t.router, ev(a, LEDGER)).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(send(&t.router, ev(a + 1000, &token_a)).await.0, StatusCode::UNAUTHORIZED);
    // x-api-key works here too.
    let r = Request::builder()
        .uri(format!("/api/agent/runs/{a}/evidence"))
        .header("fly-client-ip", "203.0.113.7")
        .header("x-api-key", &token_a)
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&t.router, r).await.0, StatusCode::OK);
}

#[sqlx::test]
async fn finish_ignores_reported_costs_and_revokes_the_run_token(db: PgPool) {
    let up = upstream(sse_handler()).await;
    let t = llm_app(db.clone(), &up.base);
    upload(&t).await;
    link_issue(&db, 3).await;
    let (id, token) = make_run_for(&db, 5.0, 3).await;
    assert_eq!(call(&t, llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await.0, StatusCode::OK);
    settled(&t).await;
    let before = spend(&db, id).await;
    let fin = json!({"input_tokens": 1, "output_tokens": 2, "cache_read_tokens": 3, "cache_write_tokens": 4,
                     "est_usd": 0.0, "outcome": "pr", "pr_url": "https://github.com/o/r/pull/9"});
    let (st, _, _) =
        send(&t.router, bearer_req("POST", &format!("/api/agent/runs/{id}/finish"), LEDGER, Some(fin))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(spend(&db, id).await, before, "the server's meter is authoritative");
    let (outcome, pr): (String, String) =
        sqlx::query_as("SELECT outcome, pr_url FROM agent_runs WHERE id = $1").bind(id).fetch_one(&db).await.unwrap();
    assert_eq!((outcome.as_str(), pr.as_str()), ("pr", "https://github.com/o/r/pull/9"));
    assert_eq!(call(&t, llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await.0, StatusCode::UNAUTHORIZED);
    let ev = bearer_req("GET", &format!("/api/agent/runs/{id}/evidence"), &token, None);
    assert_eq!(send(&t.router, ev).await.0, StatusCode::UNAUTHORIZED);
}
