//! Dashboard JSON API. Every handler takes a [`Session`] (401 without one); the router
//! adds the CSRF check for state-changing methods and `Cache-Control: no-store`.
//!
//! Responses never include install secret hashes; only completed (scanned) reports are
//! listed, downloaded or unzipped.

use std::collections::HashMap;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::dashboard::{Session, DOWNLOAD_URL_EXPIRY};
use crate::error::{AppError, AppResult};
use crate::{logs, AppState, MAX_BUNDLE_BYTES};

/// Triage states a group can be in.
pub const STATUSES: [&str; 5] = ["new", "investigating", "known", "fixed", "regressed"];
pub const TREND_DAYS: usize = 14;
const MAX_GROUPS: i64 = 500;
const MAX_GROUP_REPORTS: i64 = 200;
/// Reports sampled for a group's breakdowns.
const BREAKDOWN_SAMPLE: i64 = 1000;
const BREAKDOWN_TOP: usize = 10;
const MAX_NOTE_CHARS: usize = 4000;
const MAX_URL_CHARS: usize = 500;

#[derive(Debug, Serialize)]
pub struct GroupSummary {
    pub id: i64,
    pub title: String,
    pub status: String,
    pub note: Option<String>,
    pub issue_url: Option<String>,
    pub fixed_in: Option<String>,
    pub first_seen: DateTime<Utc>,
    pub last_seen: DateTime<Utc>,
    pub report_count: i64,
    pub install_count: i64,
    /// App versions of the group's reports, oldest first.
    pub versions: Vec<String>,
    /// Completed reports per UTC day, oldest first; the last entry is today.
    pub trend: Vec<i64>,
}

pub(crate) const GROUP_COLS: &str =
    "id, title, status, note, issue_url, fixed_in, first_seen, last_seen, report_count, install_count";

pub(crate) fn group_row(r: &sqlx::postgres::PgRow) -> GroupSummary {
    GroupSummary {
        id: r.get("id"),
        title: r.get("title"),
        status: r.get("status"),
        note: r.get("note"),
        issue_url: r.get("issue_url"),
        fixed_in: r.get("fixed_in"),
        first_seen: r.get("first_seen"),
        last_seen: r.get("last_seen"),
        report_count: r.get("report_count"),
        install_count: r.get("install_count"),
        versions: Vec::new(),
        trend: vec![0; TREND_DAYS],
    }
}

/// Orders versions like `1.10.0` after `1.9.2` (numeric parts compared as numbers).
pub fn version_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let parts = |s: &str| -> Vec<(u64, String)> {
        s.split(['.', '-', '+']).map(|p| (p.parse::<u64>().unwrap_or(u64::MAX), p.to_string())).collect()
    };
    parts(a).cmp(&parts(b))
}

