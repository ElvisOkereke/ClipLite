//! Triage: turns diagnostics groups into GitHub issues and announces regressions on them.
//!
//! A group qualifies for an issue when `status = 'new'`, it has no `issue_url` yet and it has
//! enough installs and reports. Creating the issue only stores `issue_url` (the status stays,
//! and a stored URL means the group never qualifies again). A regressed group with an issue
//! gets one comment per `regressed_on` version, tracked by `regression_notified_on`.
//!
//! Issue bodies are built from counts and bucketed system facts only. They never carry game
//! or app names, install or report ids, log text, the fingerprint or the owner's notes; every
//! free-text value is allowlisted before it is counted, and the finished text goes through
//! [`cliplite_diag::leak::redact_leaks`] as a backstop.

use std::collections::BTreeMap;

use anyhow::Context;
use cliplite_diag::leak::redact_leaks;
use serde::Serialize;
use serde_json::Value;
use sqlx::Row;

use crate::github::IssueTracker;
use crate::routes::dashboard_api::{group_row, version_cmp, GroupSummary, GROUP_COLS};
use crate::AppState;

/// Labels on every opened issue.
pub const ISSUE_LABELS: [&str; 2] = ["bug", "from-diagnostics"];
/// Issues one pass opens at most (the rest wait for the next pass), so a backlog cannot
/// flood the tracker.
pub const MAX_CREATES_PER_PASS: i64 = 10;
/// Completed reports sampled for a group's histogram.
const HISTOGRAM_SAMPLE: i64 = 1000;
/// Most rows one histogram section lists.
const TOP: usize = 8;
const MAX_TITLE_CHARS: usize = 200;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct TriageStats {
    pub created: u32,
    pub commented: u32,
    /// Issues or comments that GitHub or the database refused; retried on the next pass.
    pub failed: u32,
}

/// Counts of the systems a group's reports came from, from each manifest's `system` object.
#[derive(Debug, Default, Clone)]
pub struct Histogram {
    sampled: u64,
    gpu_vendor: BTreeMap<String, u64>,
    gpu_family: BTreeMap<String, u64>,
    driver_major: BTreeMap<String, u64>,
    windows_build: BTreeMap<String, u64>,
    encoder: BTreeMap<String, u64>,
    capture: BTreeMap<String, u64>,
}

/// Vendor names a GPU family may start with: anything else (free text) is not reported.
const FAMILY_VENDORS: [&str; 7] = ["nvidia", "amd", "intel", "ati", "microsoft", "qualcomm", "apple"];

/// The first two whitespace-separated tokens of a GPU name ("NVIDIA GeForce RTX 4070" gives
/// "NVIDIA GeForce"); "unknown" when the name is empty.
pub fn gpu_family(name: &str) -> String {
    let tokens: Vec<&str> = name.split_whitespace().take(2).collect();
    if tokens.is_empty() {
        "unknown".into()
    } else {
        tokens.join(" ")
    }
}

/// A family that starts with a known vendor and has only plain characters; else "other".
fn safe_family(name: &str) -> String {
    let family = gpu_family(name);
    let first = family.split(' ').next().unwrap_or("").to_ascii_lowercase();
    let plain = family.len() <= 40 && family.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '(' | ')'));
    if family == "unknown" || (FAMILY_VENDORS.contains(&first.as_str()) && plain) {
        family
    } else {
        "other".into()
    }
}

/// ffmpeg-style identifiers (`h264_nvenc`, `ddagrab`): lowercase letters, digits and `_`.
fn safe_ident(s: &str) -> String {
    let ok =
        !s.is_empty() && s.len() <= 24 && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if ok {
        s.to_string()
    } else {
        "other".into()
    }
}

/// Digits and dots only (`10.0.19045`).
fn safe_build(s: &str) -> String {
    let ok = !s.is_empty()
        && s.len() <= 20
        && s.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && s.bytes().next().is_some_and(|b| b.is_ascii_digit());
    if ok {
        s.to_string()
    } else {
        "other".into()
    }
}

fn bump(m: &mut BTreeMap<String, u64>, key: String) {
    *m.entry(key).or_default() += 1;
}

