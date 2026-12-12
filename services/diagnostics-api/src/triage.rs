//! Triage: turns diagnostics groups into GitHub issues and announces regressions on them.
//!
//! A group qualifies for an issue when `status = 'new'`, it has no `issue_url` yet and it has
//! enough installs and reports. Only reports whose `consent_version` is at least
//! `AGENT_MIN_CONSENT_VERSION` count (ruling R22): the thresholds, the counts, dates and
//! versions in the body and the histogram all come from those reports alone, so a group
//! with too few consented reports never qualifies. Creating the issue only stores `issue_url` (the status stays,
//! and a stored URL means the group never qualifies again). A regressed group with an issue
//! gets one comment per `regressed_on` version, tracked by `regression_notified_on`.
//!
//! Issue bodies are built from counts and bucketed system facts only. They never carry game
//! or app names, install or report ids, log text, the fingerprint or the owner's notes; every
//! free-text value is allowlisted before it is counted, and the finished text goes through
//! [`cliplite_diag::leak::redact_leaks`] as a backstop.

use std::collections::BTreeMap;

use anyhow::Context;
use chrono::{DateTime, Utc};
use cliplite_diag::leak::redact_leaks;
use cliplite_diag::{FingerprintInputs, FpsBucket, GpuVendor, TriggerKind};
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

/// Product lines a GPU family may report (canonical spelling); anything else is "other".
/// Fixed list: a client cannot make the histogram print a word of its choosing.
const FAMILIES: [&str; 14] = [
    "NVIDIA GeForce",
    "NVIDIA RTX",
    "NVIDIA GTX",
    "NVIDIA Quadro",
    "AMD Radeon",
    "AMD Radeon(TM)",
    "Intel Arc",
    "Intel UHD",
    "Intel Iris",
    "Intel HD",
    "Intel R",
    "Microsoft Basic",
    "Qualcomm Adreno",
    "Apple M1",
];

/// Encoders the desktop app can pick (ffmpeg names); anything else is "other".
pub const KNOWN_ENCODERS: [&str; 13] = [
    "h264_nvenc",
    "hevc_nvenc",
    "av1_nvenc",
    "h264_amf",
    "hevc_amf",
    "av1_amf",
    "h264_qsv",
    "hevc_qsv",
    "av1_qsv",
    "libx264",
    "libx265",
    "h264_mf",
    "hevc_mf",
];

/// Capture methods the engine can use; anything else is "other".
pub const KNOWN_CAPTURE_SOURCES: [&str; 5] = ["ddagrab", "gfxcapture", "gdigrab", "wgc", "test_pattern"];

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

/// The GPU family if it is one of [`FAMILIES`] (case-insensitive), else "other".
fn safe_family(name: &str) -> String {
    let family = gpu_family(name);
    FAMILIES.iter().find(|f| f.eq_ignore_ascii_case(&family)).map_or("other", |f| f).to_string()
}