/// Adds versions and the 14-day trend to `groups`.
async fn decorate(state: &AppState, groups: &mut [GroupSummary]) -> AppResult<()> {
    if groups.is_empty() {
        return Ok(());
    }
    let ids: Vec<i64> = groups.iter().map(|g| g.id).collect();
    let index: HashMap<i64, usize> = ids.iter().enumerate().map(|(i, id)| (*id, i)).collect();
    let versions = sqlx::query(
        "SELECT group_id, array_agg(DISTINCT app_version) AS versions FROM reports
         WHERE group_id = ANY($1) AND state <> 'pending' GROUP BY group_id",
    )
    .bind(&ids)
    .fetch_all(&state.db)
    .await?;
    for r in versions {
        let mut v: Vec<String> = r.get("versions");
        v.sort_by(|a, b| version_cmp(a, b));
        groups[index[&r.get::<i64, _>("group_id")]].versions = v;
    }
    let trend = sqlx::query(
        "SELECT group_id,
                ((now() AT TIME ZONE 'UTC')::date - (completed_at AT TIME ZONE 'UTC')::date) AS ago,
                count(*) AS n
         FROM reports
         WHERE group_id = ANY($1) AND state <> 'pending' AND completed_at > now() - interval '15 days'
         GROUP BY 1, 2",
    )
    .bind(&ids)
    .fetch_all(&state.db)
    .await?;
    for r in trend {
        let ago: i32 = r.get("ago");
        if (0..TREND_DAYS as i32).contains(&ago) {
            let g = &mut groups[index[&r.get::<i64, _>("group_id")]];
            g.trend[TREND_DAYS - 1 - ago as usize] += r.get::<i64, _>("n");
        }
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct GroupsQuery {
    status: Option<String>,
    since: Option<String>,
}

/// `since`: RFC 3339 or `YYYY-MM-DD` (midnight UTC).
fn parse_since(s: &str) -> Option<DateTime<Utc>> {
    if let Ok(d) = DateTime::parse_from_rfc3339(s) {
        return Some(d.with_timezone(&Utc));
    }
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok().map(|d| d.and_hms_opt(0, 0, 0).expect("midnight").and_utc())
}

/// `GET /api/groups?status=&since=`
pub async fn list_groups(
    _s: Session,
    State(state): State<AppState>,
    Query(q): Query<GroupsQuery>,
) -> AppResult<Json<Value>> {
    let status = q.status.filter(|s| !s.is_empty());
    if let Some(s) = &status {
        if !STATUSES.contains(&s.as_str()) {
            return Err(AppError::bad_request("invalid_request", "unknown status"));
        }
    }
    let since = match q.since.filter(|s| !s.is_empty()) {
        None => None,
        Some(s) => Some(
            parse_since(&s)
                .ok_or_else(|| AppError::bad_request("invalid_request", "since must be RFC 3339 or YYYY-MM-DD"))?,
        ),
    };
    let rows = sqlx::query(&format!(
        "SELECT {GROUP_COLS} FROM groups
         WHERE report_count > 0 AND ($1::text IS NULL OR status = $1) AND ($2::timestamptz IS NULL OR last_seen >= $2)
         ORDER BY last_seen DESC, id DESC LIMIT {MAX_GROUPS}"
    ))
    .bind(&status)
    .bind(since)
    .fetch_all(&state.db)
    .await?;
    let mut groups: Vec<GroupSummary> = rows.iter().map(group_row).collect();
    decorate(&state, &mut groups).await?;
    Ok(Json(serde_json::json!({ "groups": groups })))
}

fn parse_group_id(id: &str) -> AppResult<i64> {
    id.parse::<i64>().map_err(|_| AppError::not_found("group"))
}

fn parse_report_id(id: &str) -> AppResult<Uuid> {
    Uuid::parse_str(id).map_err(|_| AppError::not_found("report"))
}

async fn load_group(state: &AppState, id: i64) -> AppResult<GroupSummary> {
    let row = sqlx::query(&format!("SELECT {GROUP_COLS} FROM groups WHERE id = $1"))
        .bind(id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::not_found("group"))?;
    let mut g = [group_row(&row)];
    decorate(state, &mut g).await?;
    let [g] = g;
    Ok(g)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Count {
    pub value: String,
    pub count: i64,
}

/// Value counts, most common first (ties by value), top [`BREAKDOWN_TOP`].
pub fn tally<'a>(values: impl IntoIterator<Item = &'a str>) -> Vec<Count> {
    let mut m: HashMap<&str, i64> = HashMap::new();
    for v in values {
        *m.entry(v).or_default() += 1;
    }
    let mut out: Vec<Count> = m.into_iter().map(|(value, count)| Count { value: value.to_string(), count }).collect();
    out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.value.cmp(&b.value)));
    out.truncate(BREAKDOWN_TOP);
    out
}

