//! Run sessions (GitHub OIDC -> run token) and the metered model proxy, against a real
//! Postgres and a fake upstream on localhost. Compiled only when `DATABASE_URL` is set.
#![cfg(has_db)]

mod common;
mod llm_support;

use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{Request, StatusCode};
use axum::response::Response;
use cliplite_diagnostics_api::auth::secret_hash;
use common::oidc::{self as oidc, key1, mint};
use common::*;
use futures_util::StreamExt;
use http_body_util::BodyExt;
use llm_support::*;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;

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
    assert_eq!(s.headers["anthropic-beta"], "claude-code-20250219", "an unlisted beta is dropped");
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
    wait_for(&up, 1).await;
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
        // No settled() wait: the reply must already have released the reservation.
        let reserved: f64 = sqlx::query_scalar("SELECT reserved_usd::float8 FROM agent_runs WHERE id = $1")
            .bind(id)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(reserved, 0.0, "reservation still held when the 502 was returned");
    }
    settled(&t).await;
    assert_eq!(
        spend(&db, id).await,
        Spend { usd: 0.0, input: 0, output: 0, cache_read: 0, cache_write: 0, requests: 0 }
    );
}

#[sqlx::test]
async fn a_client_leaving_mid_settlement_still_releases_the_reservation(db: PgPool) {
    // Make the release slow, so the handler can be dropped while it waits for the database.
    sqlx::query(
        "CREATE FUNCTION slow_release() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF NEW.reserved_usd < OLD.reserved_usd THEN PERFORM pg_sleep(1.5); END IF;
             RETURN NEW;
         END $$",
    )
    .execute(&db)
    .await
    .unwrap();
    sqlx::query("CREATE TRIGGER slow_release BEFORE UPDATE ON agent_runs FOR EACH ROW EXECUTE FUNCTION slow_release()")
        .execute(&db)
        .await
        .unwrap();
    let t = llm_app(db.clone(), &dead_base().await);
    let (id, token) = make_run(&db, 5.0).await;
    let pending = spawn_call(&t, "/v1/messages", &token, Body::from(SONNET_BODY));
    // Wait until the release is under way (asleep in the trigger), then drop the handler.
    let mut sleeping = false;
    for _ in 0..500 {
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND wait_event = 'PgSleep'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        if n > 0 {
            sleeping = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(sleeping, "the release never started");
    pending.abort();
    let _ = pending.await;
    settled(&t).await;
    let reserved: f64 = sqlx::query_scalar("SELECT reserved_usd::float8 FROM agent_runs WHERE id = $1")
        .bind(id)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(reserved, 0.0, "the reservation leaked when the client left mid-settlement");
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
        r#"{"type":"error","model":"claude-haiku-5-5","usage":{"input_tokens":50000,"output_tokens":2}}"#,
    ))
    .await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 5.0).await;
    let (st, _, out) = call(&t, llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await;
    assert_eq!(st.as_u16(), 529);
    assert!(out.contains(r#""type":"error""#));
    settled(&t).await;
    let sp = spend(&db, id).await;
    assert!(close(sp.usd, 0.005 + 2.0 * 0.5 / 1e6), "{sp:?}");
    assert_eq!(sp.input, 50_000);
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
    let body = r#"{"model":"claude-haiku-5-5@default","usage":{"input_tokens":50000,"output_tokens":0}}"#;
    let up = upstream(json_reply(200, body)).await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 5.0).await;
    call(&t, llm_req("/v1/messages", Auth::Bearer(&token), r#"{"model":"claude-haiku-5-5","max_tokens":10}"#)).await;
    settled(&t).await;
    assert!(close(spend(&db, id).await.usd, 0.005));
}

#[sqlx::test]
async fn haiku_above_100k_context_tokens_is_priced_at_its_long_context_tier(db: PgPool) {
    // 60K input + 30K cache read + 20K cache write = 110K > 100K: every rate is the tier's.
    let body = r#"{"model":"claude-haiku-5-5","usage":{"input_tokens":60000,"output_tokens":1000,
                   "cache_read_input_tokens":30000,"cache_creation_input_tokens":20000}}"#;
    let up = upstream(json_reply(200, body)).await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 5.0).await;
    call(&t, llm_req("/v1/messages", Auth::Bearer(&token), r#"{"model":"claude-haiku-5-5","max_tokens":10}"#)).await;
    settled(&t).await;
    let tier = (60_000.0 * 0.5 + 1_000.0 * 2.5 + 30_000.0 * 0.05 + 20_000.0 * 0.625) / 1e6;
    let sp = spend(&db, id).await;
    assert!(close(sp.usd, tier), "{sp:?} vs {tier}");
}

#[sqlx::test]
async fn each_unbounded_request_shape_is_refused_with_its_field_named(db: PgPool) {
    let up = upstream(sse_handler()).await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 5.0).await;
    let msg = |block: Value| json!({"model": "claude-sonnet-5-5", "max_tokens": 10, "messages": [{"role": "user", "content": [block]}]});
    let top = |k: &str, v: Value| {
        let mut b = json!({"model": "claude-sonnet-5-5", "max_tokens": 10, "messages": []});
        b[k] = v;
        b
    };
    let cases = [
        (top("speed", json!("fast")), "speed"),
        (
            top("tools", json!([{"name": "Bash"}, {"type": "web_search_20250305", "name": "web_search"}])),
            "tools[1].type=web_search_20250305",
        ),
        (top("tools", json!([{"type": "advisor_20260301", "name": "advisor"}])), "tools[0].type=advisor_20260301"),
        (top("mcp_servers", json!([{"type": "url", "url": "https://x.example", "name": "x"}])), "mcp_servers"),
        (
            msg(
                json!({"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "AA=="}}),
            ),
            "messages[0].content[0].type=document",
        ),
        (
            msg(json!({"type": "image", "source": {"type": "url", "url": "https://x.example/a.png"}})),
            "messages[0].content[0].source.type=url",
        ),
        (
            msg(json!({"type": "image", "source": {"type": "file", "file_id": "file_1"}})),
            "messages[0].content[0].source.type=file",
        ),
        (msg(json!({"type": "text", "text": "x", "file_id": "file_1"})), "messages[0].content[0].file_id"),
        (
            msg(json!({"type": "text", "text": "x", "cache_control": {"type": "ephemeral", "ttl": "1h"}})),
            "messages[0].content[0].cache_control.ttl=1h",
        ),
    ];
    for (body, field) in cases {
        let (st, _, out) = call(&t, llm_req("/v1/messages", Auth::Bearer(&token), body.to_string())).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{field}");
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["error"]["type"], "invalid_request_error");
        assert!(v["error"]["message"].as_str().unwrap().ends_with(field), "{out}");
    }
    assert_eq!(up.count(), 0);
    settled(&t).await;
    assert_eq!(spend(&db, id).await.requests, 0);
    // Claude Code's ordinary shape (custom tools, 5-minute cache, base64 image) passes.
    let ok = json!({"model": "claude-sonnet-5-5", "max_tokens": 10,
        "tools": [{"name": "Bash", "input_schema": {"type": "object"}}],
        "messages": [{"role": "user", "content": [
            {"type": "text", "text": "hi", "cache_control": {"type": "ephemeral"}},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AA=="}}]}]});
    assert_eq!(call(&t, llm_req("/v1/messages", Auth::Bearer(&token), ok.to_string())).await.0, StatusCode::OK);
}

#[sqlx::test]
async fn unlisted_betas_are_dropped_before_the_gateway(db: PgPool) {
    let up = upstream(sse_handler()).await;
    let t = llm_app(db.clone(), &up.base);
    let (_, token) = make_run(&db, 5.0).await;
    let mut r = llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY);
    r.headers_mut().insert(
        "anthropic-beta",
        "claude-code-20250219, context-1m-2025-08-07,compact-2026-01-12,interleaved-thinking-2025-05-14,x-unknown"
            .parse()
            .unwrap(),
    );
    assert_eq!(call(&t, r).await.0, StatusCode::OK);
    assert_eq!(up.first().headers["anthropic-beta"], "claude-code-20250219,interleaved-thinking-2025-05-14");
    let mut r = llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY);
    r.headers_mut().insert("anthropic-beta", "mcp-client-2025-04-04, files-api-2025-04-14".parse().unwrap());
    assert_eq!(call(&t, r).await.0, StatusCode::OK);
    assert!(up.seen.lock().unwrap()[1].headers.get("anthropic-beta").is_none());
}

/// An upstream that receives requests and never answers.
fn hanging() -> Handler {
    Arc::new(|_| Box::pin(std::future::pending()))
}

async fn wait_for(up: &Upstream, n: usize) {
    for _ in 0..500 {
        if up.count() >= n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("upstream saw {} of {n} requests", up.count());
}

#[sqlx::test]
async fn reservations_are_persisted_before_forwarding_and_survive_a_crash(db: PgPool) {
    let up = upstream(hanging()).await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 0.9).await;
    let pending = {
        let (r, token) = (t.router.clone(), token.clone());
        tokio::spawn(async move {
            r.oneshot(llm_req("/v1/messages", Auth::Bearer(&token), r#"{"model":"claude-haiku-5-5","max_tokens":1}"#))
                .await
        })
    };
    wait_for(&up, 1).await;
    // The floor reservation is in the database before the gateway sees the call.
    let reserved: f64 = sqlx::query_scalar("SELECT reserved_usd::float8 FROM agent_runs WHERE id = $1")
        .bind(id)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(reserved, 0.5);
    // "Crash": a fresh instance (no in-memory state) still sees it: 0.5 + 0.5 > 0.9.
    let restarted = llm_app(db.clone(), &up.base);
    let (st, _, out) = call(&restarted, llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await;
    assert_eq!((st, out.as_str()), (StatusCode::TOO_MANY_REQUESTS, BUDGET_BODY));
    assert_eq!(up.count(), 1);
    // The old instance never settles; startup recovery charges what it left.
    std::mem::forget(pending);
    std::mem::forget(t);
    assert_eq!(cliplite_diagnostics_api::llm_proxy::recover_reservations(&db).await.unwrap(), 1);
    let (spent, reserved): (f64, f64) =
        sqlx::query_as("SELECT est_usd::float8, reserved_usd::float8 FROM agent_runs WHERE id = $1")
            .bind(id)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!((spent, reserved), (0.5, 0.0));
    assert_eq!(cliplite_diagnostics_api::llm_proxy::recover_reservations(&db).await.unwrap(), 0);
}

#[sqlx::test]
async fn a_run_has_at_most_two_metered_calls_in_flight(db: PgPool) {
    let slow: Handler = Arc::new(|_| {
        Box::pin(async {
            tokio::time::sleep(Duration::from_millis(600)).await;
            Response::builder()
                .header("content-type", "application/json")
                .body(Body::from(r#"{"model":"claude-sonnet-5-5","usage":{"input_tokens":1,"output_tokens":1}}"#))
                .unwrap()
        })
    });
    let up = upstream(slow).await;
    let t = llm_app(db.clone(), &up.base);
    let (_, token) = make_run(&db, 20.0).await;
    let calls: Vec<_> = (0..2)
        .map(|_| {
            let (r, token) = (t.router.clone(), token.clone());
            tokio::spawn(async move { r.oneshot(llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await })
        })
        .collect();
    wait_for(&up, 2).await;
    let (st, _, out) = call(&t, llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert!(out.contains("too many concurrent"), "{out}");
    assert_eq!(up.count(), 2);
    for c in calls {
        let r = c.await.unwrap().unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        r.into_body().collect().await.unwrap();
    }
    settled(&t).await;
    assert_eq!(call(&t, llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await.0, StatusCode::OK);
}

#[sqlx::test]
async fn a_stream_is_cut_off_once_its_cost_passes_the_remaining_cap(db: PgPool) {
    // message_start reports 1M sonnet input ($2) against a $1 cap; then the stream hangs.
    let start = concat!(
        "event: message_start\n",
        r#"data: {"type":"message_start","message":{"model":"claude-sonnet-5-5","usage":{"input_tokens":1000000,"output_tokens":1}}}"#,
        "\n\n"
    );
    let handler: Handler = Arc::new(move |_| {
        Box::pin(async move {
            let s = futures_util::stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(start.as_bytes()))])
                .chain(futures_util::stream::pending());
            Response::builder().header("content-type", "text/event-stream").body(Body::from_stream(s)).unwrap()
        })
    });
    let up = upstream(handler).await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 1.0).await;
    let resp = t.router.clone().oneshot(llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = tokio::time::timeout(Duration::from_secs(5), resp.into_body().collect()).await;
    assert!(matches!(body, Ok(Err(_))), "the stream ends with an error instead of hanging");
    settled(&t).await;
    let sp = spend(&db, id).await;
    assert!(close(sp.usd, 2.0 + 10.0 / 1e6), "{sp:?}");
    let (st, _, _) = call(&t, llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
}

/// A request body that sends a few bytes and then never finishes.
fn dripping() -> Body {
    Body::from_stream(
        futures_util::stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(b"{\"model\""))])
            .chain(futures_util::stream::pending()),
    )
}

fn with_meter(t: TestApp, meter: cliplite_diagnostics_api::llm_proxy::Meter) -> TestApp {
    let mut state = t.state.clone();
    state.meter = Arc::new(meter);
    TestApp { router: cliplite_diagnostics_api::router(state.clone()), state, ..t }
}

fn spawn_call(t: &TestApp, path: &'static str, token: &str, body: Body) -> tokio::task::JoinHandle<Response> {
    let (r, token) = (t.router.clone(), token.to_string());
    tokio::spawn(async move { r.oneshot(llm_req(path, Auth::Bearer(&token), body)).await.unwrap() })
}

#[sqlx::test]
async fn bodies_being_read_are_bounded_and_the_rest_get_503(db: PgPool) {
    let up = upstream(hanging()).await;
    let t = llm_app(db.clone(), &up.base);
    let t = with_meter(t, cliplite_diagnostics_api::llm_proxy::Meter::with_limits(1, Duration::from_millis(200)));
    let (_, token) = make_run(&db, 5.0).await;
    let (_, token2) = make_run(&db, 5.0).await;
    let first = spawn_call(&t, "/v1/messages", &token, dripping()); // holds the only permit
    tokio::time::sleep(Duration::from_millis(100)).await;
    let started = std::time::Instant::now();
    let (st, _, out) = call(&t, llm_req("/v1/messages", Auth::Bearer(&token2), SONNET_BODY)).await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
    assert!(out.contains("overloaded_error"), "{out}");
    assert!(started.elapsed() >= Duration::from_millis(200));
    assert_eq!(up.count(), 0);
    first.abort();
}

#[sqlx::test]
async fn the_body_permit_is_released_before_the_upstream_wait(db: PgPool) {
    let up = upstream(hanging()).await;
    let t = llm_app(db.clone(), &up.base);
    let t = with_meter(t, cliplite_diagnostics_api::llm_proxy::Meter::with_limits(1, Duration::from_millis(200)));
    let (_, token) = make_run(&db, 5.0).await;
    let (_, token2) = make_run(&db, 5.0).await;
    // A slow gateway holds the first call, but not the only body permit.
    let first = spawn_call(&t, "/v1/messages", &token, Body::from(SONNET_BODY));
    wait_for(&up, 1).await;
    let second = spawn_call(&t, "/v1/messages", &token2, Body::from(SONNET_BODY));
    wait_for(&up, 2).await;
    first.abort();
    second.abort();
}

#[sqlx::test]
async fn a_body_that_takes_too_long_gets_408(db: PgPool) {
    let up = upstream(sse_handler()).await;
    let t = llm_app(db.clone(), &up.base);
    let meter = cliplite_diagnostics_api::llm_proxy::Meter::with_limits(4, Duration::from_secs(10))
        .with_body_deadline(Duration::from_millis(300));
    let t = with_meter(t, meter);
    let (id, token) = make_run(&db, 5.0).await;
    let started = std::time::Instant::now();
    let (st, _, out) = call(&t, llm_req("/v1/messages", Auth::Bearer(&token), dripping())).await;
    assert_eq!(st, StatusCode::REQUEST_TIMEOUT);
    assert!(out.contains("timeout_error"), "{out}");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(up.count(), 0);
    settled(&t).await;
    assert_eq!(spend(&db, id).await.requests, 0);
    // The permit and the slot were returned.
    assert_eq!(
        call(&t, llm_req("/v1/messages/count_tokens", Auth::Bearer(&token), SONNET_BODY)).await.0,
        StatusCode::OK
    );
}

#[sqlx::test]
async fn count_tokens_has_one_slot_per_run(db: PgPool) {
    let up = upstream(hanging()).await;
    let t = llm_app(db.clone(), &up.base);
    let (_, token) = make_run(&db, 5.0).await;
    let (_, token2) = make_run(&db, 5.0).await;
    let first = spawn_call(&t, "/v1/messages/count_tokens", &token, Body::from(SONNET_BODY));
    wait_for(&up, 1).await;
    let (st, _, out) = call(&t, llm_req("/v1/messages/count_tokens", Auth::Bearer(&token), SONNET_BODY)).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert!(out.contains("too many concurrent"), "{out}");
    // Another run, and this run's metered calls, are unaffected.
    let other = spawn_call(&t, "/v1/messages/count_tokens", &token2, Body::from(SONNET_BODY));
    let metered = spawn_call(&t, "/v1/messages", &token, Body::from(SONNET_BODY));
    wait_for(&up, 3).await;
    // Once the first finishes, the slot is free again.
    first.abort();
    let _ = first.await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let again = spawn_call(&t, "/v1/messages/count_tokens", &token, Body::from(SONNET_BODY));
    wait_for(&up, 4).await;
    for h in [other, metered, again] {
        h.abort();
    }
}

#[sqlx::test]
async fn one_run_holds_at_most_two_of_the_body_permits(db: PgPool) {
    let up = upstream(hanging()).await;
    let t = llm_app(db.clone(), &up.base);
    let t = with_meter(t, cliplite_diagnostics_api::llm_proxy::Meter::with_limits(4, Duration::from_millis(200)));
    let (_, token) = make_run(&db, 20.0).await;
    let (_, token2) = make_run(&db, 5.0).await;
    // Two dripping bodies (its two metered slots) hold two permits ...
    let a = spawn_call(&t, "/v1/messages", &token, dripping());
    let b = spawn_call(&t, "/v1/messages", &token, dripping());
    tokio::time::sleep(Duration::from_millis(150)).await;
    // ... so its count_tokens body gets no third, although two are free.
    let started = std::time::Instant::now();
    let (st, _, out) = call(&t, llm_req("/v1/messages/count_tokens", Auth::Bearer(&token), SONNET_BODY)).await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{out}");
    assert!(started.elapsed() < Duration::from_millis(200), "refused at once, not after the wait");
    // Another run still gets one.
    let other = spawn_call(&t, "/v1/messages/count_tokens", &token2, Body::from(SONNET_BODY));
    wait_for(&up, 1).await;
    for h in [a, b, other] {
        h.abort();
    }
}

#[sqlx::test]
async fn the_cut_off_counts_the_running_cost_of_all_the_runs_calls(db: PgPool) {
    // Each stream reports 800K sonnet input ($1.60) and then hangs. Against a $3 cap neither
    // passes it alone; together they do, so the second is cut off.
    let start = concat!(
        "event: message_start\n",
        r#"data: {"type":"message_start","message":{"model":"claude-sonnet-5-5","usage":{"input_tokens":800000,"output_tokens":1}}}"#,
        "\n\n"
    );
    let handler: Handler = Arc::new(move |_| {
        Box::pin(async move {
            let s = futures_util::stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(start.as_bytes()))])
                .chain(futures_util::stream::pending());
            Response::builder().header("content-type", "text/event-stream").body(Body::from_stream(s)).unwrap()
        })
    });
    let up = upstream(handler).await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 3.0).await;
    let first = t.router.clone().oneshot(llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await.unwrap();
    let mut first_body = first.into_body();
    let frame = tokio::time::timeout(Duration::from_secs(5), first_body.frame()).await.unwrap().unwrap();
    assert!(frame.is_ok(), "the first call alone is under the cap");
    let second = t.router.clone().oneshot(llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await.unwrap();
    let body = tokio::time::timeout(Duration::from_secs(5), second.into_body().collect()).await;
    assert!(matches!(body, Ok(Err(_))), "the second is cut off");
    drop(first_body);
    settled(&t).await;
    // Both are charged at least their usage: 2 x (800K x $2 + 1 x $10) per million.
    let sp = spend(&db, id).await;
    assert!(close(sp.usd, 2.0 * (1.6 + 10.0 / 1e6)), "{sp:?}");
}

#[sqlx::test]
async fn an_unlisted_field_is_refused_and_the_forwarded_body_is_reserialised(db: PgPool) {
    let up = upstream(sse_handler()).await;
    let t = llm_app(db.clone(), &up.base);
    let (_, token) = make_run(&db, 5.0).await;
    for (body, field) in [
        (
            r#"{"model":"claude-sonnet-5-5","max_tokens":10,"messages":[],"fallbacks":[{"model":"claude-opus-5"}]}"#,
            "fallbacks",
        ),
        (r#"{"model":"claude-sonnet-5-5","max_tokens":10,"messages":[],"thread":{"id":"t"}}"#, "thread"),
        (
            r#"{"model":"claude-sonnet-5-5","max_tokens":10,"messages":[],"context_management":{"edits":[{"type":"compact_20260112"}]}}"#,
            "context_management.edits[0].type=compact_20260112",
        ),
    ] {
        let (st, _, out) = call(&t, llm_req("/v1/messages", Auth::Bearer(&token), body)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
        assert!(out.contains(&format!("does not allow {field}")), "{out}");
    }
    assert_eq!(up.count(), 0);
    // A duplicate key: serde keeps the last (empty) tools array, which passes. What is sent
    // is that parsed view, so the server tool in the first array never reaches the gateway.
    let dup = r#"{"model":"claude-sonnet-5-5","max_tokens":10,"tools":[{"type":"web_search_20250305","name":"w"}],"tools":[],"messages":[]}"#;
    assert_eq!(call(&t, llm_req("/v1/messages", Auth::Bearer(&token), dup)).await.0, StatusCode::OK);
    let sent = up.first().body;
    let sent = std::str::from_utf8(&sent).unwrap();
    assert!(!sent.contains("web_search"), "{sent}");
    let v: Value = serde_json::from_str(sent).unwrap();
    assert_eq!(v["tools"], json!([]));
}

#[sqlx::test]
async fn usage_iterations_are_charged_each_at_its_own_model(db: PgPool) {
    // A compaction pass on haiku (900K input: long-context tier) plus the message on sonnet;
    // the top-level usage only shows the message. The compaction pass is not a message, so it
    // is charged 6x.
    let body = r#"{"model":"claude-sonnet-5-5","usage":{"input_tokens":10,"output_tokens":5,"iterations":[
        {"type":"compaction","model":"claude-haiku-5-5","input_tokens":900000,"output_tokens":3000},
        {"type":"message","input_tokens":10,"output_tokens":5}]}}"#;
    let up = upstream(json_reply(200, body)).await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 5.0).await;
    call(&t, llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await;
    settled(&t).await;
    let expected = 6.0 * (900_000.0 * 0.5 + 3_000.0 * 2.5) / 1e6 + (10.0 * 2.0 + 5.0 * 10.0) / 1e6;
    let sp = spend(&db, id).await;
    assert!(close(sp.usd, expected), "{sp:?} vs {expected}");
    assert_eq!((sp.input, sp.output), (900_010, 3_005));
}

#[sqlx::test]
async fn a_non_message_iteration_is_charged_six_times(db: PgPool) {
    let body = r#"{"model":"claude-sonnet-5-5","usage":{"input_tokens":10,"output_tokens":5,"iterations":[
        {"type":"advisor_message","model":"claude-haiku-5-5","input_tokens":10000,"output_tokens":0},
        {"type":"message","input_tokens":10,"output_tokens":5}]}}"#;
    let up = upstream(json_reply(200, body)).await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 5.0).await;
    call(&t, llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await;
    settled(&t).await;
    // The advisor pass at 6x, the message at its price; a flagged call costs at least its
    // reservation, which is more here.
    let six_x: f64 = 6.0 * (10_000.0 * 0.1) / 1e6 + (10.0 * 2.0 + 5.0 * 10.0) / 1e6;
    let expected = six_x.max(sonnet_reservation());
    let sp = spend(&db, id).await;
    assert!(close(sp.usd, expected), "{sp:?} vs {expected}");
}

#[sqlx::test]
async fn the_iteration_sum_is_floored_at_the_top_level_usage(db: PgPool) {
    // The iterations leave out most of what the top level reports ($2 of sonnet input).
    let body = r#"{"model":"claude-sonnet-5-5","usage":{"input_tokens":1000000,"output_tokens":0,"iterations":[
        {"type":"message","input_tokens":10,"output_tokens":0}]}}"#;
    let up = upstream(json_reply(200, body)).await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 5.0).await;
    call(&t, llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await;
    settled(&t).await;
    let sp = spend(&db, id).await;
    assert!(close(sp.usd, 2.0), "{sp:?}");
}

