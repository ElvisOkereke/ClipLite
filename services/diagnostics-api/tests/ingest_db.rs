//! Handler tests against a real Postgres (`#[sqlx::test]` creates a fresh database per
//! test). Compiled only when `DATABASE_URL` is set (see build.rs); CI provides one.
#![cfg(has_db)]

mod common;

use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use chrono::{Duration, Utc};
use cliplite_diag::{complete_path, delete_install_path, fingerprint, PATH_REPORTS, PATH_SEEN_AGAIN};
use common::*;
use serde_json::{json, Value};
use sqlx::{PgPool, Row};

/// Create a report; returns (report_id, upload_url, upload_headers).
async fn create(t: &TestApp, i: &Install, bundle_len: u64) -> (String, String, Value) {
    let body = create_body(&manifest(&i.id), bundle_len, &i.hash());
    let (st, v, _) = send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(body))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    (
        v["report_id"].as_str().unwrap().to_string(),
        v["upload_url"].as_str().unwrap().to_string(),
        v["upload_headers"].clone(),
    )
}

/// Create, upload `bundle` through the presigned URL, complete.
async fn full_upload(t: &TestApp, i: &Install, bundle: &[u8]) -> String {
    let (id, url, _) = create(t, i, bundle.len() as u64).await;
    t.storage.upload_presigned(&url, bundle).unwrap();
    let (st, v, _) = send(&t.router, req("POST", &complete_path(&id), Some(&i.secret), Some(json!({})))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    id
}

/// Like `full_upload`, with a custom manifest (another fingerprint).
async fn full_upload_manifest(t: &TestApp, i: &Install, m: &cliplite_diag::ReportManifest) -> String {
    let bundle = clean_bundle(m);
    let body = create_body(m, bundle.len() as u64, &i.hash());
    let (st, v, _) = send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(body))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let id = v["report_id"].as_str().unwrap().to_string();
    t.storage.upload_presigned(v["upload_url"].as_str().unwrap(), &bundle).unwrap();
    let (st, v, _) = send(&t.router, req("POST", &complete_path(&id), Some(&i.secret), Some(json!({})))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    id
}

fn seen_body(i: &Install, fp: &str, n: u32) -> Value {
    json!({ "install_id": i.id, "fingerprint": fp, "app_version": "1.4.0", "count": n })
}

async fn count(db: &PgPool, sql: &str) -> i64 {
    sqlx::query_scalar::<_, i64>(sql).fetch_one(db).await.unwrap()
}

async fn group_counts(db: &PgPool) -> (i64, i64) {
    let row = sqlx::query("SELECT report_count, install_count FROM groups").fetch_one(db).await.unwrap();
    (row.get("report_count"), row.get("install_count"))
}

#[sqlx::test(migrations = "./migrations")]
async fn create_registers_install_and_presigns_put(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    let (id, url, headers) = create(&t, &i, 1234).await;
    assert!(uuid::Uuid::parse_str(&id).is_ok());
    assert_eq!(headers["content-length"], "1234");
    let p = t.storage.presigned_for(&url).unwrap();
    assert_eq!(p.content_length, 1234);
    assert_eq!(p.expires.as_secs(), 600);
    assert!(p.key.starts_with(&format!("uploads/{}/", i.id)), "{}", p.key);

    let row = sqlx::query("SELECT secret_hash, deleted_at IS NULL AS live FROM installs WHERE id = $1::uuid")
        .bind(&i.id)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>("secret_hash"), i.hash());
    assert!(row.get::<bool, _>("live"));
    let state: String =
        sqlx::query_scalar("SELECT state FROM reports WHERE id = $1::uuid").bind(&id).fetch_one(&db).await.unwrap();
    assert_eq!(state, "pending");
}

#[sqlx::test(migrations = "./migrations")]
async fn upload_url_enforces_content_length(db: PgPool) {
    let t = app(db);
    let i = Install::new();
    let (_, url, _) = create(&t, &i, 100).await;
    assert!(t.storage.upload_presigned(&url, &[0u8; 101]).is_err());
}

#[sqlx::test(migrations = "./migrations")]
async fn fingerprint_computed_server_side(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    let mut body = create_body(&manifest(&i.id), 100, &i.hash());
    // A client-supplied fingerprint anywhere is ignored.
    body["fingerprint"] = json!("v1:0000000000000000000000000000000000000000000000000000000000000000");
    body["manifest"]["fingerprint"] = json!("v1:ffff");
    let (st, v, _) = send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(body))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let row = sqlx::query(
        "SELECT g.fingerprint, g.fp_version FROM groups g JOIN reports r ON r.group_id = g.id WHERE r.id = $1::uuid",
    )
    .bind(v["report_id"].as_str().unwrap())
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("fingerprint"), fingerprint(&inputs()));
    assert_eq!(row.get::<i32, _>("fp_version"), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn same_fingerprint_shares_a_group(db: PgPool) {
    let t = app(db.clone());
    let (a, b) = (Install::new(), Install::new());
    full_upload(&t, &a, &clean_bundle(&manifest(&a.id))).await;
    full_upload(&t, &b, &clean_bundle(&manifest(&b.id))).await;
    assert_eq!(count(&db, "SELECT count(*) FROM groups").await, 1);
    assert_eq!(group_counts(&db).await, (2, 2));
}

#[sqlx::test(migrations = "./migrations")]
async fn stored_manifest_is_leak_redacted(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    let mut m = manifest(&i.id);
    m.note = Some(r"crashed in C:\Users\Jane Q Doe\Videos, mail jane@example.com".into());
    let (st, v, _) =
        send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(create_body(&m, 100, &i.hash())))).await;
    assert_eq!(st, StatusCode::OK);
    let stored: Value = sqlx::query_scalar("SELECT manifest FROM reports WHERE id = $1::uuid")
        .bind(v["report_id"].as_str().unwrap())
        .fetch_one(&db)
        .await
        .unwrap();
    let s = stored.to_string();
    assert!(!s.contains("Jane Q Doe") && !s.contains("jane@example.com"), "{s}");
    // Versions are not mistaken for IPs.
    assert_eq!(stored["system"]["gpus"][0]["driver_version"], "31.0.15.3742");
}