/// The attributes of one report used for breakdowns, from its app version and
/// `manifest.system`. The GPU is the one driving the display, else the first.
pub fn attributes(app_version: &str, system: &Value) -> [(&'static str, String); 8] {
    let gpus = system["gpus"].as_array().cloned().unwrap_or_default();
    let gpu = gpus.iter().find(|g| g["drives_display"] == Value::Bool(true)).or(gpus.first()).cloned();
    let s = |v: &Value| v.as_str().filter(|s| !s.is_empty()).unwrap_or("unknown").to_string();
    let gpu = gpu.unwrap_or(Value::Null);
    [
        ("gpu", s(&gpu["name"])),
        ("gpu_vendor", s(&gpu["vendor"])),
        ("driver", s(&gpu["driver_version"])),
        ("app_version", app_version.to_string()),
        ("os_build", s(&system["os_build"])),
        ("encoder", s(&system["encoder_used"])),
        ("capture_source", s(&system["capture_source"])),
        ("hybrid", if system["hybrid"] == Value::Bool(true) { "hybrid" } else { "single GPU" }.to_string()),
    ]
}

/// `GET /api/groups/{id}`: the group, attribute breakdowns and its reports.
pub async fn get_group(_s: Session, State(state): State<AppState>, Path(id): Path<String>) -> AppResult<Json<Value>> {
    let id = parse_group_id(&id)?;
    let group = load_group(&state, id).await?;
    let sample = sqlx::query(&format!(
        "SELECT app_version, manifest->'system' AS system FROM reports
         WHERE group_id = $1 AND state <> 'pending' ORDER BY created_at DESC LIMIT {BREAKDOWN_SAMPLE}"
    ))
    .bind(id)
    .fetch_all(&state.db)
    .await?;
    let attrs: Vec<[(&str, String); 8]> = sample
        .iter()
        .map(|r| attributes(r.get::<String, _>("app_version").as_str(), &r.get::<Value, _>("system")))
        .collect();
    let mut breakdowns = serde_json::Map::new();
    breakdowns.insert("total".into(), Value::from(attrs.len()));
    for (i, (name, _)) in attributes("", &Value::Null).iter().enumerate() {
        let counts = tally(attrs.iter().map(|a| a[i].1.as_str()));
        breakdowns.insert((*name).into(), serde_json::to_value(counts).expect("serialize counts"));
    }
    let reports = sqlx::query(&format!(
        "SELECT id, install_id, app_version, trigger, manifest->'trigger'->>'detail' AS detail, state,
                server_redacted, bundle_bytes, created_at, completed_at
         FROM reports WHERE group_id = $1 AND state <> 'pending'
         ORDER BY created_at DESC, id LIMIT {MAX_GROUP_REPORTS}"
    ))
    .bind(id)
    .fetch_all(&state.db)
    .await?;
    let reports: Vec<Value> = reports.iter().map(report_summary).collect();
    Ok(Json(serde_json::json!({ "group": group, "breakdowns": breakdowns, "reports": reports })))
}

fn report_summary(r: &sqlx::postgres::PgRow) -> Value {
    serde_json::json!({
        "id": r.get::<Uuid, _>("id"),
        "install_id": r.get::<Uuid, _>("install_id"),
        "app_version": r.get::<String, _>("app_version"),
        "trigger": r.get::<String, _>("trigger"),
        "trigger_detail": r.get::<Option<String>, _>("detail"),
        "state": r.get::<String, _>("state"),
        "server_redacted": r.get::<bool, _>("server_redacted"),
        "bundle_bytes": r.get::<i64, _>("bundle_bytes"),
        "created_at": r.get::<DateTime<Utc>, _>("created_at"),
        "completed_at": r.get::<Option<DateTime<Utc>>, _>("completed_at"),
    })
}

/// A PATCH field: absent (unchanged), `null`/empty (cleared) or a value.
#[derive(Debug, Default)]
enum Field {
    #[default]
    Keep,
    Set(Option<String>),
}

impl<'de> Deserialize<'de> for Field {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Option::<String>::deserialize(d)?;
        Ok(Field::Set(v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())))
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupPatch {
    status: Option<String>,
    #[serde(default)]
    note: Field,
    #[serde(default)]
    issue_url: Field,
    #[serde(default)]
    fixed_in: Field,
}

impl Field {
    fn parts(&self) -> (bool, Option<&str>) {
        match self {
            Field::Keep => (false, None),
            Field::Set(v) => (true, v.as_deref()),
        }
    }
}

fn validate_patch(p: &GroupPatch) -> AppResult<()> {
    let bad = |m: &str| Err(AppError::bad_request("invalid_request", m));
    if let Some(s) = &p.status {
        if !STATUSES.contains(&s.as_str()) {
            return bad("status must be one of new, investigating, known, fixed, regressed");
        }
    }
    if let (_, Some(n)) = p.note.parts() {
        if n.chars().count() > MAX_NOTE_CHARS {
            return bad("note is too long");
        }
    }
    if let (_, Some(u)) = p.issue_url.parts() {
        let ok = u.len() <= MAX_URL_CHARS
            && url::Url::parse(u).is_ok_and(|x| x.scheme() == "https" && x.host_str().is_some());
        if !ok {
            return bad("issue_url must be an https URL");
        }
    }
    if let (_, Some(v)) = p.fixed_in.parts() {
        let ok =
            v.len() <= 64 && v.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'));
        if !ok {
            return bad("fixed_in must be a version like 1.5.0");
        }
    }
    Ok(())
}

/// `PATCH /api/groups/{id}`: `status`, `note`, `issue_url`, `fixed_in`.
pub async fn patch_group(
    s: Session,
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> AppResult<Json<GroupSummary>> {
    let id = parse_group_id(&id)?;
    let p: GroupPatch = serde_json::from_slice(&body)
        .map_err(|e| AppError::bad_request("invalid_request", format!("invalid body: {e}")))?;
    validate_patch(&p)?;
    let (set_note, note) = p.note.parts();
    let (set_url, issue_url) = p.issue_url.parts();
    let (set_fixed, fixed_in) = p.fixed_in.parts();
    let updated = sqlx::query(
        "UPDATE groups SET status = COALESCE($2, status),
                note = CASE WHEN $3 THEN $4 ELSE note END,
                issue_url = CASE WHEN $5 THEN $6 ELSE issue_url END,
                fixed_in = CASE WHEN $7 THEN $8 ELSE fixed_in END
         WHERE id = $1",
    )
    .bind(id)
    .bind(&p.status)
    .bind(set_note)
    .bind(note)
    .bind(set_url)
    .bind(issue_url)
    .bind(set_fixed)
    .bind(fixed_in)
    .execute(&state.db)
    .await?;
    if updated.rows_affected() == 0 {
        return Err(AppError::not_found("group"));
    }
    tracing::info!(group = id, github_id = s.github_id, status = ?p.status, "group triaged");
    Ok(Json(load_group(&state, id).await?))
}

/// `GET /api/reports/{id}`: the report and its (server-redacted) manifest.
pub async fn get_report(_s: Session, State(state): State<AppState>, Path(id): Path<String>) -> AppResult<Json<Value>> {
    let id = parse_report_id(&id)?;
    let r = sqlx::query(
        "SELECT r.id, r.install_id, r.group_id, g.title AS group_title, r.app_version, r.git_sha, r.trigger,
                r.manifest, r.state, r.server_redacted, r.bundle_bytes, r.created_at, r.completed_at
         FROM reports r JOIN groups g ON g.id = r.group_id WHERE r.id = $1",
    )
    .bind(id)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| AppError::not_found("report"))?;
    Ok(Json(serde_json::json!({
        "id": r.get::<Uuid, _>("id"),
        "install_id": r.get::<Uuid, _>("install_id"),
        "group_id": r.get::<i64, _>("group_id"),
        "group_title": r.get::<String, _>("group_title"),
        "app_version": r.get::<String, _>("app_version"),
        "git_sha": r.get::<String, _>("git_sha"),
        "trigger": r.get::<String, _>("trigger"),
        "state": r.get::<String, _>("state"),
        "server_redacted": r.get::<bool, _>("server_redacted"),
        "bundle_bytes": r.get::<i64, _>("bundle_bytes"),
        "created_at": r.get::<DateTime<Utc>, _>("created_at"),
        "completed_at": r.get::<Option<DateTime<Utc>>, _>("completed_at"),
        "manifest": r.get::<Value, _>("manifest"),
    })))
}

/// The stored bundle key of a completed report (404 unknown, 409 still pending).
async fn bundle_key(state: &AppState, id: Uuid) -> AppResult<String> {
    let r = sqlx::query("SELECT state, object_key FROM reports WHERE id = $1")
        .bind(id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::not_found("report"))?;
    if r.get::<String, _>("state") == "pending" {
        return Err(AppError::new(StatusCode::CONFLICT, "not_ready", "the report has not been completed"));
    }
    Ok(r.get("object_key"))
}

/// `GET /api/reports/{id}/download`: 302 to a presigned GET valid for 5 minutes.
pub async fn download_report(s: Session, State(state): State<AppState>, Path(id): Path<String>) -> AppResult<Response> {
    let id = parse_report_id(&id)?;
    let key = bundle_key(&state, id).await?;
    let url = state.storage.presign_get(&key, DOWNLOAD_URL_EXPIRY);
    // The URL carries a signature: logged as an event only.
    tracing::info!(report = %id, github_id = s.github_id, "bundle download issued");
    let mut r = StatusCode::FOUND.into_response();
    let h = r.headers_mut();
    h.insert(header::LOCATION, HeaderValue::from_str(&url).map_err(|e| AppError::internal("download URL", e))?);
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    Ok(r)
}

#[derive(Deserialize)]
pub struct LogsQuery {
    file: Option<String>,
    offset: Option<usize>,
    limit: Option<usize>,
}

/// `GET /api/reports/{id}/logs?file=&offset=&limit=`: unzips the stored bundle
/// server-side (ingestion limits) and returns one page of a log file's lines.
pub async fn report_logs(
    _s: Session,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<LogsQuery>,
) -> AppResult<Json<logs::LogPage>> {
    let id = parse_report_id(&id)?;
    let key = bundle_key(&state, id).await?;
    let _permit = match tokio::time::timeout(state.scan_wait, state.scan_permits.clone().acquire_owned()).await {
        Ok(Ok(p)) => p,
        _ => return Err(AppError::busy()),
    };
    let bytes = state
        .storage
        .get(&key, MAX_BUNDLE_BYTES)
        .await
        .map_err(|e| AppError::internal("GET bundle for logs", format!("{e:#}")))?
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "bundle_expired", "the bundle is no longer stored"))?;
    // Only the requested file is decompressed, and only one page of it is parsed (see
    // `logs::page` for the line and byte budgets); the page is serialized directly.
    let (offset, limit) = (q.offset.unwrap_or(0), q.limit.unwrap_or(logs::DEFAULT_PAGE));
    let file = q.file;
    let page = tokio::task::spawn_blocking(move || -> AppResult<logs::LogPage> {
        let v = logs::read_viewable(&bytes, file.as_deref()).map_err(|e| AppError::internal("read bundle", e))?;
        match (v.chosen, file) {
            (Some((name, text)), _) => Ok(logs::page(v.files, &name, &text, offset, limit)),
            (None, Some(_)) => Err(AppError::not_found("log file")),
            (None, None) => Ok(logs::LogPage::empty(v.files)),
        }
    })
    .await
    .map_err(|e| AppError::internal("read bundle", e))??;
    Ok(Json(page))
}

