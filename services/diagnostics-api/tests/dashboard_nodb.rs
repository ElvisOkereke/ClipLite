//! Dashboard auth tests that never reach the database.
mod common;

use std::sync::atomic::Ordering;

use axum::http::StatusCode;
use common::*;
use serde_json::json;

const OWNER: u64 = 4242;

fn session_set(h: &axum::http::HeaderMap) -> bool {
    cookie_pair(h, "cl_session").is_some_and(|p| p.len() > "cl_session=".len())
}

#[tokio::test]
async fn allowlist_empty_rejects() {
    let d = dash_app(lazy_pool(), &[], OWNER, None);
    let (st, _, h) = oauth_login(&d, "good").await;
    assert_eq!(st, StatusCode::FOUND);
    assert_eq!(location(&h), "/login?error=not_allowed");
    assert!(!session_set(&h), "{:?}", set_cookies(&h));
    // Even a correctly signed session is refused while the list is empty.
    let (st, _, _) = send(&d.t.router, dreq("GET", "/api/me", Some(&d.session_cookie(OWNER)), None)).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn non_allowlisted_rejected() {
    let d = dash_app(lazy_pool(), &[999], OWNER, None);
    let (st, _, h) = oauth_login(&d, "good").await;
    assert_eq!(st, StatusCode::FOUND);
    assert_eq!(location(&h), "/login?error=not_allowed");
    assert!(!session_set(&h));
    assert_eq!(d.github.calls.load(Ordering::SeqCst), 1);
    let (st, _, _) = send(&d.t.router, dreq("GET", "/api/me", Some(&d.session_cookie(OWNER)), None)).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn allowlisted_login_sets_a_7_day_session() {
    let d = dash_app(lazy_pool(), &[1, OWNER], OWNER, None);
    let (st, _, h) = oauth_login(&d, "good").await;
    assert_eq!(st, StatusCode::FOUND);
    assert_eq!(location(&h), "/");
    let all = set_cookies(&h);
    let session = all.iter().find(|c| c.starts_with("cl_session=")).expect("session cookie");
    for attr in ["Path=/", "Max-Age=604800", "HttpOnly", "Secure", "SameSite=Lax"] {
        assert!(session.contains(attr), "{session}");
    }
    // The state cookie is single-use: cleared on the callback.
    assert!(all.iter().any(|c| c.starts_with("cl_oauth_state=;") && c.contains("Max-Age=0")), "{all:?}");
    let cookie = cookie_pair(&h, "cl_session").unwrap();
    let (st, v, _) = send(&d.t.router, dreq("GET", "/api/me", Some(&cookie), None)).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v, json!({ "github_id": OWNER, "login": "octo-owner" }));
}

#[tokio::test]
async fn login_redirects_to_github_with_state() {
    let d = dash_app(lazy_pool(), &[OWNER], OWNER, None);
    let (st, _, h) = send(&d.t.router, dreq("GET", "/auth/login", None, None)).await;
    assert_eq!(st, StatusCode::FOUND);
    let loc = url::Url::parse(&location(&h)).unwrap();
    assert_eq!(loc.as_str().split('?').next().unwrap(), "https://github.com/login/oauth/authorize");
    let q: std::collections::HashMap<_, _> = loc.query_pairs().into_owned().collect();
    assert_eq!(q["client_id"], "test-client-id");
    assert_eq!(q["redirect_uri"], format!("{BASE}/auth/callback"));
    assert_eq!(q["state"].len(), 64);
    let state_cookie = set_cookies(&h).into_iter().find(|c| c.starts_with("cl_oauth_state=")).unwrap();
    for attr in ["Path=/auth/callback", "Max-Age=600", "HttpOnly", "Secure", "SameSite=Lax"] {
        assert!(state_cookie.contains(attr), "{state_cookie}");
    }
    // Two logins never share a state.
    let (_, _, h2) = send(&d.t.router, dreq("GET", "/auth/login", None, None)).await;
    assert_ne!(location(&h), location(&h2));
}

#[tokio::test]
async fn callback_requires_matching_state() {
    let d = dash_app(lazy_pool(), &[OWNER], OWNER, None);
    let (_, _, h) = send(&d.t.router, dreq("GET", "/auth/login", None, None)).await;
    let cookie = cookie_pair(&h, "cl_oauth_state").unwrap();
    // Wrong state, no cookie, no state.
    for (uri, c) in [
        ("/auth/callback?code=good&state=forged", Some(cookie.as_str())),
        ("/auth/callback?code=good&state=abc", None),
        ("/auth/callback?code=good", Some(cookie.as_str())),
    ] {
        let (st, _, h) = send(&d.t.router, dreq("GET", uri, c, None)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{uri}");
        assert!(!session_set(&h));
    }
    assert_eq!(d.github.calls.load(Ordering::SeqCst), 0, "GitHub is never called without a valid state");
}

#[tokio::test]
async fn callback_with_bad_code_or_denial_is_rejected() {
    let d = dash_app(lazy_pool(), &[OWNER], OWNER, None);
    let (st, _, h) = oauth_login(&d, "bad").await;
    assert_eq!(st, StatusCode::FOUND);
    assert_eq!(location(&h), "/login?error=github");
    assert!(!session_set(&h));
    let (st, _, h) = send(&d.t.router, dreq("GET", "/auth/callback?error=access_denied&state=x", None, None)).await;
    assert_eq!(st, StatusCode::FOUND);
    assert_eq!(location(&h), "/login?error=denied");
}

#[tokio::test]
async fn api_requires_session() {
    let d = dash_app(lazy_pool(), &[OWNER], OWNER, None);
    let rid = uuid::Uuid::new_v4();
    let api = [
        ("GET", "/api/me".to_string()),
        ("GET", "/api/groups".to_string()),
        ("GET", "/api/groups?status=new&since=2026-12-01".to_string()),
        ("GET", "/api/groups/1".to_string()),
        ("GET", "/api/agent-runs".to_string()),
        ("PATCH", "/api/groups/1".to_string()),
        ("GET", format!("/api/reports/{rid}")),
        ("GET", format!("/api/reports/{rid}/download")),
        ("GET", format!("/api/reports/{rid}/logs")),
        ("GET", "/api/anything-else".to_string()),
    ];
    let forged = "cl_session=eyJ1aWQiOjQyNDIsImxvZ2luIjoieCIsImV4cCI6OTk5OTk5OTk5OTl9.AAAA";
    for (m, uri) in &api {
        for cookie in [None, Some(forged)] {
            let body = (*m == "PATCH").then(|| json!({ "status": "known" }));
            let (st, v, _) = send(&d.t.router, dreq(m, uri, cookie, body)).await;
            assert_eq!(st, StatusCode::UNAUTHORIZED, "{m} {uri} {cookie:?}");
            assert_eq!(v["code"], "unauthorized");
        }
    }
    // Pages redirect to the login page instead.
    for page in ["/", "/groups/1", &format!("/reports/{rid}"), "/agent"] {
        let (st, _, h) = send(&d.t.router, dreq("GET", page, None, None)).await;
        assert_eq!(st, StatusCode::FOUND, "{page}");
        assert_eq!(location(&h), "/login");
    }
}

#[tokio::test]
async fn patch_requires_csrf_defence() {
    let d = dash_app(lazy_pool(), &[OWNER], OWNER, None);
    let cookie = d.session_cookie(OWNER);
    let cases: [&[(&str, &str)]; 3] = [
        &[],
        &[("x-cliplite-csrf", "1"), ("origin", "https://evil.example")],
        &[("x-cliplite-csrf", "1"), ("sec-fetch-site", "cross-site")],
    ];
    for headers in cases {
        let mut b = axum::http::Request::builder()
            .method("PATCH")
            .uri("/api/groups/1")
            .header("cookie", &cookie)
            .header("content-type", "application/json");
        for (k, v) in headers {
            b = b.header(*k, *v);
        }
        let r = b.body(axum::body::Body::from(r#"{"status":"known"}"#)).unwrap();
        let (st, v, _) = send(&d.t.router, r).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{headers:?}");
        assert_eq!(v["code"], "csrf");
    }
}

#[tokio::test]
async fn logout_clears_the_session() {
    let d = dash_app(lazy_pool(), &[OWNER], OWNER, None);
    let cookie = d.session_cookie(OWNER);
    let (st, _, h) = send(&d.t.router, dreq("POST", "/auth/logout", Some(&cookie), None)).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let all = set_cookies(&h);
    assert!(all.iter().any(|c| c.starts_with("cl_session=;") && c.contains("Max-Age=0")), "{all:?}");
    // Logout is state-changing: it needs the CSRF header too.
    let r = axum::http::Request::builder()
        .method("POST")
        .uri("/auth/logout")
        .header("cookie", &cookie)
        .body(axum::body::Body::empty())
        .unwrap();
    assert_eq!(send(&d.t.router, r).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn static_dashboard_serves_pages_and_public_assets() {
    let dir = std::env::temp_dir().join(format!("cliplite-dash-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    std::fs::write(dir.join("index.html"), "<!doctype html><title>ClipLite triage</title>").unwrap();
    std::fs::write(dir.join("assets/app-123.js"), "console.log(1)").unwrap();
    std::fs::write(dir.join("favicon.svg"), "<svg/>").unwrap();
    let d = dash_app(lazy_pool(), &[OWNER], OWNER, Some(dir.clone()));

    let get = |uri: &str, cookie: Option<String>| {
        let r = dreq("GET", uri, cookie.as_deref(), None);
        let router = d.t.router.clone();
        async move {
            let resp = tower::ServiceExt::oneshot(router, r).await.unwrap();
            let st = resp.status();
            let h = resp.headers().clone();
            let body = http_body_util::BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
            (st, h, String::from_utf8_lossy(&body).to_string())
        }
    };
    // Public: the login page, built assets, favicon, privacy notice.
    let (st, h, body) = get("/login", None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(body.contains("ClipLite triage"));
    assert!(h["content-security-policy"].to_str().unwrap().contains("default-src 'self'"));
    assert_eq!(get("/assets/app-123.js", None).await.0, StatusCode::OK);
    assert_eq!(get("/favicon.svg", None).await.0, StatusCode::OK);
    let (st, h, body) = get("/privacy", None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(h["content-type"].to_str().unwrap().starts_with("text/plain"));
    assert!(body.to_lowercase().contains("diagnostics"), "{body}");
    // Signed in: the app shell for every page route.
    let cookie = Some(d.session_cookie(OWNER));
    for page in ["/", "/groups/7", "/reports/abc", "/agent"] {
        let (st, h, body) = get(page, cookie.clone()).await;
        assert_eq!(st, StatusCode::OK, "{page}");
        assert!(body.contains("ClipLite triage"));
        assert_eq!(h["cache-control"], "no-store");
    }
    // No directory escapes through the assets route.
    assert_eq!(get("/assets/../index.html", None).await.0, StatusCode::NOT_FOUND);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn hsts_only_when_the_public_url_is_https() {
    let d = dash_app(lazy_pool(), &[OWNER], OWNER, None);
    for uri in ["/login", "/api/me", "/healthz"] {
        let (_, _, h) = send(&d.t.router, dreq("GET", uri, None, None)).await;
        assert_eq!(h["strict-transport-security"], "max-age=31536000", "{uri}");
    }
    let plain = app_custom(lazy_pool(), |s| {
        s.dashboard = std::sync::Arc::new(Dashboard {
            public_base_url: url::Url::parse("http://localhost:5174").unwrap(),
            ..Dashboard::disabled()
        });
    });
    let (_, _, h) = send(&plain.router, dreq("GET", "/login", None, None)).await;
    assert!(h.get("strict-transport-security").is_none());
}
