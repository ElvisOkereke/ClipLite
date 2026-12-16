//! The gateway key never appears in responses or logs. Its own test binary: log capture
//! uses a thread-local subscriber, which other tests running in parallel threads would race
//! (tracing caches per-callsite interest process-wide). Compiled only when `DATABASE_URL`
//! is set.
#![cfg(has_db)]

mod common;
mod llm_support;

use std::sync::{Arc, Mutex};

use axum::http::{HeaderMap, StatusCode};
use llm_support::*;
use sqlx::PgPool;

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
