//! Dashboard API tests against a real Postgres. Compiled only when `DATABASE_URL` is set
//! (see build.rs); CI provides one.
#![cfg(has_db)]

mod common;

use axum::http::StatusCode;
use cliplite_diag::{complete_path, PATH_REPORTS};
use common::*;
use serde_json::{json, Value};
use sqlx::PgPool;

const OWNER: u64 = 4242;

/// Uploads a report through the ingest API; returns its id.
async fn upload(d: &DashApp, i: &Install, m: &cliplite_diag::ReportManifest, bundle: &[u8]) -> String {
    let body = create_body(m, bundle.len() as u64, &i.hash());
    let (st, v, _) = send(&d.t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(body))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let id = v["report_id"].as_str().unwrap().to_string();
    d.t.storage.upload_presigned(v["upload_url"].as_str().unwrap(), bundle).unwrap();
    let (st, v, _) = send(&d.t.router, req("POST", &complete_path(&id), Some(&i.secret), Some(json!({})))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    id
}

async fn seeded(db: PgPool) -> (DashApp, String, String, Install) {
    let d = dash_app(db, &[OWNER], OWNER, None);
    let i = Install::new();
    let m = manifest(&i.id);
    let r1 = upload(&d, &i, &m, &clean_bundle(&m)).await;
    let i2 = Install::new();
    let mut m2 = manifest(&i2.id);
    m2.app_version = "1.5.0".into();
    m2.system.gpus[0].driver_version = "32.0.1".into();
    let log = (1..=7)
        .map(|n| {
            let level = if n % 3 == 0 { "WARN" } else { "INFO" };
            format!(r#"{{"timestamp":"2026-12-09T10:00:0{n}Z","level":"{level}","message":"line {n}"}}"#)
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut bm = m2.clone();
    bm.install_id = String::new();
    let bundle = zip(&[
        ("manifest.json", &serde_json::to_vec(&bm).unwrap()),
        ("logs/app.log", log.as_bytes()),
        ("logs/recorder.log", b"plain ERROR text line\n"),
    ]);
    let r2 = upload(&d, &i2, &m2, &bundle).await;
    (d, r1, r2, i)
}

fn cookie(d: &DashApp) -> String {
    d.session_cookie(OWNER)
}

async fn get(d: &DashApp, uri: &str) -> (StatusCode, Value, axum::http::HeaderMap) {
    send(&d.t.router, dreq("GET", uri, Some(&cookie(d)), None)).await
}

fn assert_no_secrets(v: &Value, i: &Install) {
    let s = v.to_string();
    assert!(!s.contains(&i.hash()), "secret hash exposed: {s}");
    assert!(!s.contains(&i.secret));
    assert!(!s.contains("secret_hash"));
}

#[sqlx::test(migrations = "./migrations")]
async fn download_presign_expires_5min(db: PgPool) {
    let (d, r1, _, _) = seeded(db).await;
    let (st, _, h) = get(&d, &format!("/api/reports/{r1}/download")).await;
    assert_eq!(st, StatusCode::FOUND);
    let loc = location(&h);
    assert!(loc.starts_with("https://fake-bucket.invalid/reports/"), "{loc}");
    assert!(loc.contains(&format!("{r1}.zip")), "{loc}");
    assert!(loc.contains("expires=300"), "{loc}");
    assert_eq!(h["cache-control"], "no-store");
    assert_eq!(h["referrer-policy"], "no-referrer");
    // Unknown report and malformed id.
    let (st, _, _) = get(&d, &format!("/api/reports/{}/download", uuid::Uuid::new_v4())).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(get(&d, "/api/reports/nope/download").await.0, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = "./migrations")]
async fn pending_reports_cannot_be_downloaded(db: PgPool) {
    let d = dash_app(db, &[OWNER], OWNER, None);
    let i = Install::new();
    let body = create_body(&manifest(&i.id), 100, &i.hash());
    let (_, v, _) = send(&d.t.router, req("POST", PATH_REPORTS, Some(&i.secret), Some(body))).await;
    let id = v["report_id"].as_str().unwrap();
    assert_eq!(get(&d, &format!("/api/reports/{id}/download")).await.0, StatusCode::CONFLICT);
    assert_eq!(get(&d, &format!("/api/reports/{id}/logs")).await.0, StatusCode::CONFLICT);
}

#[sqlx::test(migrations = "./migrations")]
async fn groups_list_with_counts_versions_and_trend(db: PgPool) {
    let (d, _, _, i) = seeded(db).await;
    let (st, v, h) = get(&d, "/api/groups").await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(h["cache-control"], "no-store");
    let groups = v["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    let g = &groups[0];
    assert_eq!(g["status"], "new");
    assert_eq!(g["report_count"], 2);
    assert_eq!(g["install_count"], 2);
    assert_eq!(g["versions"], json!(["1.4.0", "1.5.0"]));
    let trend = g["trend"].as_array().unwrap();
    assert_eq!(trend.len(), 14);
    assert_eq!(trend[13], 2, "both reports land today");
    assert_eq!(trend.iter().map(|x| x.as_i64().unwrap()).sum::<i64>(), 2);
    assert!(g["title"].as_str().unwrap().len() > 3);
    assert_no_secrets(&v, &i);

    // Filters.
    assert_eq!(get(&d, "/api/groups?status=known").await.1["groups"], json!([]));
    assert_eq!(get(&d, "/api/groups?status=new").await.1["groups"].as_array().unwrap().len(), 1);
    assert_eq!(get(&d, "/api/groups?since=2999-01-01").await.1["groups"], json!([]));
    assert_eq!(get(&d, "/api/groups?since=2000-01-01T00:00:00Z").await.1["groups"].as_array().unwrap().len(), 1);
    assert_eq!(get(&d, "/api/groups?status=bogus").await.0, StatusCode::BAD_REQUEST);
    assert_eq!(get(&d, "/api/groups?since=yesterday").await.0, StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrations = "./migrations")]
async fn group_detail_has_breakdowns_and_reports(db: PgPool) {
    let (d, r1, r2, i) = seeded(db).await;
    let gid = get(&d, "/api/groups").await.1["groups"][0]["id"].clone();
    let (st, v, _) = get(&d, &format!("/api/groups/{gid}")).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["group"]["id"], gid);
    let b = &v["breakdowns"];
    assert_eq!(b["total"], 2);
    assert_eq!(b["gpu"], json!([{ "value": "Test GPU", "count": 2 }]));
    let drivers = b["driver"].as_array().unwrap();
    assert_eq!(drivers.len(), 2);
    assert_eq!(b["app_version"].as_array().unwrap().len(), 2);
    assert_eq!(b["encoder"], json!([{ "value": "h264_nvenc", "count": 2 }]));
    let reports = v["reports"].as_array().unwrap();
    let ids: Vec<_> = reports.iter().map(|r| r["id"].as_str().unwrap()).collect();
    assert_eq!(ids, [r2.as_str(), r1.as_str()], "newest first");
    assert_eq!(reports[0]["app_version"], "1.5.0");
    assert_eq!(reports[0]["trigger"], "low_fps");
    assert_no_secrets(&v, &i);
    assert_eq!(get(&d, "/api/groups/999999").await.0, StatusCode::NOT_FOUND);
    assert_eq!(get(&d, "/api/groups/abc").await.0, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = "./migrations")]
async fn patch_group_updates_triage_fields(db: PgPool) {
    let (d, _, _, _) = seeded(db).await;
    let gid = get(&d, "/api/groups").await.1["groups"][0]["id"].as_i64().unwrap();
    let uri = format!("/api/groups/{gid}");
    let c = cookie(&d);
    let body = json!({
        "status": "fixed", "note": "nvenc init race", "issue_url": "https://github.com/o/r/issues/12", "fixed_in": "1.5.1"
    });
    let (st, v, _) = send(&d.t.router, dreq("PATCH", &uri, Some(&c), Some(body))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["status"], "fixed");
    assert_eq!(v["note"], "nvenc init race");
    assert_eq!(v["issue_url"], "https://github.com/o/r/issues/12");
    assert_eq!(v["fixed_in"], "1.5.1");
    // Absent fields are unchanged; null clears.
    let (st, v, _) = send(&d.t.router, dreq("PATCH", &uri, Some(&c), Some(json!({ "note": null })))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["status"], "fixed");
    assert_eq!(v["note"], Value::Null);
    assert_eq!(v["issue_url"], "https://github.com/o/r/issues/12");
    // Validation.
    for bad in [
        json!({ "status": "done" }),
        json!({ "issue_url": "javascript:alert(1)" }),
        json!({ "issue_url": "http://github.com/o/r/issues/1" }),
        json!({ "note": "x".repeat(5000) }),
        json!({ "unknown": 1 }),
        json!({ "fixed_in": "1.5 beta" }),
        json!({ "status": 3 }),
    ] {
        let (st, v, _) = send(&d.t.router, dreq("PATCH", &uri, Some(&c), Some(bad.clone()))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{bad} -> {v}");
    }
    let (st, _, _) =
        send(&d.t.router, dreq("PATCH", "/api/groups/999999", Some(&c), Some(json!({"status":"new"})))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = "./migrations")]
async fn report_detail_returns_the_manifest(db: PgPool) {
    let (d, r1, _, i) = seeded(db).await;
    let (st, v, _) = get(&d, &format!("/api/reports/{r1}")).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["id"], r1);
    assert_eq!(v["state"], "complete");
    assert_eq!(v["server_redacted"], false);
    assert_eq!(v["manifest"]["system"]["gpus"][0]["name"], "Test GPU");
    assert_eq!(v["manifest"]["trigger"]["kind"], "low_fps");
    assert!(v["group_title"].is_string());
    assert_no_secrets(&v, &i);
    assert_eq!(get(&d, &format!("/api/reports/{}", uuid::Uuid::new_v4())).await.0, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = "./migrations")]
async fn log_viewer_unzips_server_side_and_pages(db: PgPool) {
    let (d, _, r2, _) = seeded(db).await;
    let (st, v, _) = get(&d, &format!("/api/reports/{r2}/logs")).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["files"], json!(["logs/app.log", "logs/recorder.log"]));
    assert_eq!(v["file"], "logs/app.log");
    assert_eq!(v["total"], 7);
    assert_eq!(v["lines"].as_array().unwrap().len(), 7);
    assert_eq!(v["next_offset"], Value::Null);
    assert_eq!(v["truncated"], false);
    assert_eq!(v["lines"][2], json!({ "n": 3, "ts": "2026-12-09T10:00:03Z", "level": "WARN", "msg": "line 3" }));

    let (_, v, _) = get(&d, &format!("/api/reports/{r2}/logs?file=logs/app.log&offset=5&limit=10")).await;
    assert_eq!(v["offset"], 5);
    assert_eq!(v["lines"].as_array().unwrap().len(), 2);
    assert_eq!(v["lines"][0]["n"], 6);

    let (_, v, _) = get(&d, &format!("/api/reports/{r2}/logs?file=logs/recorder.log")).await;
    assert_eq!(v["lines"][0]["level"], "ERROR");

    let (st, _, _) = get(&d, &format!("/api/reports/{r2}/logs?file=manifest.json")).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _, _) = get(&d, &format!("/api/reports/{r2}/logs?limit=100000")).await;
    assert_eq!(st, StatusCode::OK, "limit is clamped, not refused");
}

#[sqlx::test(migrations = "./migrations")]
async fn log_viewer_refuses_oversized_bundles(db: PgPool) {
    let (d, r1, _, _) = seeded(db.clone()).await;
    let key: String = sqlx::query_scalar("SELECT object_key FROM reports WHERE id = $1::uuid")
        .bind(&r1)
        .fetch_one(&db)
        .await
        .unwrap();
    // A stored object over the bundle cap (cannot happen through ingestion) is not unzipped.
    d.t.storage.insert(&key, vec![0u8; (cliplite_diagnostics_api::MAX_BUNDLE_BYTES + 1) as usize]);
    let (st, v, _) = get(&d, &format!("/api/reports/{r1}/logs")).await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{v}");
}

#[sqlx::test(migrations = "./migrations")]
async fn log_viewer_pages_a_newline_bomb_within_budget(db: PgPool) {
    let d = dash_app(db, &[OWNER], OWNER, None);
    let i = Install::new();
    let m = manifest(&i.id);
    let mut bm = m.clone();
    bm.install_id = String::new();
    // 3 million empty lines: a few KB compressed.
    let bomb = "\n".repeat(3_000_000);
    let bundle = zip(&[("manifest.json", &serde_json::to_vec(&bm).unwrap()), ("logs/app.log", bomb.as_bytes())]);
    assert!(bundle.len() < 100_000);
    let id = upload(&d, &i, &m, &bundle).await;

    let resp = tower::ServiceExt::oneshot(
        d.t.router.clone(),
        dreq("GET", &format!("/api/reports/{id}/logs?limit=1000000"), Some(&cookie(&d)), None),
    )
    .await
    .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = http_body_util::BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
    assert!(body.len() <= cliplite_diagnostics_api::logs::PAGE_BYTE_BUDGET + 4096, "{} bytes", body.len());
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["total"], 3_000_000);
    let n = v["lines"].as_array().unwrap().len();
    assert!(n > 0 && n <= cliplite_diagnostics_api::logs::MAX_PAGE);
    assert_eq!(v["next_offset"], n);

    let (st, v, _) = get(&d, &format!("/api/reports/{id}/logs?offset=2999999")).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["lines"].as_array().unwrap().len(), 1);
    assert_eq!(v["next_offset"], Value::Null);
}