#[sqlx::test(migrations = "./migrations")]
async fn create_with_another_secret_for_a_known_install_401(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    create(&t, &i, 100).await;
    let impostor = Install { id: i.id.clone(), secret: "f".repeat(64) };
    let body = create_body(&manifest(&i.id), 100, &impostor.hash());
    let (st, _, _) = send(&t.router, req("POST", PATH_REPORTS, Some(&impostor.secret), Some(body))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(count(&db, "SELECT count(*) FROM reports").await, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn complete_happy_path_moves_the_bundle_and_counts(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    let bundle = clean_bundle(&manifest(&i.id));
    let id = full_upload(&t, &i, &bundle).await;
    let row = sqlx::query(
        "SELECT state, server_redacted, object_key, completed_at IS NOT NULL AS done FROM reports WHERE id = $1::uuid",
    )
    .bind(&id)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("state"), "complete");
    assert!(!row.get::<bool, _>("server_redacted"));
    assert!(row.get::<bool, _>("done"));
    let key: String = row.get("object_key");
    assert_eq!(key, format!("reports/{}/{}.zip", i.id, id));
    assert_eq!(t.storage.keys(), vec![key.clone()], "the client-writable upload key is gone");
    // A rebuilt copy with the same content.
    assert_eq!(unzip(&t.storage.get_bytes(&key).unwrap()), unzip(&bundle));
    // A repeated complete is idempotent.
    let (st, _, _) = send(&t.router, req("POST", &complete_path(&id), Some(&i.secret), Some(json!({})))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(group_counts(&db).await, (1, 1));
}

#[sqlx::test(migrations = "./migrations")]
async fn complete_redacts_leaks_and_flags(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    let manifest_json = serde_json::to_vec_pretty(&manifest("")).unwrap();
    let log: &[u8] =
        b"INFO saved C:\\Users\\Jane Q Doe\\Videos\\clip.mp4\nERROR contact jane@example.com from 192.168.1.20\n";
    let bundle = zip(&[("manifest.json", &manifest_json), ("logs/app.log", log)]);
    let id = full_upload(&t, &i, &bundle).await;

    let row = sqlx::query("SELECT state, server_redacted, object_key FROM reports WHERE id = $1::uuid")
        .bind(&id)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>("state"), "redacted");
    assert!(row.get::<bool, _>("server_redacted"));
    let key: String = row.get("object_key");
    assert_eq!(t.storage.keys(), vec![key.clone()], "the original upload is deleted");
    let stored = unzip(&t.storage.get_bytes(&key).unwrap());
    let all: String = stored.iter().map(|(_, d)| String::from_utf8_lossy(d).into_owned()).collect();
    for leak in ["Jane Q Doe", "jane@example.com", "192.168.1.20"] {
        assert!(!all.contains(leak), "{leak} survived: {all}");
    }
    // The manifest went through the JSON redactor: driver versions survive.
    let (_, m) = stored.iter().find(|(n, _)| n == "manifest.json").unwrap();
    let m: Value = serde_json::from_slice(m).unwrap();
    assert_eq!(m["system"]["gpus"][0]["driver_version"], "31.0.15.3742");
}

#[sqlx::test(migrations = "./migrations")]
async fn complete_without_object_rejected(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    let (id, _, _) = create(&t, &i, 100).await;
    let (st, v, _) = send(&t.router, req("POST", &complete_path(&id), Some(&i.secret), Some(json!({})))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(v["code"], "upload_missing");
    assert_eq!(count(&db, "SELECT count(*) FROM reports").await, 0, "nothing stored");
    assert_eq!(count(&db, "SELECT coalesce(sum(report_count), 0)::bigint FROM groups").await, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn complete_with_wrong_size_rejected(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    let (id, url, _) = create(&t, &i, 100).await;
    // Bypass the signed length (a misbehaving bucket) to test the server's own check.
    let key = t.storage.presigned_for(&url).unwrap().key;
    t.storage.insert(&key, vec![1u8; 50]);
    let (st, v, _) = send(&t.router, req("POST", &complete_path(&id), Some(&i.secret), Some(json!({})))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(v["code"], "size_mismatch");
    assert!(t.storage.keys().is_empty());
    assert_eq!(count(&db, "SELECT count(*) FROM reports").await, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn complete_with_a_non_zip_rejected(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    let junk = vec![7u8; 64];
    let (id, url, _) = create(&t, &i, junk.len() as u64).await;
    t.storage.upload_presigned(&url, &junk).unwrap();
    let (st, v, _) = send(&t.router, req("POST", &complete_path(&id), Some(&i.secret), Some(json!({})))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(v["code"], "invalid_bundle");
    assert!(t.storage.keys().is_empty());
    assert_eq!(count(&db, "SELECT count(*) FROM reports").await, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn complete_with_wrong_secret_401(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    let bundle = clean_bundle(&manifest(&i.id));
    let (id, url, _) = create(&t, &i, bundle.len() as u64).await;
    t.storage.upload_presigned(&url, &bundle).unwrap();
    let (st, _, _) = send(&t.router, req("POST", &complete_path(&id), Some(&"0".repeat(64)), Some(json!({})))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _, _) = send(&t.router, req("POST", &complete_path(&id), None, Some(json!({})))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let state: String = sqlx::query_scalar("SELECT state FROM reports").fetch_one(&db).await.unwrap();
    assert_eq!(state, "pending");
}

#[sqlx::test(migrations = "./migrations")]
async fn complete_unknown_report_404(db: PgPool) {
    let t = app(db);
    let i = Install::new();
    let path = complete_path(&uuid::Uuid::new_v4().to_string());
    let (st, _, _) = send(&t.router, req("POST", &path, Some(&i.secret), Some(json!({})))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = "./migrations")]
async fn complete_after_delete_rejected(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    let bundle = clean_bundle(&manifest(&i.id));
    let (id, url, _) = create(&t, &i, bundle.len() as u64).await;
    t.storage.upload_presigned(&url, &bundle).unwrap();
    // "Delete my data" while the upload is in flight.
    let (st, _, _) = send(&t.router, req("DELETE", &delete_install_path(&i.id), Some(&i.secret), None)).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, v, _) = send(&t.router, req("POST", &complete_path(&id), Some(&i.secret), Some(json!({})))).await;
    assert_eq!(st, StatusCode::GONE, "{v}");
    assert_eq!(count(&db, "SELECT count(*) FROM reports").await, 0);
    assert!(t.storage.keys().is_empty());
}

#[sqlx::test(migrations = "./migrations")]
async fn create_for_deleted_install_410(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    create(&t, &i, 100).await;
    let (st, _, _) = send(&t.router, req("DELETE", &delete_install_path(&i.id), Some(&i.secret), None)).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let body = create_body(&manifest(&i.id), 100, &i.hash());
    let (st, v, _) = send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(body))).await;
    assert_eq!(st, StatusCode::GONE);
    assert_eq!(v["code"], "gone");
    assert_eq!(count(&db, "SELECT count(*) FROM reports").await, 0);
    let seen = seen_body(&i, &fingerprint(&inputs()), 1);
    let (st, _, _) = send(&t.router, req("POST", PATH_SEEN_AGAIN, Some(&i.secret), Some(seen))).await;
    assert_eq!(st, StatusCode::GONE);
    let (st, _, _) = send(&t.router, req("DELETE", &delete_install_path(&i.id), Some(&i.secret), None)).await;
    assert_eq!(st, StatusCode::GONE);
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_install_removes_rows_and_objects(db: PgPool) {
    let t = app(db.clone());
    let (i, other) = (Install::new(), Install::new());
    full_upload(&t, &i, &clean_bundle(&manifest(&i.id))).await;
    full_upload(&t, &other, &clean_bundle(&manifest(&other.id))).await;
    let (_, url, _) = create(&t, &i, 10).await; // uploaded but never completed
    t.storage.upload_presigned(&url, &[1u8; 10]).unwrap();
    let seen = seen_body(&i, &fingerprint(&inputs()), 3);
    let (st, _, _) = send(&t.router, req("POST", PATH_SEEN_AGAIN, Some(&i.secret), Some(seen))).await;
    assert!(st.is_success());

    let (st, _, _) = send(&t.router, req("DELETE", &delete_install_path(&i.id), Some(&i.secret), None)).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert_eq!(count(&db, &format!("SELECT count(*) FROM reports WHERE install_id = '{}'", i.id)).await, 0);
    assert_eq!(count(&db, &format!("SELECT count(*) FROM report_seen WHERE install_id = '{}'", i.id)).await, 0);
    let deleted = format!("SELECT count(*) FROM installs WHERE id = '{}' AND deleted_at IS NOT NULL", i.id);
    assert_eq!(count(&db, &deleted).await, 1);
    assert!(t.storage.keys().iter().all(|k| !k.contains(&i.id)), "{:?}", t.storage.keys());
    assert_eq!(t.storage.keys().len(), 1, "the other install's bundle stays");
    assert_eq!(group_counts(&db).await, (1, 1));
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_with_wrong_secret_401_and_keeps_data(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    full_upload(&t, &i, &clean_bundle(&manifest(&i.id))).await;
    let (st, _, _) = send(&t.router, req("DELETE", &delete_install_path(&i.id), Some(&"a".repeat(64)), None)).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _, _) = send(&t.router, req("DELETE", &delete_install_path(&i.id), None, None)).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(count(&db, "SELECT count(*) FROM reports").await, 1);
    assert_eq!(count(&db, "SELECT count(*) FROM installs WHERE deleted_at IS NULL").await, 1);
    assert_eq!(t.storage.keys().len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_unknown_install_404(db: PgPool) {
    let t = app(db);
    let i = Install::new();
    let (st, _, _) = send(&t.router, req("DELETE", &delete_install_path(&i.id), Some(&i.secret), None)).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = "./migrations")]
async fn seen_again_increments(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    full_upload(&t, &i, &clean_bundle(&manifest(&i.id))).await;
    let fp = fingerprint(&inputs());
    for n in [2, 3] {
        let (st, v, _) =
            send(&t.router, req("POST", PATH_SEEN_AGAIN, Some(&i.secret), Some(seen_body(&i, &fp, n)))).await;
        assert!(st.is_success(), "{st} {v}");
    }
    assert_eq!(count(&db, "SELECT count FROM report_seen").await, 5);
    assert_eq!(group_counts(&db).await, (6, 1));
}

#[sqlx::test(migrations = "./migrations")]
async fn seen_again_with_wrong_secret_401_and_stores_nothing(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    full_upload(&t, &i, &clean_bundle(&manifest(&i.id))).await;
    let seen = seen_body(&i, &fingerprint(&inputs()), 1);
    let (st, _, _) = send(&t.router, req("POST", PATH_SEEN_AGAIN, Some(&"b".repeat(64)), Some(seen.clone()))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _, _) = send(&t.router, req("POST", PATH_SEEN_AGAIN, None, Some(seen))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(count(&db, "SELECT count(*) FROM report_seen").await, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn seen_again_rejects_a_malformed_fingerprint(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    full_upload(&t, &i, &clean_bundle(&manifest(&i.id))).await;
    let (st, _, _) =
        send(&t.router, req("POST", PATH_SEEN_AGAIN, Some(&i.secret), Some(seen_body(&i, "whatever", 1)))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(count(&db, "SELECT count(*) FROM report_seen").await, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn rate_limit_429(db: PgPool) {
    let t = app_with_limits(db.clone(), 3, 1000);
    let i = Install::new();
    for _ in 0..3 {
        create(&t, &i, 100).await;
    }
    let body = create_body(&manifest(&i.id), 100, &i.hash());
    let (st, v, h) = send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(body))).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert!(v["retry_after_s"].as_u64().unwrap() >= 1);
    assert!(h.contains_key("retry-after"));
    assert_eq!(count(&db, "SELECT count(*) FROM reports").await, 3, "the rejected request stored nothing");
    // Another install is unaffected.
    create(&t, &Install::new(), 100).await;
}

#[sqlx::test(migrations = "./migrations")]
async fn reaper_removes_stale_pending_reports_and_orphans(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    let done = full_upload(&t, &i, &clean_bundle(&manifest(&i.id))).await;
    let (stale, stale_url, _) = create(&t, &i, 10).await;
    t.storage.upload_presigned(&stale_url, &[1u8; 10]).unwrap();
    let (fresh, _, _) = create(&t, &i, 10).await;
    let old = Utc::now() - Duration::hours(25);
    sqlx::query("UPDATE reports SET created_at = $1 WHERE id = $2::uuid")
        .bind(old)
        .bind(&stale)
        .execute(&db)
        .await
        .unwrap();
    // Abandoned objects with no completed row: one old, one recent.
    t.storage.insert_at("uploads/x/old-orphan.zip", vec![1], old);
    t.storage.insert_at("uploads/x/new-orphan.zip", vec![1], Utc::now());
    // Age every other object, so only row state decides (the completed bundle must survive).
    for k in t.storage.keys() {
        if k != "uploads/x/new-orphan.zip" {
            t.storage.set_modified(&k, old);
        }
    }

    let stats = cliplite_diagnostics_api::reaper::reap_once(&t.state, Utc::now()).await.unwrap();
    assert_eq!(stats.pending_reports, 1);

    let ids: Vec<String> = sqlx::query_scalar("SELECT id::text FROM reports").fetch_all(&db).await.unwrap();
    let mut ids = ids;
    ids.sort();
    let mut want = vec![done.clone(), fresh.clone()];
    want.sort();
    assert_eq!(ids, want);
    let keys = t.storage.keys();
    assert!(keys.contains(&format!("reports/{}/{}.zip", i.id, done)));
    assert!(keys.contains(&"uploads/x/new-orphan.zip".to_string()));
    assert!(!keys.iter().any(|k| k.contains(&stale) || k.contains("old-orphan")), "{keys:?}");
}

#[sqlx::test(migrations = "./migrations")]
async fn reaper_drops_groups_left_empty(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    let (stale, _, _) = create(&t, &i, 10).await;
    sqlx::query("UPDATE reports SET created_at = now() - interval '25 hours' WHERE id = $1::uuid")
        .bind(&stale)
        .execute(&db)
        .await
        .unwrap();
    cliplite_diagnostics_api::reaper::reap_once(&t.state, Utc::now()).await.unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM groups").await, 0);
}

/// Collects every log line written while the test runs.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn logs_never_contain_the_secret_or_presigned_urls(db: PgPool) {
    let cap = Capture::default();
    let w = cap.clone();
    let sub = tracing_subscriber::fmt().with_max_level(tracing::Level::TRACE).with_writer(move || w.clone()).finish();
    let _guard = tracing::subscriber::set_default(sub);

    let t = app(db.clone());
    let i = Install::new();
    let bundle = clean_bundle(&manifest(&i.id));
    let (id, url, _) = create(&t, &i, bundle.len() as u64).await;
    t.storage.upload_presigned(&url, &bundle).unwrap();
    send(&t.router, req("POST", &complete_path(&id), Some(&i.secret), Some(json!({})))).await;
    send(&t.router, req("POST", &complete_path(&id), Some(&"c".repeat(64)), Some(json!({})))).await;
    send(&t.router, req("DELETE", &delete_install_path(&i.id), Some(&i.secret), None)).await;

    let logs = String::from_utf8(cap.0.lock().unwrap().clone()).unwrap();
    assert!(!logs.is_empty(), "requests are logged");
    assert!(!logs.contains(&i.secret), "secret logged");
    assert!(!logs.contains(&"c".repeat(64)), "wrong secret logged");
    assert!(!logs.contains(&url), "presigned URL logged");
    assert!(!logs.to_lowercase().contains("signature"), "signature logged");
}

#[sqlx::test(migrations = "./migrations")]
async fn seen_again_for_a_foreign_fingerprint_404_and_changes_nothing(db: PgPool) {
    let t = app(db.clone());
    let (a, b) = (Install::new(), Install::new());
    full_upload(&t, &a, &clean_bundle(&manifest(&a.id))).await;
    let mut mb = manifest(&b.id);
    mb.fingerprint_inputs.trigger = cliplite_diag::TriggerKind::Crash;
    full_upload_manifest(&t, &b, &mb).await;
    let before: Vec<(i64, i64)> =
        sqlx::query_as("SELECT report_count, install_count FROM groups ORDER BY id").fetch_all(&db).await.unwrap();
    // b never reported a's fingerprint.
    let (st, _, _) = send(
        &t.router,
        req("POST", PATH_SEEN_AGAIN, Some(&b.secret), Some(seen_body(&b, &fingerprint(&inputs()), 500))),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(count(&db, "SELECT count(*) FROM report_seen").await, 0);
    let after: Vec<(i64, i64)> =
        sqlx::query_as("SELECT report_count, install_count FROM groups ORDER BY id").fetch_all(&db).await.unwrap();
    assert_eq!(before, after);
}

#[sqlx::test(migrations = "./migrations")]
async fn seen_again_for_an_unknown_fingerprint_404(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    full_upload(&t, &i, &clean_bundle(&manifest(&i.id))).await;
    let unknown = format!("v1:{}", "ab".repeat(32));
    let (st, _, _) =
        send(&t.router, req("POST", PATH_SEEN_AGAIN, Some(&i.secret), Some(seen_body(&i, &unknown, 1)))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(count(&db, "SELECT count(*) FROM report_seen").await, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn seen_again_needs_a_completed_report(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    create(&t, &i, 100).await; // pending only
    let (st, _, _) =
        send(&t.router, req("POST", PATH_SEEN_AGAIN, Some(&i.secret), Some(seen_body(&i, &fingerprint(&inputs()), 1))))
            .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(count(&db, "SELECT count(*) FROM report_seen").await, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn seen_again_count_is_capped_at_1000(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    full_upload(&t, &i, &clean_bundle(&manifest(&i.id))).await;
    let fp = fingerprint(&inputs());
    for _ in 0..3 {
        let (st, _, _) =
            send(&t.router, req("POST", PATH_SEEN_AGAIN, Some(&i.secret), Some(seen_body(&i, &fp, 1000)))).await;
        assert!(st.is_success());
    }
    assert_eq!(count(&db, "SELECT count FROM report_seen").await, 1000);
    assert_eq!(group_counts(&db).await, (1001, 1));
}

#[sqlx::test(migrations = "./migrations")]
async fn wrong_bearer_does_not_spend_the_victims_budget(db: PgPool) {
    let t = app_with_limits(db.clone(), 3, 1000);
    let victim = Install::new();
    create(&t, &victim, 100).await;
    let impostor = Install { id: victim.id.clone(), secret: "e".repeat(64) };
    for _ in 0..5 {
        let body = create_body(&manifest(&victim.id), 100, &impostor.hash());
        let (st, _, _) = send(&t.router, req("POST", PATH_REPORTS, Some(&impostor.secret), Some(body))).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
    }
    create(&t, &victim, 100).await;
    create(&t, &victim, 100).await;
}

#[sqlx::test(migrations = "./migrations")]
async fn global_create_ceiling_429(db: PgPool) {
    let t = app_custom(db.clone(), |s| {
        s.limiter = std::sync::Arc::new(cliplite_diagnostics_api::RateLimiter::with_global(1000, 1000, 2));
    });
    create(&t, &Install::new(), 100).await;
    create(&t, &Install::new(), 100).await;
    let i = Install::new();
    let body = create_body(&manifest(&i.id), 100, &i.hash());
    let (st, v, h) = send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(body))).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "{v}");
    assert!(h.contains_key("retry-after"));
    assert_eq!(count(&db, "SELECT count(*) FROM reports").await, 2);
}

#[sqlx::test(migrations = "./migrations")]
async fn concurrent_completes_keep_the_bundle(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    let bundle = clean_bundle(&manifest(&i.id));
    let (id, url, _) = create(&t, &i, bundle.len() as u64).await;
    t.storage.upload_presigned(&url, &bundle).unwrap();
    let path = complete_path(&id);
    let (a, b) = tokio::join!(
        send(&t.router, req("POST", &path, Some(&i.secret), Some(json!({})))),
        send(&t.router, req("POST", &path, Some(&i.secret), Some(json!({})))),
    );
    assert_eq!((a.0, b.0), (StatusCode::OK, StatusCode::OK), "{} {}", a.1, b.1);
    let key = format!("reports/{}/{}.zip", i.id, id);
    assert_eq!(t.storage.keys(), vec![key.clone()]);
    assert_eq!(unzip(&t.storage.get_bytes(&key).unwrap()), unzip(&bundle));
    let state: String = sqlx::query_scalar("SELECT state FROM reports").fetch_one(&db).await.unwrap();
    assert_eq!(state, "complete");
    assert_eq!(group_counts(&db).await, (1, 1));
}

#[sqlx::test(migrations = "./migrations")]
async fn complete_is_refused_while_every_scan_slot_is_busy(db: PgPool) {
    let t = app_custom(db.clone(), |s| {
        s.scan_permits = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
        s.scan_wait = std::time::Duration::from_millis(50);
    });
    let i = Install::new();
    let bundle = clean_bundle(&manifest(&i.id));
    let (id, url, _) = create(&t, &i, bundle.len() as u64).await;
    t.storage.upload_presigned(&url, &bundle).unwrap();
    let (st, v, h) = send(&t.router, req("POST", &complete_path(&id), Some(&i.secret), Some(json!({})))).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "{v}");
    assert_eq!(v["code"], "busy");
    assert!(h.contains_key("retry-after"));
    let state: String = sqlx::query_scalar("SELECT state FROM reports").fetch_one(&db).await.unwrap();
    assert_eq!(state, "pending");
}

#[sqlx::test(migrations = "./migrations")]
async fn failed_auth_does_not_spend_the_global_create_ceiling(db: PgPool) {
    let t = app_custom(db.clone(), |s| {
        s.limiter = std::sync::Arc::new(cliplite_diagnostics_api::RateLimiter::with_global(1000, 1000, 2));
    });
    let victim = Install::new();
    create(&t, &victim, 100).await;
    let impostor = Install { id: victim.id.clone(), secret: "d".repeat(64) };
    for _ in 0..5 {
        let body = create_body(&manifest(&victim.id), 100, &impostor.hash());
        let (st, _, _) = send(&t.router, req("POST", PATH_REPORTS, Some(&impostor.secret), Some(body))).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
    }
    create(&t, &Install::new(), 100).await;
    let i = Install::new();
    let body = create_body(&manifest(&i.id), 100, &i.hash());
    let (st, _, _) = send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(body))).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(count(&db, &format!("SELECT count(*) FROM installs WHERE id = '{}'", i.id)).await, 0, "rolled back");
}

#[sqlx::test(migrations = "./migrations")]
async fn create_gives_up_on_a_locked_install_with_429_busy(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    create(&t, &i, 100).await;
    // A complete scanning a bundle holds this share lock.
    let mut holder = db.begin().await.unwrap();
    sqlx::query("SELECT id FROM installs WHERE id = $1::uuid FOR SHARE")
        .bind(&i.id)
        .execute(&mut *holder)
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let body = create_body(&manifest(&i.id), 100, &i.hash());
    let (st, v, h) = send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(body))).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "{v}");
    assert_eq!(v["code"], "busy");
    assert_eq!(v["retry_after_s"], 30);
    assert!(h.contains_key("retry-after"));
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    holder.rollback().await.unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM reports").await, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn seen_again_needs_a_completed_report_of_the_same_app_version(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    full_upload(&t, &i, &clean_bundle(&manifest(&i.id))).await; // app_version 1.4.0
    let fp = fingerprint(&inputs());
    for v in ["1.5.0", "1.4.1", "0.0.1"] {
        let body = json!({ "install_id": i.id, "fingerprint": fp, "app_version": v, "count": 1000 });
        let (st, _, _) = send(&t.router, req("POST", PATH_SEEN_AGAIN, Some(&i.secret), Some(body))).await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{v}");
    }
    assert_eq!(count(&db, "SELECT count(*) FROM report_seen").await, 0);
    assert_eq!(group_counts(&db).await, (1, 1));
}

#[sqlx::test(migrations = "./migrations")]
async fn complete_does_not_spend_the_per_install_budget(db: PgPool) {
    // The create paid for the report; its complete must succeed with an empty bucket.
    let t = app_with_limits(db.clone(), 1, 1000);
    let i = Install::new();
    let bundle = clean_bundle(&manifest(&i.id));
    let (id, url, _) = create(&t, &i, bundle.len() as u64).await;
    t.storage.upload_presigned(&url, &bundle).unwrap();
    let path = complete_path(&id);
    let (st, v, _) = send(&t.router, req("POST", &path, Some(&i.secret), Some(json!({})))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    // A retried complete is also free.
    let (st, v, _) = send(&t.router, req("POST", &path, Some(&i.secret), Some(json!({})))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    // Creates are still limited.
    let body = create_body(&manifest(&i.id), 100, &i.hash());
    let (st, _, _) = send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(body))).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
}

#[sqlx::test(migrations = "./migrations")]
async fn complete_is_still_limited_per_ip(db: PgPool) {
    let t = app_with_limits(db.clone(), 1000, 1);
    let i = Install::new();
    // The per-IP bucket is spent by the create.
    let bundle = clean_bundle(&manifest(&i.id));
    let body = create_body(&manifest(&i.id), bundle.len() as u64, &i.hash());
    let (st, v, _) = send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(body))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let id = v["report_id"].as_str().unwrap().to_string();
    let (st, _, _) = send(&t.router, req("POST", &complete_path(&id), Some(&i.secret), Some(json!({})))).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_clears_the_title_of_a_triaged_group_left_empty(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    full_upload(&t, &i, &clean_bundle(&manifest(&i.id))).await;
    let title: String = sqlx::query_scalar("SELECT title FROM groups").fetch_one(&db).await.unwrap();
    assert_ne!(title, cliplite_diagnostics_api::grouping::DELETED_TITLE);
    sqlx::query("UPDATE groups SET status = 'fixed', note = 'triaged'").execute(&db).await.unwrap();

    let (st, _, _) = send(&t.router, req("DELETE", &delete_install_path(&i.id), Some(&i.secret), None)).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let row = sqlx::query("SELECT title, note, report_count FROM groups").fetch_one(&db).await.unwrap();
    assert_eq!(row.get::<String, _>("title"), cliplite_diagnostics_api::grouping::DELETED_TITLE);
    assert_eq!(row.get::<Option<String>, _>("note").as_deref(), Some("triaged"), "the owner's triage stays");
    assert_eq!(row.get::<i64, _>("report_count"), 0);

    // A new report for the same problem brings a title back.
    let other = Install::new();
    full_upload(&t, &other, &clean_bundle(&manifest(&other.id))).await;
    let again: String = sqlx::query_scalar("SELECT title FROM groups").fetch_one(&db).await.unwrap();
    assert_eq!(again, title);
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_keeps_the_title_of_a_group_others_still_report(db: PgPool) {
    let t = app(db.clone());
    let (i, other) = (Install::new(), Install::new());
    full_upload(&t, &i, &clean_bundle(&manifest(&i.id))).await;
    full_upload(&t, &other, &clean_bundle(&manifest(&other.id))).await;
    let title: String = sqlx::query_scalar("SELECT title FROM groups").fetch_one(&db).await.unwrap();
    let (st, _, _) = send(&t.router, req("DELETE", &delete_install_path(&i.id), Some(&i.secret), None)).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let after: String = sqlx::query_scalar("SELECT title FROM groups").fetch_one(&db).await.unwrap();
    assert_eq!(after, title);
}

#[sqlx::test(migrations = "./migrations")]
async fn one_ip_cannot_take_more_than_its_share_of_creates(db: PgPool) {
    let t = app_custom(db, |s| {
        s.limiter = Arc::new(cliplite_diagnostics_api::RateLimiter::with_limits(1000, 1000, 6, 1000, 10));
    });
    for _ in 0..6 {
        let i = Install::new();
        create(&t, &i, 1000).await;
    }
    let i = Install::new();
    let body = create_body(&manifest(&i.id), 1000, &i.hash());
    let (st, v, h) = send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(body.clone()))).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "{v}");
    assert!(h.contains_key("retry-after"));
    // Another client (and the global ceiling) is unaffected.
    let mut other = req("POST", PATH_REPORTS, Some(&i.secret), Some(body));
    other.headers_mut().insert("fly-client-ip", "203.0.113.99".parse().unwrap());
    assert_eq!(send(&t.router, other).await.0, StatusCode::OK);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_per_ip_create_429_does_not_spend_the_install_budget(db: PgPool) {
    // Install budget 2, per-IP create budget 1.
    let t = app_custom(db, |s| {
        s.limiter = Arc::new(cliplite_diagnostics_api::RateLimiter::with_limits(2, 1000, 1, 1000, 10));
    });
    let i = Install::new();
    create(&t, &i, 1000).await; // spends 1 install token and the IP's only create token
    let body = create_body(&manifest(&i.id), 1000, &i.hash());
    let (st, _, _) = send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(body.clone()))).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "over the per-IP create limit");
    // Had that rejection taken an install token, none would be left for this one.
    let mut other_ip = req("POST", PATH_REPORTS, Some(&i.secret), Some(body));
    other_ip.headers_mut().insert("fly-client-ip", "203.0.113.50".parse().unwrap());
    assert_eq!(send(&t.router, other_ip).await.0, StatusCode::OK);
}

// ---------------------------------------------------------------------------------------
// Consent version and regression reopen

async fn create_with(t: &TestApp, i: &Install, m: &cliplite_diag::ReportManifest) -> StatusCode {
    let body = create_body(m, 100, &i.hash());
    send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(body))).await.0
}

#[sqlx::test(migrations = "./migrations")]
async fn stores_consent_version_from_manifest(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    let mut m = manifest(&i.id);
    m.consent_version = Some(2);
    assert_eq!(create_with(&t, &i, &m).await, StatusCode::OK);
    let v: Option<i32> = sqlx::query_scalar("SELECT consent_version FROM reports").fetch_one(&db).await.unwrap();
    assert_eq!(v, Some(2));
}

#[sqlx::test(migrations = "./migrations")]
async fn old_client_without_consent_version_stores_null(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    let m = manifest(&i.id);
    let mut body = create_body(&m, 100, &i.hash());
    assert!(body["manifest"].get("consent_version").is_none(), "None is not serialized");
    body["manifest"].as_object_mut().unwrap().remove("consent_version");
    let (st, v, _) = send(&t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(body))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let v: Option<i32> = sqlx::query_scalar("SELECT consent_version FROM reports").fetch_one(&db).await.unwrap();
    assert_eq!(v, None);
}

async fn group_state(db: &PgPool) -> (String, Option<String>, Option<String>) {
    let row = sqlx::query("SELECT status, fixed_in, regressed_on FROM groups").fetch_one(db).await.unwrap();
    (row.get("status"), row.get("fixed_in"), row.get("regressed_on"))
}

#[sqlx::test(migrations = "./migrations")]
async fn report_on_fixed_version_marks_group_regressed(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    assert_eq!(create_with(&t, &i, &manifest(&i.id)).await, StatusCode::OK);
    sqlx::query("UPDATE groups SET status = 'fixed', fixed_in = '1.5.0'").execute(&db).await.unwrap();

    let mut m = manifest(&i.id);
    m.app_version = "1.5.0".into();
    full_upload_manifest(&t, &i, &m).await;
    let (status, fixed_in, regressed_on) = group_state(&db).await;
    assert_eq!(status, "regressed");
    assert_eq!(fixed_in.as_deref(), Some("1.5.0"));
    assert_eq!(regressed_on.as_deref(), Some("1.5.0"));
}

#[sqlx::test(migrations = "./migrations")]
async fn pending_report_does_not_reopen(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    assert_eq!(create_with(&t, &i, &manifest(&i.id)).await, StatusCode::OK);
    sqlx::query("UPDATE groups SET status = 'fixed', fixed_in = '1.5.0'").execute(&db).await.unwrap();

    let mut m = manifest(&i.id);
    m.app_version = "1.5.0".into();
    assert_eq!(create_with(&t, &i, &m).await, StatusCode::OK);
    let (status, _, regressed_on) = group_state(&db).await;
    assert_eq!(status, "fixed", "an unverified pending report must not reopen");
    assert_eq!(regressed_on, None);
}

#[sqlx::test(migrations = "./migrations")]
async fn consent_version_out_of_range_stores_null(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    let mut m = manifest(&i.id);
    m.consent_version = Some(u32::MAX);
    assert_eq!(create_with(&t, &i, &m).await, StatusCode::OK);
    let v: Option<i32> = sqlx::query_scalar("SELECT consent_version FROM reports").fetch_one(&db).await.unwrap();
    assert_eq!(v, None);
}

#[sqlx::test(migrations = "./migrations")]
async fn report_on_older_version_keeps_fixed(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    assert_eq!(create_with(&t, &i, &manifest(&i.id)).await, StatusCode::OK);
    sqlx::query("UPDATE groups SET status = 'fixed', fixed_in = '1.5.0'").execute(&db).await.unwrap();

    let mut m = manifest(&i.id);
    m.app_version = "1.4.9".into();
    full_upload_manifest(&t, &i, &m).await;
    let (status, _, regressed_on) = group_state(&db).await;
    assert_eq!(status, "fixed");
    assert_eq!(regressed_on, None);
}

#[sqlx::test(migrations = "./migrations")]
async fn fixed_group_without_fixed_in_is_not_reopened(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    assert_eq!(create_with(&t, &i, &manifest(&i.id)).await, StatusCode::OK);
    sqlx::query("UPDATE groups SET status = 'fixed'").execute(&db).await.unwrap();
    full_upload_manifest(&t, &i, &manifest(&i.id)).await;
    assert_eq!(group_state(&db).await.0, "fixed");
}

#[sqlx::test(migrations = "./migrations")]
async fn seen_again_on_fixed_version_marks_group_regressed(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    full_upload(&t, &i, &clean_bundle(&manifest(&i.id))).await;
    sqlx::query("UPDATE groups SET status = 'fixed', fixed_in = '1.4.0'").execute(&db).await.unwrap();
    let fp = fingerprint(&inputs());
    let (st, v, _) = send(&t.router, req("POST", PATH_SEEN_AGAIN, Some(&i.secret), Some(seen_body(&i, &fp, 1)))).await;
    assert!(st.is_success(), "{st} {v}");
    let (status, _, regressed_on) = group_state(&db).await;
    assert_eq!(status, "regressed");
    assert_eq!(regressed_on.as_deref(), Some("1.4.0"));
}

#[sqlx::test(migrations = "./migrations")]
async fn seen_again_on_older_version_keeps_fixed(db: PgPool) {
    let t = app(db.clone());
    let i = Install::new();
    full_upload(&t, &i, &clean_bundle(&manifest(&i.id))).await;
    sqlx::query("UPDATE groups SET status = 'fixed', fixed_in = '1.5.0'").execute(&db).await.unwrap();
    let fp = fingerprint(&inputs());
    let (st, _, _) = send(&t.router, req("POST", PATH_SEEN_AGAIN, Some(&i.secret), Some(seen_body(&i, &fp, 1)))).await;
    assert!(st.is_success());
    assert_eq!(group_state(&db).await.0, "fixed");
}