const AGENT_RUNS_LIMIT: i64 = 50;

/// `GET /api/agent-runs`: month-to-date agent spend against the cap, and the newest runs.
/// Spend counts finished cost plus still-reserved budget, like the admission check. Token
/// hashes and evidence columns are never selected. `in_flight` can be true for a run from
/// an earlier month, which the month sum (filtered on `started_at`) excludes, as admission does.
pub async fn agent_runs(_s: Session, State(state): State<AppState>) -> AppResult<Json<Value>> {
    let month = sqlx::query(
        "SELECT to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM') AS month,
                COALESCE(SUM(COALESCE(est_usd, 0) + reserved_usd), 0)::float8 AS spent
         FROM agent_runs
         WHERE started_at >= date_trunc('month', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'",
    )
    .fetch_one(&state.db)
    .await?;
    let rows = sqlx::query(
        "SELECT id, issue_number, label, model, started_at, finished_at, est_usd::float8 AS est_usd,
                outcome, pr_url, llm_requests, cap_usd::float8 AS cap_usd, (reserved_usd > 0) AS in_flight
         FROM agent_runs ORDER BY started_at DESC, id DESC LIMIT $1",
    )
    .bind(AGENT_RUNS_LIMIT)
    .fetch_all(&state.db)
    .await?;
    let runs: Vec<Value> = rows
        .iter()
        .map(|r| {
            serde_json::json!({
                "id": r.get::<i64, _>("id"),
                "issue_number": r.get::<i32, _>("issue_number"),
                "label": r.get::<String, _>("label"),
                "model": r.get::<String, _>("model"),
                "started_at": r.get::<DateTime<Utc>, _>("started_at"),
                "finished_at": r.get::<Option<DateTime<Utc>>, _>("finished_at"),
                "est_usd": r.get::<Option<f64>, _>("est_usd"),
                "outcome": r.get::<Option<String>, _>("outcome"),
                "pr_url": r.get::<Option<String>, _>("pr_url"),
                "llm_requests": r.get::<i32, _>("llm_requests"),
                "cap_usd": r.get::<Option<f64>, _>("cap_usd"),
                "in_flight": r.get::<bool, _>("in_flight"),
            })
        })
        .collect();
    Ok(Json(serde_json::json!({
        "month": month.get::<String, _>("month"),
        "spent_usd": month.get::<f64, _>("spent"),
        "cap_usd": state.agent_monthly_cap_usd,
        "github_repo": state.github_repo,
        "runs": runs,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn versions_sort_numerically() {
        let mut v = vec!["1.10.0", "1.9.2", "1.9.10", "1.2.0-beta"];
        v.sort_by(|a, b| version_cmp(a, b));
        assert_eq!(v, ["1.2.0-beta", "1.9.2", "1.9.10", "1.10.0"]);
    }

    #[test]
    fn tally_orders_by_count_then_value() {
        let t = tally(["b", "a", "b", "c", "a", "b"]);
        assert_eq!(t[0], Count { value: "b".into(), count: 3 });
        assert_eq!(t[1], Count { value: "a".into(), count: 2 });
        assert_eq!(tally((0..20).map(|_| "x").chain(["y"; 0])).len(), 1);
        let many: Vec<String> = (0..30).map(|i| i.to_string()).collect();
        assert_eq!(tally(many.iter().map(String::as_str)).len(), BREAKDOWN_TOP);
    }

    #[test]
    fn attributes_prefer_the_display_gpu() {
        let sys = json!({
            "gpus": [
                { "vendor": "intel", "name": "iGPU", "driver_version": "1", "drives_display": false },
                { "vendor": "nvidia", "name": "dGPU", "driver_version": "2", "drives_display": true }
            ],
            "os_build": "10.0.19045", "encoder_used": "h264_nvenc", "capture_source": "ddagrab", "hybrid": true
        });
        let a = attributes("1.4.0", &sys);
        assert_eq!(a[0], ("gpu", "dGPU".to_string()));
        assert_eq!(a[2], ("driver", "2".to_string()));
        assert_eq!(a[7], ("hybrid", "hybrid".to_string()));
        assert_eq!(attributes("1", &Value::Null)[0].1, "unknown");
    }

    #[test]
    fn since_formats() {
        assert_eq!(parse_since("2026-12-01").unwrap().to_rfc3339(), "2026-12-01T00:00:00+00:00");
        assert!(parse_since("2026-12-01T10:00:00+02:00").is_some());
        assert!(parse_since("last week").is_none());
    }

    #[test]
    fn patch_fields() {
        let p: GroupPatch = serde_json::from_str(r#"{"note":null,"issue_url":"  "}"#).unwrap();
        assert!(matches!(p.note, Field::Set(None)));
        assert!(matches!(p.issue_url, Field::Set(None)));
        assert!(matches!(p.fixed_in, Field::Keep));
        assert!(serde_json::from_str::<GroupPatch>(r#"{"other":1}"#).is_err());
        let bad: GroupPatch = serde_json::from_str(r#"{"fixed_in":"1.5 beta"}"#).unwrap();
        assert!(validate_patch(&bad).is_err());
        let good: GroupPatch = serde_json::from_str(r#"{"status":"fixed","fixed_in":"1.5.1"}"#).unwrap();
        assert!(validate_patch(&good).is_ok());
    }
}