impl Histogram {
    /// Counts one report's manifest (the stored JSON); a manifest without usable system data
    /// is skipped. Only bucketed values are kept (see the module docs).
    pub fn add_manifest(&mut self, manifest: &Value) {
        let Some(sys) = manifest.get("system").filter(|s| s.is_object()) else { return };
        let str_of = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
        let gpus = sys.get("gpus").and_then(Value::as_array);
        let gpu = gpus.and_then(|g| {
            g.iter().find(|x| x.get("drives_display").and_then(Value::as_bool) == Some(true)).or_else(|| g.first())
        });
        let Some(gpu) = gpu else { return };
        self.sampled += 1;
        let vendor = str_of(gpu, "vendor");
        let vendor = if matches!(vendor.as_str(), "nvidia" | "amd" | "intel") { vendor } else { "other".into() };
        bump(&mut self.gpu_vendor, vendor);
        bump(&mut self.gpu_family, safe_family(&str_of(gpu, "name")));
        let driver = str_of(gpu, "driver_version");
        let major = driver.split('.').next().unwrap_or("");
        let major = if !major.is_empty() && major.len() <= 4 && major.bytes().all(|b| b.is_ascii_digit()) {
            major.to_string()
        } else {
            "other".into()
        };
        bump(&mut self.driver_major, major);
        bump(&mut self.windows_build, safe_build(&str_of(sys, "os_build")));
        bump(&mut self.encoder, safe_ident(&str_of(sys, "encoder_used")));
        bump(&mut self.capture, safe_ident(&str_of(sys, "capture_source")));
    }

    fn section(out: &mut String, title: &str, m: &BTreeMap<String, u64>) {
        if m.is_empty() {
            return;
        }
        let mut rows: Vec<(&String, &u64)> = m.iter().collect();
        rows.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        out.push_str(&format!("\n**{title}**\n"));
        for (k, n) in rows.into_iter().take(TOP) {
            out.push_str(&format!("- {k}: {n}\n"));
        }
    }
}

fn plural(n: i64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Plain version strings only (`1.4.0`, `1.5.0-beta.1`).
fn safe_version(v: &str) -> Option<&str> {
    let ok = !v.is_empty()
        && v.len() <= 32
        && v.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'_'));
    ok.then_some(v)
}

/// The markdown body of a group's issue: counts, dates, versions, the system histogram and a
/// dashboard link. See the module docs for what it never contains.
pub fn issue_body(g: &GroupSummary, histogram: &Histogram, dashboard_url: &str) -> String {
    let mut out = String::new();
    out.push_str("Opened automatically from privacy-safe diagnostics reports.\n\n## Summary\n");
    out.push_str(&format!(
        "- {} from {}\n",
        plural(g.report_count, "report", "reports"),
        plural(g.install_count, "install", "installs")
    ));
    out.push_str(&format!(
        "- First seen {}, last seen {}\n",
        g.first_seen.format("%Y-%m-%d"),
        g.last_seen.format("%Y-%m-%d")
    ));
    let versions: Vec<&str> = g.versions.iter().filter_map(|v| safe_version(v)).take(10).collect();
    if !versions.is_empty() {
        out.push_str(&format!("- App versions: {}\n", versions.join(", ")));
    }
    out.push_str(&format!("- Dashboard: {dashboard_url}\n"));
    if histogram.sampled > 0 {
        let n = plural(histogram.sampled as i64, "report", "reports");
        out.push_str(&format!("\n## Affected systems (sample of {n})\n"));
        Histogram::section(&mut out, "GPU vendor", &histogram.gpu_vendor);
        Histogram::section(&mut out, "GPU family", &histogram.gpu_family);
        Histogram::section(&mut out, "Driver major version", &histogram.driver_major);
        Histogram::section(&mut out, "Windows build", &histogram.windows_build);
        Histogram::section(&mut out, "Encoder", &histogram.encoder);
        Histogram::section(&mut out, "Capture method", &histogram.capture);
    }
    // Backstop: nothing path-, address- or key-shaped may leave the server.
    redact_leaks(&out).0
}

/// One triage pass: opens issues for qualifying groups, then comments on new regressions.
/// A failure on one group is logged and counted, and does not stop the others.
pub async fn triage_once(state: &AppState, issues: &dyn IssueTracker) -> anyhow::Result<TriageStats> {
    let mut stats = TriageStats::default();
    create_issues(state, issues, &mut stats).await?;
    comment_regressions(state, issues, &mut stats).await?;
    Ok(stats)
}