/// `s` if it is one of `known` (case-insensitive, lowercase result), else "other".
fn known_ident(s: &str, known: &[&str]) -> String {
    let s = s.trim().to_ascii_lowercase();
    if known.contains(&s.as_str()) {
        s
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
        bump(&mut self.encoder, known_ident(&str_of(sys, "encoder_used"), &KNOWN_ENCODERS));
        bump(&mut self.capture, known_ident(&str_of(sys, "capture_source"), &KNOWN_CAPTURE_SOURCES));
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

/// A strict version: `N.N`, `N.N.N` or `N.N.N.N` (each N 1-9 digits), optionally followed by
/// `-alpha`, `-beta` or `-rc` and an optional `.N`. Anything else (a client can send any
/// `[A-Za-z0-9._+-]` string as its app version) is not printed publicly.
fn safe_version(v: &str) -> Option<&str> {
    let num = |s: &str| !s.is_empty() && s.len() <= 9 && s.bytes().all(|b| b.is_ascii_digit());
    let (core, pre) = match v.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (v, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    if !(2..=4).contains(&parts.len()) || !parts.iter().all(|p| num(p)) {
        return None;
    }
    if let Some(pre) = pre {
        let (tag, n) = match pre.split_once('.') {
            Some((t, n)) => (t, Some(n)),
            None => (pre, None),
        };
        if !matches!(tag, "alpha" | "beta" | "rc") || n.is_some_and(|n| !num(n)) {
            return None;
        }
    }
    Some(v)
}

/// The public issue title, built only from enums and fixed lists. The stored group title is
/// never used: it embeds client-supplied text (`error_template`, encoder, capture source).
/// A present `error_template` is replaced by a fixed marker.
pub fn issue_title(i: Option<&FingerprintInputs>) -> String {
    let Some(i) = i else { return "[diagnostics] Diagnostics group".into() };
    let trigger = match i.trigger {
        TriggerKind::LowFps => "Low fps",
        TriggerKind::Stalls => "Stalls",
        TriggerKind::RestartStorm => "Engine restarts",
        TriggerKind::Crash => "Crash",
        TriggerKind::SaveFailed => "Save failed",
        TriggerKind::RepeatedFailure => "Repeated failure",
        TriggerKind::Manual => "Manual report",
    };
    let bucket = match i.fps_bucket {
        FpsBucket::Ok => "",
        FpsBucket::B50_80 => " (50-80%)",
        FpsBucket::B25_50 => " (25-50%)",
        FpsBucket::Lt25 => " (<25%)",
    };
    let vendor = match i.gpu_vendor {
        GpuVendor::Nvidia => "nvidia",
        GpuVendor::Amd => "amd",
        GpuVendor::Intel => "intel",
        GpuVendor::Other => "other gpu",
    };
    let hybrid = if i.hybrid { " (hybrid)" } else { "" };
    let encoder = known_ident(&i.encoder, &KNOWN_ENCODERS);
    let source = known_ident(&i.capture_source, &KNOWN_CAPTURE_SOURCES);
    let has_error = i.error_template.as_deref().is_some_and(|t| !t.trim().is_empty());
    let marker = if has_error { " (error message on dashboard)" } else { "" };
    format!("[diagnostics] {trigger}{bucket} · {vendor}{hybrid} · {encoder} · {source}{marker}")
}

/// `v<version>:<first 12 hex chars>` of a stored fingerprint; `None` if it is malformed.
/// Never more than the prefix.
fn fingerprint_prefix(fp: &str) -> Option<String> {
    if !crate::grouping::is_valid_fingerprint(fp) {
        return None;
    }
    let (v, hash) = fp.split_once(':')?;
    Some(format!("{v}:{}", &hash[..12]))
}

/// The markdown body of a group's issue: counts, dates, versions, the system histogram and a
/// dashboard link. See the module docs for what it never contains.
pub fn issue_body(g: &GroupSummary, fingerprint: &str, histogram: &Histogram, dashboard_url: &str) -> String {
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
    if let Some(fp) = fingerprint_prefix(fingerprint) {
        out.push_str(&format!("- Fingerprint: {fp}\n"));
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
    // Both thresholds must be met (AND, ruling R5): an issue is public, so it must never
    // describe a single install's hardware, however many reports that install sent. They
    // are checked on the stored counts and on the consented reports alone (R22).
    let ids: Vec<i64> = sqlx::query_scalar(
        "WITH c AS (SELECT group_id, count(*) AS reports, count(DISTINCT install_id) AS installs
                    FROM reports WHERE state <> 'pending' AND consent_version >= $4
                    GROUP BY group_id)
         SELECT g.id FROM groups g JOIN c ON c.group_id = g.id
         WHERE g.status = 'new' AND g.issue_url IS NULL
           AND g.install_count >= $1 AND g.report_count >= $2
           AND c.installs >= $1 AND c.reports >= $2
         ORDER BY g.id LIMIT $3",
    )
    .bind(state.triage_min_installs)
    .bind(state.triage_min_reports)
    .bind(MAX_CREATES_PER_PASS)
    .bind(state.agent_min_consent_version)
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
    let Some(row) =
        sqlx::query(&format!("SELECT {GROUP_COLS}, fingerprint FROM groups WHERE id = $1 AND issue_url IS NULL"))
            .bind(id)
            .fetch_optional(&state.db)
            .await?
    else {
        return Ok(false);
    };
    let fingerprint: String = row.get("fingerprint");
    let mut g = group_row(&row);
    let min_consent = state.agent_min_consent_version;

    // The public summary describes consented reports only (R22), so its counts and dates
    // are recomputed from them rather than taken from the group row.
    let (reports, installs, first, last): (i64, i64, Option<DateTime<Utc>>, Option<DateTime<Utc>>) = sqlx::query_as(
        "SELECT count(*), count(DISTINCT install_id), min(created_at), max(coalesce(completed_at, created_at))
             FROM reports WHERE group_id = $1 AND state <> 'pending' AND consent_version >= $2",
    )
    .bind(id)
    .bind(min_consent)
    .fetch_one(&state.db)
    .await?;
    if installs < state.triage_min_installs || reports < state.triage_min_reports {
        return Ok(false);
    }
    g.report_count = reports;
    g.install_count = installs;
    if let (Some(first), Some(last)) = (first, last) {
        g.first_seen = first;
        g.last_seen = last;
    }
    g.versions = sqlx::query_scalar(
        "SELECT DISTINCT app_version FROM reports
         WHERE group_id = $1 AND state <> 'pending' AND consent_version >= $2",
    )
    .bind(id)
    .bind(min_consent)
    .fetch_all(&state.db)
    .await?;
    g.versions.sort_by(|a, b| version_cmp(a, b));

    let systems: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('system', manifest->'system') FROM reports
         WHERE group_id = $1 AND state = 'complete' AND consent_version >= $3
         ORDER BY created_at DESC LIMIT $2",
    )
    .bind(id)
    .bind(HISTOGRAM_SAMPLE)
    .bind(min_consent)
    .fetch_all(&state.db)
    .await?;
    let mut histogram = Histogram::default();
    for m in &systems {
        histogram.add_manifest(m);
    }

    // Every report of a group shares these inputs (they are what the fingerprint hashes).
    let inputs: Option<Value> = sqlx::query_scalar(
        "SELECT manifest->'fingerprint_inputs' FROM reports
         WHERE group_id = $1 AND state = 'complete' AND consent_version >= $2
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(id)
    .bind(min_consent)
    .fetch_optional(&state.db)
    .await?
    .flatten();
    let inputs: Option<FingerprintInputs> = inputs.and_then(|v| serde_json::from_value(v).ok());
    let title = redact_leaks(&issue_title(inputs.as_ref())).0;
    let body = issue_body(&g, &fingerprint, &histogram, &format!("{}/groups/{}", state.dashboard_base, g.id));
    let url = issues.create_issue(&title, &body, &ISSUE_LABELS).await?;
    let mut stored = Ok(());
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        stored = sqlx::query("UPDATE groups SET issue_url = $2 WHERE id = $1 AND issue_url IS NULL")
            .bind(id)
            .bind(&url)
            .execute(&state.db)
            .await
            .map(|_| ());
        if stored.is_ok() {
            break;
        }
    }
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
           AND lower(left(issue_url, char_length($1))) = lower($1)
         ORDER BY id",
    )
    .bind(format!("https://github.com/{}/issues/", state.github_repo))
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

    const FP: &str = "v1:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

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
        let body = issue_body(&group(), FP, &h, "https://diag.example.com/groups/7");
        assert!(body.contains("5 reports") && body.contains("3 installs"), "{body}");
        assert!(body.contains("1.3.0") && body.contains("1.4.0"), "{body}");
        assert!(body.contains("NVIDIA GeForce: 2") && body.contains("AMD Radeon: 1"), "{body}");
        assert!(body.contains("31: 2") && body.contains("32: 1"), "{body}");
        assert!(body.contains("10.0.19045: 2") && body.contains("10.0.22631: 1"), "{body}");
        assert!(body.contains("h264_nvenc: 2") && body.contains("gfxcapture: 1"), "{body}");
        assert!(body.contains("https://diag.example.com/groups/7"), "{body}");
        assert!(body.contains("Fingerprint: v1:0123456789ab\n"), "{body}");
        assert!(!body.contains("0123456789abc"), "only a 12 char prefix: {body}");
    }

    fn inputs(encoder: &str, capture: &str, template: Option<&str>) -> FingerprintInputs {
        FingerprintInputs {
            trigger: TriggerKind::SaveFailed,
            fps_bucket: FpsBucket::Ok,
            gpu_vendor: GpuVendor::Nvidia,
            hybrid: false,
            encoder: encoder.into(),
            capture_source: capture.into(),
            error_template: template.map(String::from),
        }
    }

    #[test]
    fn title_is_built_only_from_allowlisted_parts() {
        let hostile = inputs(
            "VALORANT-Win64-Shipping.exe",
            "C:\\Games\\x",
            Some("failed to write VALORANT-Win64-Shipping.exe at C:\\Games\\x 11111111-2222-4333-8444-555555555555"),
        );
        let t = issue_title(Some(&hostile));
        for banned in ["VALORANT", "Shipping", "C:", "Games", "11111111", "failed to write"] {
            assert!(!t.contains(banned), "{banned} in {t}");
        }
        assert_eq!(t, "[diagnostics] Save failed · nvidia · other · other (error message on dashboard)");
        let ok = inputs("h264_nvenc", "ddagrab", None);
        assert_eq!(issue_title(Some(&ok)), "[diagnostics] Save failed · nvidia · h264_nvenc · ddagrab");
        assert_eq!(issue_title(None), "[diagnostics] Diagnostics group");
    }

    #[test]
    fn unknown_encoder_and_gpu_name_are_other_or_trimmed() {
        let mut h = Histogram::default();
        h.add_manifest(&manifest_json(
            "NVIDIA GeForce RTX 4070 ownedbybob",
            "31.0.1",
            "10.0.19045",
            "evil_text_here",
            "ddagrab",
        ));
        h.add_manifest(&manifest_json("NVIDIA VALORANT", "31.0.1", "10.0.19045", "h264_nvenc", "valorant"));
        let body = issue_body(&group(), FP, &h, "u");
        assert!(body.contains("other: 1"), "{body}");
        assert!(body.contains("NVIDIA GeForce: 1") && !body.contains("ownedbybob"), "{body}");
        assert!(!body.contains("evil_text_here") && !body.to_lowercase().contains("valorant"), "{body}");
        assert_eq!(safe_family("NVIDIA GeForce RTX 4070 ownedbybob"), "NVIDIA GeForce");
        assert_eq!(known_ident("evil_text_here", &KNOWN_ENCODERS), "other");
        assert_eq!(known_ident("H264_NVENC", &KNOWN_ENCODERS), "h264_nvenc");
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
        let body = issue_body(&group(), FP, &h, "https://diag.example.com/groups/7");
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
    fn only_strict_versions_reach_the_body() {
        let mut g = group();
        g.versions = [
            "VALORANT",
            "1.4.0-VALORANT",
            "1.4.0",
            "1.5.0-beta.2",
            "1.4",
            "1.2.3.4.5",
            "1.x",
            "1.0.0-rc",
            "1.0.0-beta.",
        ]
        .map(String::from)
        .to_vec();
        let body = issue_body(&g, FP, &Histogram::default(), "u");
        assert!(!body.contains("VALORANT"), "{body}");
        assert!(
            body.contains(
                "App versions: 1.4.0, 1.5.0-beta.2, 1.4, 1.0.0-rc
"
            ),
            "{body}"
        );
        g.versions = vec!["VALORANT".into()];
        let body = issue_body(&g, FP, &Histogram::default(), "u");
        assert!(!body.contains("VALORANT") && !body.contains("App versions"), "{body}");
    }

    #[test]
    fn missing_system_data_is_skipped() {
        let mut h = Histogram::default();
        h.add_manifest(&json!({ "system": { "gpus": [] } }));
        h.add_manifest(&json!({ "nothing": true }));
        let body = issue_body(&group(), FP, &h, "u");
        assert!(body.contains("5 reports"), "{body}");
    }
}
