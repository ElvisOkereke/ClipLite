//! `POST /internal/reap`: the external trigger for the reaper (`REAPER_MODE=external`).
mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use cliplite_diagnostics_api::config::{ClientIpSource, ReaperMode};
use cliplite_diagnostics_api::RateLimiter;
use common::*;

const TOKEN: &str = "reaper-token-0123456789-abcdefghij";

fn reap_req(token: Option<&str>) -> Request<Body> {
    let mut b = Request::builder().method("POST").uri("/internal/reap").header("fly-client-ip", "203.0.113.7");
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    b.body(Body::empty()).unwrap()
}

fn external(db: sqlx::PgPool, token: Option<&str>) -> TestApp {
    let token = token.map(Arc::<str>::from);
    app_custom(db, move |s| {
        s.reaper_mode = ReaperMode::External;
        s.reaper_token = token;
    })
}

#[tokio::test]
async fn a_bad_or_missing_token_is_401_and_does_no_work() {
    let t = external(lazy_pool(), Some(TOKEN));
    t.storage.insert_at("uploads/x/old.zip", vec![1], chrono::Utc::now() - chrono::Duration::days(3));
    for r in [
        reap_req(None),
        reap_req(Some("wrong")),
        reap_req(Some(&TOKEN[..TOKEN.len() - 1])),
        reap_req(Some(&format!("{TOKEN}x"))),
        reap_req(Some("")),
    ] {
        let (st, v, _) = send(&t.router, r).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "{v}");
    }
    // A user's install secret (or anything else) is no substitute, and Basic is no Bearer.
    let basic = Request::builder()
        .method("POST")
        .uri("/internal/reap")
        .header("authorization", format!("Basic {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&t.router, basic).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(t.storage.keys(), vec!["uploads/x/old.zip".to_string()], "nothing was reaped");
}

#[tokio::test]
async fn without_a_configured_token_the_route_is_404_even_with_a_bearer() {
    let t = external(lazy_pool(), None);
    for token in [None, Some(TOKEN), Some("")] {
        assert_eq!(send(&t.router, reap_req(token)).await.0, StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn in_internal_mode_the_route_is_404_even_with_the_right_token() {
    let t = app_custom(lazy_pool(), |s| {
        s.reaper_mode = ReaperMode::Internal;
        s.reaper_token = Some(Arc::from(TOKEN));
    });
    assert_eq!(send(&t.router, reap_req(Some(TOKEN))).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_disabled_route_does_not_exist_for_any_method() {
    for t in [
        external(lazy_pool(), None),
        app_custom(lazy_pool(), |s| {
            s.reaper_mode = ReaperMode::Internal;
            s.reaper_token = Some(Arc::from(TOKEN));
        }),
    ] {
        for m in ["GET", "POST", "PUT", "DELETE"] {
            let r = Request::builder().method(m).uri("/internal/reap").body(Body::empty()).unwrap();
            assert_eq!(send(&t.router, r).await.0, StatusCode::NOT_FOUND, "{m}");
        }
    }
}

#[tokio::test]
async fn an_overlapping_pass_is_409_and_does_not_run() {
    let t = external(lazy_pool(), Some(TOKEN));
    t.state.reap_running.store(true, std::sync::atomic::Ordering::SeqCst);
    let (st, v, _) = send(&t.router, reap_req(Some(TOKEN))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    // The running pass still owns the flag.
    assert!(t.state.reap_running.load(std::sync::atomic::Ordering::SeqCst));
    // A wrong token is still 401, not 409: the guard sits behind authentication.
    assert_eq!(send(&t.router, reap_req(Some("bad"))).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn reap_has_its_own_per_ip_limiter() {
    // Spending the ingest per-IP budget does not touch the reap budget.
    let t = app_custom(lazy_pool(), |s| {
        s.reaper_mode = ReaperMode::External;
        s.reaper_token = Some(Arc::from(TOKEN));
        s.limiter = Arc::new(RateLimiter::with_limits(1000, 1, 1000, 1000, 3));
    });
    t.state.limiter.per_ip.check(&"203.0.113.7".to_string()).unwrap();
    assert!(t.state.limiter.per_ip.check(&"203.0.113.7".to_string()).is_err());
    for _ in 0..3 {
        assert_eq!(send(&t.router, reap_req(Some("bad"))).await.0, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(send(&t.router, reap_req(Some("bad"))).await.0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(cliplite_diagnostics_api::REAP_PER_IP_PER_HOUR, 10);
}

#[tokio::test]
async fn it_is_limited_per_ip_but_not_per_install() {
    let t = app_custom(lazy_pool(), |s| {
        s.reaper_mode = ReaperMode::External;
        s.reaper_token = Some(Arc::from(TOKEN));
        s.limiter = Arc::new(RateLimiter::with_limits(1000, 1000, 1000, 1000, 2));
    });
    assert_eq!(send(&t.router, reap_req(Some("bad"))).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(send(&t.router, reap_req(Some("bad"))).await.0, StatusCode::UNAUTHORIZED);
    let (st, _, h) = send(&t.router, reap_req(Some("bad"))).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "guessing the token is throttled");
    assert!(h.contains_key("retry-after"));
    assert!(t.state.limiter.per_install.is_empty(), "the per-install limiter is not involved");
    // Another client is unaffected.
    let mut other = reap_req(Some("bad"));
    other.headers_mut().insert("fly-client-ip", "203.0.113.8".parse().unwrap());
    assert_eq!(send(&t.router, other).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_client_ip_source_applies_to_the_reap_limit() {
    // Behind Cloud Run the last X-Forwarded-For entry is the key, so a spoofed first
    // entry does not buy a fresh bucket.
    let t = app_custom(lazy_pool(), |s| {
        s.client_ip_source = ClientIpSource::CloudRun;
        s.reaper_mode = ReaperMode::External;
        s.reaper_token = Some(Arc::from(TOKEN));
        s.limiter = Arc::new(RateLimiter::with_limits(1000, 1000, 1000, 1000, 1));
    });
    let with_xff = |xff: &str| {
        Request::builder()
            .method("POST")
            .uri("/internal/reap")
            .header("x-forwarded-for", xff)
            .header("authorization", "Bearer bad")
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(send(&t.router, with_xff("1.1.1.1, 203.0.113.9")).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(send(&t.router, with_xff("2.2.2.2, 203.0.113.9")).await.0, StatusCode::TOO_MANY_REQUESTS);
}

#[cfg(has_db)]
mod with_db {
    use super::*;
    use chrono::{Duration, Utc};
    use sqlx::PgPool;

    #[sqlx::test(migrations = "./migrations")]
    async fn the_right_token_runs_one_pass_and_returns_counts(db: PgPool) {
        let t = external(db, Some(TOKEN));
        let old = Utc::now() - Duration::days(3);
        t.storage.insert_at("uploads/x/old-orphan.zip", vec![1], old);
        t.storage.insert_at("uploads/x/new-orphan.zip", vec![1], Utc::now());
        let (st, v, _) = send(&t.router, reap_req(Some(TOKEN))).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["orphan_objects"], 1);
        assert_eq!(v["pending_reports"], 0);
        assert_eq!(v["expired_reports"], 0);
        assert_eq!(v["empty_groups"], 0);
        assert_eq!(t.storage.keys(), vec!["uploads/x/new-orphan.zip".to_string()]);
        assert!(!t.state.reap_running.load(std::sync::atomic::Ordering::SeqCst), "the guard is released");
        // A second pass right after is fine.
        assert_eq!(send(&t.router, reap_req(Some(TOKEN))).await.0, StatusCode::OK);
    }
}

#[tokio::test]
async fn internal_paths_never_fall_through_to_the_dashboard() {
    // With the dashboard built, unmatched paths must still be 404, not index.html.
    let dir = std::env::temp_dir().join(format!("cliplite-diag-spa-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("index.html"), "<html>spa</html>").unwrap();
    for (mode, token) in
        [(ReaperMode::Internal, None), (ReaperMode::Internal, Some(TOKEN)), (ReaperMode::External, None)]
    {
        let dir = dir.clone();
        let t = app_custom(lazy_pool(), move |s| {
            let mut d = cliplite_diagnostics_api::dashboard::Dashboard::disabled();
            d.static_dir = Some(dir);
            s.dashboard = Arc::new(d);
            s.reaper_mode = mode;
            s.reaper_token = token.map(Arc::from);
        });
        // The dashboard is really being served here.
        let page = Request::builder().method("GET").uri("/login").body(Body::empty()).unwrap();
        assert_eq!(send(&t.router, page).await.0, StatusCode::OK);
        for uri in ["/internal/reap", "/internal/other", "/internal"] {
            for m in ["GET", "POST", "PUT", "DELETE"] {
                let r = Request::builder().method(m).uri(uri).body(Body::empty()).unwrap();
                assert_eq!(send(&t.router, r).await.0, StatusCode::NOT_FOUND, "{m} {uri}");
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