async fn create_issues(state: &AppState, issues: &dyn IssueTracker, stats: &mut TriageStats) -> anyhow::Result<()> {
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM groups
         WHERE status = 'new' AND issue_url IS NULL AND install_count >= $1 AND report_count >= $2
         ORDER BY id LIMIT $3",
    )
    .bind(state.triage_min_installs)
    .bind(state.triage_min_reports)
    .bind(MAX_CREATES_PER_PASS)
    .fetch_all(&state.db)
    .await
    .context("list qualifying groups")?;
    for id in ids {
        match create_one(state, issues, id).await {
            Ok(true) => stats.created += 1,
            Ok(false) => {}
            Err(e) => {
                tracing::warn!(group = id, "triage: issue not created: {e:#}");
                stats.failed += 1;
            }
        }
    }
    Ok(())
}

/// `false` when the group no longer qualifies.
async fn create_one(state: &AppState, issues: &dyn IssueTracker, id: i64) -> anyhow::Result<bool> {
    let Some(row) = sqlx::query(&format!("SELECT {GROUP_COLS} FROM groups WHERE id = $1 AND issue_url IS NULL"))
        .bind(id)
        .fetch_optional(&state.db)
        .await?
    else {
        return Ok(false);
    };
    let mut g = group_row(&row);
    g.versions =
        sqlx::query_scalar("SELECT DISTINCT app_version FROM reports WHERE group_id = $1 AND state <> 'pending'")
            .bind(id)
            .fetch_all(&state.db)
            .await?;
    g.versions.sort_by(|a, b| version_cmp(a, b));

    let systems: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('system', manifest->'system') FROM reports
         WHERE group_id = $1 AND state = 'complete' ORDER BY created_at DESC LIMIT $2",
    )
    .bind(id)
    .bind(HISTOGRAM_SAMPLE)
    .fetch_all(&state.db)
    .await?;
    let mut histogram = Histogram::default();
    for m in &systems {
        histogram.add_manifest(m);
    }

    let body = issue_body(&g, &histogram, &format!("{}/groups/{}", state.dashboard_base, g.id));
    let title: String = redact_leaks(&g.title).0.chars().take(MAX_TITLE_CHARS).collect();
    let title = format!("[diagnostics] {title}");
    let url = issues.create_issue(&title, &body, &ISSUE_LABELS).await?;
    let stored = sqlx::query("UPDATE groups SET issue_url = $2 WHERE id = $1 AND issue_url IS NULL")
        .bind(id)
        .bind(&url)
        .execute(&state.db)
        .await;
    if let Err(e) = stored {
        // The issue exists but is not linked: the log has the URL to link it by hand.
        tracing::error!(group = id, issue = %url, "triage: issue opened but not stored: {e}");
        return Err(e.into());
    }
    Ok(true)
}