#[sqlx::test]
async fn a_body_with_too_many_json_values_gets_413_before_parsing(db: PgPool) {
    let up = upstream(sse_handler()).await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 5.0).await;
    // Parsed, this would be a 400 (no model); the pre-scan refuses it first.
    let zeros = format!("[{}]", vec!["0"; 1_000_001].join(","));
    let (st, _, out) = call(&t, llm_req("/v1/messages", Auth::Bearer(&token), zeros)).await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE, "{out}");
    assert!(out.contains("too many JSON values"), "{out}");
    // The same values inside an otherwise valid request.
    let many =
        format!(r#"{{"model":"claude-sonnet-5-5","max_tokens":10,"messages":[{}]}}"#, vec!["0"; 1_000_001].join(","));
    assert_eq!(call(&t, llm_req("/v1/messages", Auth::Bearer(&token), many)).await.0, StatusCode::PAYLOAD_TOO_LARGE);
    // Brackets inside strings are not values: a long string full of them passes the scan.
    let text = "[,".repeat(600_000);
    let ok = json!({"model": "claude-sonnet-5-5", "max_tokens": 10,
                    "messages": [{"role": "user", "content": [{"type": "text", "text": text}]}]});
    assert_eq!(call(&t, llm_req("/v1/messages", Auth::Bearer(&token), ok.to_string())).await.0, StatusCode::OK);
    assert_eq!(up.count(), 1);
    settled(&t).await;
    assert_eq!(spend(&db, id).await.requests, 1);
}

