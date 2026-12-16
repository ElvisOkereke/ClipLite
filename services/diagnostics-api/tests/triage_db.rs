//! `POST /internal/triage` against a real Postgres, with a fake issue tracker.
//! Compiled only when `DATABASE_URL` is set.
#![cfg(has_db)]

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use cliplite_diag::{complete_path, PATH_REPORTS};
use cliplite_diagnostics_api::config::ReaperMode;
use cliplite_diagnostics_api::github::{FakeIssues, IssueTracker};
use common::*;
use serde_json::{json, Value};
use sqlx::PgPool;

const TOKEN: &str = "reaper-token-0123456789-abcdefghij";
const REPO: &str = "ElvisOkereke/ClipLite";

fn triage_app(db: PgPool, fake: Option<Arc<FakeIssues>>) -> TestApp {
    app_custom(db, move |s| {
        s.reaper_mode = ReaperMode::External;
        s.reaper_token = Some(Arc::from(TOKEN));
        s.dashboard_base = "https://diag.example.com".into();
        s.issues = fake.map(|f| f as Arc<dyn IssueTracker>);
    })
}

fn treq(token: Option<&str>) -> Request<Body> {
    let mut b = Request::builder().method("POST").uri("/internal/triage").header("fly-client-ip", "203.0.113.7");
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    b.body(Body::empty()).unwrap()
}

async fn triage(t: &TestApp) -> (StatusCode, Value) {
    let (st, v, _) = send(&t.router, treq(Some(TOKEN))).await;
    (st, v)
}

/// Uploads and completes one report from a fresh install; returns (install id, report id).
async fn upload(t: &TestApp) -> (String, String) {
    upload_with(t, |_| {}).await
}

async fn upload_with(t: &TestApp, tune: impl FnOnce(&mut cliplite_diag::ReportManifest)) -> (String, String) {
    let i = Install::new();
    let mut m = manifest(&i.id);
    m.consent_version = Some(2);
    tune(&mut m);
    m.settings = json!({ "game": "VALORANT", "buffer_secs": 30 });
    let mut bm = m.clone();
    bm.install_id = String::new();
    let bundle = zip(&[
        ("manifest.json", &serde_json::to_vec(&bm).unwrap()),
        ("logs/app.log", b"INFO capturing VALORANT-Win64-Shipping.exe\n"),
    ]);
    let body = create_body(&m, bundle.len() as u64, &i.hash());
    let (st, v, _) = send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(body))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let id = v["report_id"].as_str().unwrap().to_string();
    t.storage.upload_presigned(v["upload_url"].as_str().unwrap(), &bundle).unwrap();
    let (st, v, _) = send(&t.router, req("POST", &complete_path(&id), Some(&i.secret), Some(json!({})))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    (i.id, id)
}

type GroupRow = (String, Option<String>, Option<String>, Option<String>);

/// (status, issue_url, regressed_on, regression_notified_on) of the only group.
async fn row(db: &PgPool) -> GroupRow {
    sqlx::query_as("SELECT status, issue_url, regressed_on, regression_notified_on FROM groups")
        .fetch_one(db)
        .await
        .unwrap()
}

#[sqlx::test]
async fn qualifying_group_gets_one_issue(db: PgPool) {
    let fake = Arc::new(FakeIssues::new(REPO));
    let t = triage_app(db.clone(), Some(fake.clone()));
    let mut planted = vec![];
    for _ in 0..3 {
        let (i, r) = upload(&t).await;
        planted.push(i);
        planted.push(r);
    }
    let (st, v) = triage(&t).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!((v["created"].as_i64(), v["commented"].as_i64()), (Some(1), Some(0)), "{v}");

    let created = fake.created.lock().unwrap().clone();
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].title, "[diagnostics] Low fps (25-50%) · nvidia · h264_nvenc · ddagrab");
    assert!(created[0].body.contains("Fingerprint: v1:"), "{}", created[0].body);
    assert_eq!(created[0].labels, vec!["bug".to_string(), "from-diagnostics".to_string()]);
    let body = &created[0].body;
    assert!(body.contains("3 reports") && body.contains("3 installs"), "{body}");
    for secret in planted.iter().map(String::as_str).chain(["VALORANT"]) {
        assert!(!body.contains(secret), "{secret} leaked into {body}");
    }
    assert!(body.contains("https://diag.example.com/groups/"), "{body}");

    let (status, url, ..) = row(&db).await;
    assert_eq!(status, "new", "status is left alone");
    assert_eq!(url.as_deref(), Some(format!("https://github.com/{REPO}/issues/1").as_str()));

    // A second pass creates nothing.
    let (_, v) = triage(&t).await;
    assert_eq!((v["created"].as_i64(), v["commented"].as_i64()), (Some(0), Some(0)), "{v}");
    assert_eq!(fake.created.lock().unwrap().len(), 1);
}