async fn insert_agent_run(db: &PgPool, issue: i32, started: &str, est: f64, reserved: f64, pr_url: Option<&str>) {
    sqlx::query(
        "INSERT INTO agent_runs (issue_number, label, model, started_at, est_usd, reserved_usd, pr_url, outcome,
                                 llm_requests, cap_usd, token_hash)
         VALUES ($1, 'agent:fix', 'claude-x', $2::timestamptz, $3::float8, $4::float8, $5, 'pr', 3, 5, 'secrethash' || $1::text)",
    )
    .bind(issue)
    .bind(started)
    .bind(est)
    .bind(reserved)
    .bind(pr_url)
    .execute(db)
    .await
    .unwrap();
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_runs_requires_session(db: PgPool) {
    let d = dash_app(db, &[OWNER], OWNER, None);
    let (st, _, _) = send(&d.t.router, dreq("GET", "/api/agent-runs", None, None)).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _, _) = get(&d, "/api/agent-runs").await;
    assert_eq!(st, StatusCode::OK);
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_runs_lists_newest_first_with_month_spend(db: PgPool) {
    // Old row (before this UTC month) is listed but not counted; a row from a later
    // day sorts first.
    insert_agent_run(&db, 1, "2000-01-15T00:00:00Z", 9.0, 0.0, None).await;
    let month_start: String = sqlx::query_scalar(
        "SELECT to_char(date_trunc('month', now() AT TIME ZONE 'UTC'), 'YYYY-MM-DD\"T\"00:00:00\"Z\"')",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    insert_agent_run(&db, 2, &month_start, 1.25, 0.0, Some("https://github.com/ElvisOkereke/ClipLite/pull/9")).await;
    insert_agent_run(&db, 3, &month_start, 0.5, 0.75, None).await;
    sqlx::query("UPDATE agent_runs SET started_at = started_at + interval '1 second' WHERE issue_number = 3")
        .execute(&db)
        .await
        .unwrap();
    let d = dash_app(db, &[OWNER], OWNER, None);
    let (st, v, h) = get(&d, "/api/agent-runs").await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(h["cache-control"], "no-store");
    assert_eq!(v["cap_usd"], 50.0);
    assert_eq!(v["spent_usd"], 2.5);
    assert!(v["month"].as_str().unwrap().len() == 7);
    let runs = v["runs"].as_array().unwrap();
    let issues: Vec<i64> = runs.iter().map(|r| r["issue_number"].as_i64().unwrap()).collect();
    assert_eq!(issues, [3, 2, 1]);
    assert_eq!(runs[0]["in_flight"], true);
    assert_eq!(runs[1]["in_flight"], false);
    assert_eq!(runs[1]["est_usd"], 1.25);
    assert_eq!(runs[1]["pr_url"], "https://github.com/ElvisOkereke/ClipLite/pull/9");
    assert_eq!(runs[1]["llm_requests"], 3);
    assert_eq!(runs[1]["cap_usd"], 5.0);
    assert_eq!(runs[1]["outcome"], "pr");
    for k in ["id", "label", "model", "started_at", "finished_at"] {
        assert!(runs[1].get(k).is_some(), "missing {k}");
    }
    let s = v.to_string();
    for secret in ["secrethash", "token_hash", "evidence"] {
        assert!(!s.contains(secret), "{secret} leaked");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn agent_runs_returns_only_newest_50(db: PgPool) {
    for n in 1..=55 {
        insert_agent_run(&db, n, "2000-01-01T00:00:00Z", 0.0, 0.0, None).await;
    }
    let d = dash_app(db, &[OWNER], OWNER, None);
    let (_, v, _) = get(&d, "/api/agent-runs").await;
    assert_eq!(v["runs"].as_array().unwrap().len(), 50);
}