#[sqlx::test]
async fn a_body_of_50001_single_key_objects_gets_413(db: PgPool) {
    let up = upstream(sse_handler()).await;
    let t = llm_app(db.clone(), &up.base);
    let (_, token) = make_run(&db, 5.0).await;
    // Only about 150K raw values, but each object is a BTreeMap node: weighted, over the limit.
    let objects = vec![r#"{"":0}"#; 50_001].join(",");
    let body = format!(r#"{{"model":"claude-sonnet-5-5","max_tokens":10,"messages":[{objects}]}}"#);
    let (st, _, out) = call(&t, llm_req("/v1/messages", Auth::Bearer(&token), body)).await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE, "{out}");
    assert!(out.contains("too many JSON values"), "{out}");
    assert_eq!(up.count(), 0);
}

#[sqlx::test]
async fn a_flagged_iteration_with_tiny_usage_is_charged_at_least_the_reservation(db: PgPool) {
    let body = r#"{"model":"claude-sonnet-5-5","usage":{"input_tokens":1,"output_tokens":1,"iterations":[
        {"type":"compaction","input_tokens":1,"output_tokens":1},
        {"type":"message","input_tokens":1,"output_tokens":1}]}}"#;
    let up = upstream(json_reply(200, body)).await;
    let t = llm_app(db.clone(), &up.base);
    let (id, token) = make_run(&db, 5.0).await;
    call(&t, llm_req("/v1/messages", Auth::Bearer(&token), SONNET_BODY)).await;
    settled(&t).await;
    let sp = spend(&db, id).await;
    assert!(sp.usd >= sonnet_reservation() - 1e-9, "{sp:?} vs {}", sonnet_reservation());
}