#[sqlx::test]
async fn hostile_group_text_never_reaches_the_public_issue(db: PgPool) {
    let fake = Arc::new(FakeIssues::new(REPO));
    let t = triage_app(db.clone(), Some(fake.clone()));
    for _ in 0..3 {
        upload_with(&t, |m| {
            m.fingerprint_inputs.error_template =
                Some("failed to write VALORANT-Win64-Shipping.exe to C:\\Games\\x".into());
            m.fingerprint_inputs.encoder = "VALORANT-Win64-Shipping.exe".into();
            m.fingerprint_inputs.capture_source = "C:\\Games\\x".into();
        })
        .await;
    }
    let title: String = sqlx::query_scalar("SELECT title FROM groups").fetch_one(&db).await.unwrap();
    assert!(title.contains("VALORANT"), "the stored title is the hostile one: {title}");
    let (_, v) = triage(&t).await;
    assert_eq!(v["created"].as_i64(), Some(1), "{v}");
    let c = fake.created.lock().unwrap()[0].clone();
    for text in [&c.title, &c.body] {
        for banned in ["VALORANT", "Shipping", "Games", "failed to write"] {
            assert!(!text.contains(banned), "{banned} in {text}");
        }
    }
    assert_eq!(c.title, "[diagnostics] Low fps (25-50%) · nvidia · other · other (error message on dashboard)");
}

#[sqlx::test]
async fn below_threshold_gets_none(db: PgPool) {
    let fake = Arc::new(FakeIssues::new(REPO));
    let t = triage_app(db.clone(), Some(fake.clone()));
    // Two reports from two installs: the report count is below 3.
    upload(&t).await;
    upload(&t).await;
    let (st, v) = triage(&t).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["created"].as_i64(), Some(0));
    assert!(fake.created.lock().unwrap().is_empty());
    assert_eq!(row(&db).await.1, None);
}

#[sqlx::test]
async fn one_install_is_below_the_install_threshold_even_with_many_reports(db: PgPool) {
    let fake = Arc::new(FakeIssues::new(REPO));
    let t = triage_app(db.clone(), Some(fake.clone()));
    for _ in 0..3 {
        upload(&t).await;
    }
    sqlx::query("UPDATE groups SET install_count = 1").execute(&db).await.unwrap();
    let (_, v) = triage(&t).await;
    assert_eq!(v["created"].as_i64(), Some(0), "{v}");
}

#[sqlx::test]
async fn only_consented_reports_count_toward_an_issue(db: PgPool) {
    let fake = Arc::new(FakeIssues::new(REPO));
    let t = triage_app(db.clone(), Some(fake.clone()));
    // Two consented reports plus two from older clients (NULL) and one at consent v1: the
    // group has 5 reports from 5 installs, but only 2 count, below the 3-report threshold.
    upload(&t).await;
    upload(&t).await;
    for v in [None, None, Some(1)] {
        upload_with(&t, |m| m.consent_version = v).await;
    }
    let (count, installs): (i64, i64) =
        sqlx::query_as("SELECT report_count, install_count FROM groups").fetch_one(&db).await.unwrap();
    assert_eq!((count, installs), (5, 5));
    let (_, v) = triage(&t).await;
    assert_eq!(v["created"].as_i64(), Some(0), "{v}");
    assert!(fake.created.lock().unwrap().is_empty());

    // One more consented report qualifies it, and the body counts the 3 consented ones only.
    upload(&t).await;
    let (_, v) = triage(&t).await;
    assert_eq!(v["created"].as_i64(), Some(1), "{v}");
    let body = fake.created.lock().unwrap()[0].body.clone();
    assert!(body.contains("3 reports from 3 installs"), "{body}");
    assert!(body.contains("sample of 3 reports"), "{body}");
}

#[sqlx::test]
async fn non_new_groups_are_not_triaged(db: PgPool) {
    let fake = Arc::new(FakeIssues::new(REPO));
    let t = triage_app(db.clone(), Some(fake.clone()));
    for _ in 0..3 {
        upload(&t).await;
    }
    sqlx::query("UPDATE groups SET status = 'known'").execute(&db).await.unwrap();
    let (_, v) = triage(&t).await;
    assert_eq!(v["created"].as_i64(), Some(0), "{v}");
}