async fn comment_regressions(
    state: &AppState,
    issues: &dyn IssueTracker,
    stats: &mut TriageStats,
) -> anyhow::Result<()> {
    let rows = sqlx::query(
        "SELECT id, issue_url, regressed_on FROM groups
         WHERE status = 'regressed' AND issue_url IS NOT NULL AND regressed_on IS NOT NULL
           AND regressed_on IS DISTINCT FROM regression_notified_on
         ORDER BY id",
    )
    .fetch_all(&state.db)
    .await
    .context("list regressed groups")?;
    for r in rows {
        let id: i64 = r.get("id");
        let url: String = r.get("issue_url");
        let on: String = r.get("regressed_on");
        let shown = safe_version(&on).unwrap_or("a newer version");
        let text = redact_leaks(&format!("Seen again on {shown}. See the dashboard.")).0;
        let result = async {
            issues.comment(&url, &text).await?;
            sqlx::query("UPDATE groups SET regression_notified_on = $2 WHERE id = $1")
                .bind(id)
                .bind(&on)
                .execute(&state.db)
                .await?;
            anyhow::Ok(())
        }
        .await;
        match result {
            Ok(()) => stats.commented += 1,
            Err(e) => {
                tracing::warn!(group = id, "triage: regression not announced: {e:#}");
                stats.failed += 1;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn group() -> GroupSummary {
        GroupSummary {
            id: 7,
            title: "Capture stalls".into(),
            status: "new".into(),
            note: Some("owner note mentioning VALORANT".into()),
            issue_url: None,
            fixed_in: None,
            first_seen: "2026-12-01T10:00:00Z".parse().unwrap(),
            last_seen: "2026-12-09T10:00:00Z".parse().unwrap(),
            report_count: 5,
            install_count: 3,
            versions: vec!["1.3.0".into(), "1.4.0".into()],
            trend: vec![0; 14],
        }
    }

    fn manifest_json(gpu: &str, driver: &str, os: &str, enc: &str, cap: &str) -> serde_json::Value {
        json!({
            "install_id": "11111111-2222-4333-8444-555555555555",
            "report_local_id": "99999999-aaaa-4bbb-8ccc-dddddddddddd",
            "settings": { "game": "VALORANT", "exe": "VALORANT-Win64-Shipping.exe" },
            "system": {
                "os_build": os, "cpu": "Ryzen VALORANT", "ram_mb": 16384,
                "gpus": [{ "vendor": "nvidia", "name": gpu, "driver_version": driver, "drives_display": true }],
                "displays": [], "hybrid": false,
                "encoder_detected": enc, "encoder_used": enc, "capture_source": cap
            }
        })
    }

    #[test]
    fn family_takes_first_two_tokens() {
        assert_eq!(gpu_family("NVIDIA GeForce RTX 4070 Ti"), "NVIDIA GeForce");
        assert_eq!(gpu_family("AMD Radeon(TM) Graphics"), "AMD Radeon(TM)");
        assert_eq!(gpu_family("Intel"), "Intel");
        assert_eq!(gpu_family("   "), "unknown");
    }

    #[test]
    fn issue_body_has_counts_and_histogram() {
        let mut h = Histogram::default();
        for _ in 0..2 {
            h.add_manifest(&manifest_json(
                "NVIDIA GeForce RTX 4070",
                "31.0.15.3742",
                "10.0.19045",
                "h264_nvenc",
                "ddagrab",
            ));
        }
        h.add_manifest(&manifest_json("AMD Radeon RX 7800 XT", "32.0.12.1", "10.0.22631", "h264_amf", "gfxcapture"));
        let body = issue_body(&group(), &h, "https://diag.example.com/groups/7");
        assert!(body.contains("5 reports") && body.contains("3 installs"), "{body}");
        assert!(body.contains("1.3.0") && body.contains("1.4.0"), "{body}");
        assert!(body.contains("NVIDIA GeForce: 2") && body.contains("AMD Radeon: 1"), "{body}");
        assert!(body.contains("31: 2") && body.contains("32: 1"), "{body}");
        assert!(body.contains("10.0.19045: 2") && body.contains("10.0.22631: 1"), "{body}");
        assert!(body.contains("h264_nvenc: 2") && body.contains("gfxcapture: 1"), "{body}");
        assert!(body.contains("https://diag.example.com/groups/7"), "{body}");
    }

    #[test]
    fn issue_body_never_contains_game_names_or_ids() {
        let mut h = Histogram::default();
        h.add_manifest(&manifest_json(
            "NVIDIA GeForce RTX 4070",
            "31.0.15.3742",
            "10.0.19045",
            "h264_nvenc",
            "ddagrab",
        ));
        // Hostile free text where a histogram value could carry a name.
        h.add_manifest(&manifest_json("VALORANT Edition", "31.0.1", "VALORANT build", "VALORANT encoder", "x y z"));
        let body = issue_body(&group(), &h, "https://diag.example.com/groups/7");
        for banned in [
            "VALORANT",
            "11111111-2222-4333-8444-555555555555",
            "99999999-aaaa-4bbb-8ccc-dddddddddddd",
            "owner note",
            "Ryzen",
        ] {
            assert!(!body.contains(banned), "{banned} in {body}");
        }
        assert!(body.contains("5 reports"), "{body}");
    }

    #[test]
    fn missing_system_data_is_skipped() {
        let mut h = Histogram::default();
        h.add_manifest(&json!({ "system": { "gpus": [] } }));
        h.add_manifest(&json!({ "nothing": true }));
        let body = issue_body(&group(), &h, "u");
        assert!(body.contains("5 reports"), "{body}");
    }
}