#[sqlx::test]
async fn a_body_over_16_mib_gets_413(db: PgPool) {
    let up = upstream(sse_handler()).await;
    let t = llm_app(db.clone(), &up.base);
    let (_, token) = make_run(&db, 5.0).await;
    for path in ["/v1/messages", "/v1/messages/count_tokens"] {
        let body = vec![b' '; 16 * 1024 * 1024 + 1];
        let (st, _, out) = call(&t, llm_req(path, Auth::Bearer(&token), body)).await;
        assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE, "{path}");
        assert!(out.contains("request_too_large"), "{out}");
    }
    assert_eq!(up.count(), 0);
}

#[sqlx::test]
async fn one_parse_runs_at_a_time(db: PgPool) {
    let up = upstream(sse_handler()).await;
    let t = llm_app(db.clone(), &up.base);
    let (_, token) = make_run(&db, 5.0).await;
    let (_, token2) = make_run(&db, 5.0).await;
    // While something holds the parse permit, a metered call waits before parsing ...
    let held = t.state.meter.parse_permit().await;
    let a = spawn_call(&t, "/v1/messages", &token, Body::from(SONNET_BODY));
    let b = spawn_call(&t, "/v1/messages", &token2, Body::from(SONNET_BODY));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(up.count(), 0, "both wait for the parse permit");
    // ... count_tokens bodies are not parsed, so they do not wait.
    let (st, _, _) = call(&t, llm_req("/v1/messages/count_tokens", Auth::Bearer(&token), SONNET_BODY)).await;
    assert_eq!(st, StatusCode::OK);
    drop(held);
    for h in [a, b] {
        let r = h.await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        r.into_body().collect().await.unwrap();
    }
    assert_eq!(up.count(), 3);
    // The permit is back.
    drop(t.state.meter.parse_permit().await);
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
    open_run_attempt(t, issue, github_run_id, 1).await
}