#[sqlx::test]
async fn regressed_group_gets_one_comment(db: PgPool) {
    let fake = Arc::new(FakeIssues::new(REPO));
    let t = triage_app(db.clone(), Some(fake.clone()));
    for _ in 0..3 {
        upload(&t).await;
    }
    triage(&t).await;

    sqlx::query("UPDATE groups SET status = 'regressed', regressed_on = '1.5.0'").execute(&db).await.unwrap();
    let (_, v) = triage(&t).await;
    assert_eq!((v["created"].as_i64(), v["commented"].as_i64()), (Some(0), Some(1)), "{v}");
    {
        let comments = fake.comments.lock().unwrap();
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0].0, format!("https://github.com/{REPO}/issues/1"));
        assert_eq!(comments[0].1, "Seen again on 1.5.0. See the dashboard.");
    }
    let (status, _, regressed_on, notified) = row(&db).await;
    assert_eq!(status, "regressed", "status is left alone");
    assert_eq!((regressed_on.as_deref(), notified.as_deref()), (Some("1.5.0"), Some("1.5.0")));

    // The same regression is not announced twice.
    let (_, v) = triage(&t).await;
    assert_eq!(v["commented"].as_i64(), Some(0), "{v}");

    // A later regression on a newer version is.
    sqlx::query("UPDATE groups SET regressed_on = '1.6.0'").execute(&db).await.unwrap();
    let (_, v) = triage(&t).await;
    assert_eq!(v["commented"].as_i64(), Some(1), "{v}");
    assert_eq!(fake.comments.lock().unwrap().len(), 2);
    assert_eq!(row(&db).await.3.as_deref(), Some("1.6.0"));
}

#[sqlx::test]
async fn a_hostile_regressed_on_never_reaches_the_comment(db: PgPool) {
    let fake = Arc::new(FakeIssues::new(REPO));
    let t = triage_app(db.clone(), Some(fake.clone()));
    for _ in 0..3 {
        upload(&t).await;
    }
    triage(&t).await;
    sqlx::query("UPDATE groups SET status = 'regressed', regressed_on = '1.6.0-VALORANT'").execute(&db).await.unwrap();
    let (_, v) = triage(&t).await;
    assert_eq!(v["commented"].as_i64(), Some(1), "{v}");
    let comments = fake.comments.lock().unwrap();
    assert_eq!(comments[0].1, "Seen again on a newer version. See the dashboard.");
}

#[sqlx::test]
async fn regressed_group_without_an_issue_is_not_commented(db: PgPool) {
    let fake = Arc::new(FakeIssues::new(REPO));
    let t = triage_app(db.clone(), Some(fake.clone()));
    upload(&t).await;
    sqlx::query("UPDATE groups SET status = 'regressed', regressed_on = '1.5.0'").execute(&db).await.unwrap();
    let (_, v) = triage(&t).await;
    assert_eq!(v["commented"].as_i64(), Some(0), "{v}");
    assert!(fake.comments.lock().unwrap().is_empty());
}

#[sqlx::test]
async fn an_issue_in_another_repo_is_never_commented(db: PgPool) {
    let fake = Arc::new(FakeIssues::new(REPO));
    let t = triage_app(db.clone(), Some(fake.clone()));
    upload(&t).await;
    sqlx::query(
        "UPDATE groups SET status = 'regressed', regressed_on = '1.5.0',
         issue_url = 'https://github.com/someone/else/issues/9'",
    )
    .execute(&db)
    .await
    .unwrap();
    let (st, v) = triage(&t).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!((v["commented"].as_i64(), v["failed"].as_i64()), (Some(0), Some(0)), "{v}");
    assert!(fake.comments.lock().unwrap().is_empty());
    assert_eq!(row(&db).await.3, None);
}

#[sqlx::test]
async fn endpoint_404_without_github_token(db: PgPool) {
    let t = triage_app(db, None);
    assert_eq!(send(&t.router, treq(Some(TOKEN))).await.0, StatusCode::NOT_FOUND);
    assert_eq!(send(&t.router, treq(None)).await.0, StatusCode::NOT_FOUND);
}

#[sqlx::test]
async fn a_bad_token_is_401_and_does_no_work(db: PgPool) {
    let fake = Arc::new(FakeIssues::new(REPO));
    let t = triage_app(db, Some(fake.clone()));
    for r in [treq(None), treq(Some("wrong")), treq(Some(&format!("{TOKEN}x")))] {
        assert_eq!(send(&t.router, r).await.0, StatusCode::UNAUTHORIZED);
    }
    assert!(fake.created.lock().unwrap().is_empty());
}

#[sqlx::test]
async fn triage_is_limited_to_ten_per_hour_per_ip(db: PgPool) {
    let t = triage_app(db, Some(Arc::new(FakeIssues::new(REPO))));
    for _ in 0..10 {
        assert_eq!(send(&t.router, treq(Some(TOKEN))).await.0, StatusCode::OK);
    }
    assert_eq!(send(&t.router, treq(Some(TOKEN))).await.0, StatusCode::TOO_MANY_REQUESTS);
}