async fn open_run_attempt(t: &TestApp, issue: i32, github_run_id: i64, attempt: i32) -> i64 {
    let body = json!({"issue_number": issue, "label": "agent:fix", "model": "claude-sonnet-5-5",
                      "github_run_id": github_run_id, "github_run_attempt": attempt});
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
async fn upload(t: &TestApp) -> Install {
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
    i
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
async fn the_session_freezes_the_evidence_and_later_reports_do_not_change_it(db: PgPool) {
    let t = llm_app(db.clone(), &dead_base().await);
    upload(&t).await;
    link_issue(&db, 42).await;
    let id = open_run(&t, 42, 901).await;
    let stored: Option<Value> = sqlx::query_scalar("SELECT evidence_snapshot FROM agent_runs WHERE id = $1")
        .bind(id)
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(stored.is_none(), "no snapshot before the session");
    let (st, v, _) = send(&t.router, session_req(id, &mint(key1(), &oidc::claims(901)))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let token = v["run_token"].as_str().unwrap().to_string();
    let stored: Value = sqlx::query_scalar("SELECT evidence_snapshot FROM agent_runs WHERE id = $1")
        .bind(id)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(stored["reports"].as_array().unwrap().len(), 1, "{stored}");
    // New reports arrive during the run: a fresh query would now return two.
    upload(&t).await;
    link_issue(&db, 42).await;
    let fresh = cliplite_diagnostics_api::routes::agent::issue_evidence_snapshot(&t.state, 42).await.unwrap().unwrap();
    assert_eq!(fresh.evidence["reports"].as_array().unwrap().len(), 2);
    // The agent (run token) and publish (ledger token) both get the snapshot, unchanged.
    let (st, agent_view, _) =
        send(&t.router, bearer_req("GET", &format!("/api/agent/runs/{id}/evidence"), &token, None)).await;
    assert_eq!(st, StatusCode::OK);
    let (st, publish_view, _) =
        send(&t.router, bearer_req("GET", &format!("/api/agent/runs/{id}/evidence-snapshot"), LEDGER, None)).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(agent_view, stored);
    assert_eq!(publish_view, stored);
}

#[sqlx::test]
async fn the_snapshot_route_takes_only_the_ledger_token_and_tells_its_cases_apart(db: PgPool) {
    let t = llm_app(db.clone(), &dead_base().await);
    let snap = |id: i64, tok: &str| bearer_req("GET", &format!("/api/agent/runs/{id}/evidence-snapshot"), tok, None);
    // No evidence for issue 5 (nothing linked).
    let id = open_run(&t, 5, 902).await;
    let (st, v, _) = send(&t.router, snap(id, LEDGER)).await;
    assert_eq!((st, v["code"].as_str()), (StatusCode::CONFLICT, Some("no_session")), "before the session");
    let (st, v, _) = send(&t.router, session_req(id, &mint(key1(), &oidc::claims(902)))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let token = v["run_token"].as_str().unwrap().to_string();
    // The run token can't use the ledger route; wrong or missing tokens are 401.
    for bad in [token.as_str(), "wrong", ""] {
        assert_eq!(send(&t.router, snap(id, bad)).await.0, StatusCode::UNAUTHORIZED, "{bad}");
    }
    // Session opened without evidence: 404 no_evidence on both routes.
    let (st, v, _) = send(&t.router, snap(id, LEDGER)).await;
    assert_eq!((st, v["code"].as_str()), (StatusCode::NOT_FOUND, Some("no_evidence")));
    let (st, v, _) = send(&t.router, bearer_req("GET", &format!("/api/agent/runs/{id}/evidence"), &token, None)).await;
    assert_eq!((st, v["code"].as_str()), (StatusCode::NOT_FOUND, Some("no_evidence")));
    // Unknown and malformed run ids.
    let (st, v, _) = send(&t.router, snap(id + 1000, LEDGER)).await;
    assert_eq!((st, v["code"].as_str()), (StatusCode::NOT_FOUND, Some("not_found")));
    assert_eq!(send(&t.router, snap(0, LEDGER)).await.0, StatusCode::NOT_FOUND);
    let r = bearer_req("GET", "/api/agent/runs/abc/evidence-snapshot", LEDGER, None);
    assert_eq!(send(&t.router, r).await.0, StatusCode::NOT_FOUND);
    // Finishing clears the snapshot; the route then says so instead of "no evidence".
    upload(&t).await;
    link_issue(&db, 6).await;
    let id = open_run(&t, 6, 903).await;
    assert_eq!(send(&t.router, session_req(id, &mint(key1(), &oidc::claims(903)))).await.0, StatusCode::OK);
    assert_eq!(send(&t.router, snap(id, LEDGER)).await.0, StatusCode::OK);
    let fin = json!({"outcome": "pr"});
    let (st, _, _) =
        send(&t.router, bearer_req("POST", &format!("/api/agent/runs/{id}/finish"), LEDGER, Some(fin))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, v, _) = send(&t.router, snap(id, LEDGER)).await;
    assert_eq!((st, v["code"].as_str()), (StatusCode::CONFLICT, Some("already_finished")));
    let cleared: Option<Value> = sqlx::query_scalar("SELECT evidence_snapshot FROM agent_runs WHERE id = $1")
        .bind(id)
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(cleared.is_none());
}

#[sqlx::test]
async fn the_reaper_clears_snapshots_of_stale_unfinished_runs(db: PgPool) {
    let t = llm_app(db.clone(), &dead_base().await);
    let fresh: i64 = sqlx::query_scalar(
        "INSERT INTO agent_runs (issue_number, label, model, evidence_snapshot) VALUES (1, 'agent:fix', 'm', '{}')
         RETURNING id",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    let stale: i64 = sqlx::query_scalar(
        "INSERT INTO agent_runs (issue_number, label, model, evidence_snapshot, started_at)
         VALUES (1, 'agent:fix', 'm', '{}', now() - interval '5 hours') RETURNING id",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    sqlx::query("UPDATE agent_runs SET evidence_state = 'present'").execute(&db).await.unwrap();
    cliplite_diagnostics_api::reaper::reap_once(&t.state, chrono::Utc::now()).await.unwrap();
    let state = |id: i64| {
        let db = db.clone();
        async move {
            sqlx::query_as::<_, (bool, Option<String>)>(
                "SELECT evidence_snapshot IS NOT NULL, evidence_state FROM agent_runs WHERE id = $1",
            )
            .bind(id)
            .fetch_one(&db)
            .await
            .unwrap()
        }
    };
    assert_eq!(state(fresh).await, (true, Some("present".into())), "a run inside its window keeps its snapshot");
    assert_eq!(state(stale).await, (false, Some("cleared".into())), "a run past its window loses it: 'cleared'");
}

/// Opens a run for `issue` and its session; returns (run id, run token).
async fn run_with_session(t: &TestApp, issue: i32, github_run_id: i64) -> (i64, String) {
    let id = open_run(t, issue, github_run_id).await;
    let (st, v, _) = send(&t.router, session_req(id, &mint(key1(), &oidc::claims(github_run_id)))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    (id, v["run_token"].as_str().unwrap().to_string())
}

/// (status, error code) of the ledger snapshot route and of the run-token evidence route.
async fn both_views(t: &TestApp, id: i64, token: &str) -> [(StatusCode, Option<String>); 2] {
    let mut out = Vec::new();
    for (path, tok) in [("evidence-snapshot", LEDGER), ("evidence", token)] {
        let (st, v, _) = send(&t.router, bearer_req("GET", &format!("/api/agent/runs/{id}/{path}"), tok, None)).await;
        out.push((st, v["code"].as_str().map(str::to_string)));
    }
    [out[0].clone(), out[1].clone()]
}

#[sqlx::test]
async fn a_snapshot_the_reaper_dropped_reads_as_cleared_not_as_no_evidence(db: PgPool) {
    let t = llm_app(db.clone(), &dead_base().await);
    upload(&t).await;
    link_issue(&db, 42).await;
    let (with, token_with) = run_with_session(&t, 42, 911).await;
    let (without, token_without) = run_with_session(&t, 43, 912).await;
    let states: Vec<(i64, Option<String>, bool)> =
        sqlx::query_as("SELECT id, evidence_state, evidence_install_ids IS NOT NULL FROM agent_runs ORDER BY id")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(states, vec![(with, Some("present".into()), true), (without, Some("none".into()), false)]);
    // Both runs outlive the reaper's window while still unfinished (their tokens still work).
    sqlx::query("UPDATE agent_runs SET started_at = now() - interval '5 hours'").execute(&db).await.unwrap();
    cliplite_diagnostics_api::reaper::reap_once(&t.state, chrono::Utc::now()).await.unwrap();
    let cleared = (StatusCode::CONFLICT, Some("evidence_cleared".to_string()));
    assert_eq!(both_views(&t, with, &token_with).await, [cleared.clone(), cleared]);
    // 'none' stays 'none': still 404 no_evidence, so publish may run without evidence.
    let none = (StatusCode::NOT_FOUND, Some("no_evidence".to_string()));
    assert_eq!(both_views(&t, without, &token_without).await, [none.clone(), none]);
    // Finish keeps 'none' and turns 'present' into 'cleared' (the second run, re-made).
    let fin = json!({"outcome": "blocked"});
    let (st, _, _) =
        send(&t.router, bearer_req("POST", &format!("/api/agent/runs/{without}/finish"), LEDGER, Some(fin))).await;
    assert_eq!(st, StatusCode::OK);
    let s: Option<String> = sqlx::query_scalar("SELECT evidence_state FROM agent_runs WHERE id = $1")
        .bind(without)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(s.as_deref(), Some("none"));
    let (fresh, _) = run_with_session(&t, 42, 913).await;
    let fin = json!({"outcome": "pr"});
    let (st, _, _) =
        send(&t.router, bearer_req("POST", &format!("/api/agent/runs/{fresh}/finish"), LEDGER, Some(fin))).await;
    assert_eq!(st, StatusCode::OK);
    let s: (Option<String>, bool) =
        sqlx::query_as("SELECT evidence_state, evidence_install_ids IS NULL FROM agent_runs WHERE id = $1")
            .bind(fresh)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(s, (Some("cleared".into()), true));
}

#[sqlx::test]
async fn delete_my_data_purges_snapshots_holding_the_install_and_no_others(db: PgPool) {
    let t = llm_app(db.clone(), &dead_base().await);
    // Run A sees only install Y's report; run B (later) sees X's and Y's.
    let y = upload(&t).await;
    link_issue(&db, 42).await;
    let (a, token_a) = run_with_session(&t, 42, 921).await;
    let x = upload(&t).await;
    link_issue(&db, 42).await;
    let (b, token_b) = run_with_session(&t, 42, 922).await;
    let ids = |id: i64| {
        let db = db.clone();
        async move {
            sqlx::query_scalar::<_, Option<Vec<uuid::Uuid>>>(
                "SELECT evidence_install_ids FROM agent_runs WHERE id = $1",
            )
            .bind(id)
            .fetch_one(&db)
            .await
            .unwrap()
            .unwrap_or_default()
        }
    };
    let (xid, yid) = (uuid::Uuid::parse_str(&x.id).unwrap(), uuid::Uuid::parse_str(&y.id).unwrap());
    assert_eq!(ids(a).await, vec![yid]);
    let mut both = vec![xid, yid];
    both.sort_unstable();
    assert_eq!(ids(b).await, both);
    // X deletes its data.
    let (st, _, _) =
        send(&t.router, req("DELETE", &cliplite_diag::delete_install_path(&x.id), Some(&x.secret), None)).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let cleared = (StatusCode::CONFLICT, Some("evidence_cleared".to_string()));
    assert_eq!(both_views(&t, b, &token_b).await, [cleared.clone(), cleared]);
    let row: (bool, Option<String>) =
        sqlx::query_as("SELECT evidence_snapshot IS NULL, evidence_state FROM agent_runs WHERE id = $1")
            .bind(b)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(row, (true, Some("cleared".into())));
    // Run A never held X's report: untouched.
    let [ledger, agent] = both_views(&t, a, &token_a).await;
    assert_eq!((ledger.0, agent.0), (StatusCode::OK, StatusCode::OK));
    assert_eq!(ids(a).await, vec![yid]);
}

#[sqlx::test]
async fn sessions_are_refused_for_mismatched_finished_or_expired_runs(db: PgPool) {
    let t = llm_app(db.clone(), &dead_base().await);
    // Wrong run_id.
    let id = open_run(&t, 1, 100).await;
    assert_eq!(send(&t.router, session_req(id, &mint(key1(), &oidc::claims(101)))).await.0, StatusCode::FORBIDDEN);
    // Right run, wrong attempt: a token from attempt 1 for the attempt-2 row, and the reverse.
    let second = open_run_attempt(&t, 1, 400, 2).await;
    let st = send(&t.router, session_req(second, &mint(key1(), &oidc::claims(400)))).await.0;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let mut attempt_2 = oidc::claims(100);
    attempt_2["run_attempt"] = json!("2");
    assert_eq!(send(&t.router, session_req(id, &mint(key1(), &attempt_2))).await.0, StatusCode::FORBIDDEN);
    // The matching attempt opens it.
    attempt_2["run_id"] = json!("400");
    let (st, v, _) = send(&t.router, session_req(second, &mint(key1(), &attempt_2))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    sqlx::query("UPDATE agent_runs SET token_hash = NULL WHERE id = $1").bind(second).execute(&db).await.unwrap();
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
    // make_run_for skips the session; freeze the evidence the way a session open does.
    let snap = cliplite_diagnostics_api::routes::agent::issue_evidence_snapshot(&t.state, 7).await.unwrap();
    let snap = snap.map(|s| s.evidence);
    sqlx::query("UPDATE agent_runs SET evidence_snapshot = $1, evidence_state = 'present'")
        .bind(&snap)
        .execute(&db)
        .await
        .unwrap();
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
