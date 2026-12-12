//! Private `/api/agent/*` endpoints for the triage agent.
//!
//! - **Ledger token** (`AGENT_LEDGER_TOKEN`): the monthly budget, opening a run (with its
//!   GitHub run id and attempt, one row per attempt; the cap comes from the label) and
//!   finishing it, and reading a run's evidence snapshot for the publish job's leak check.
//!   Only the workflow's preflight and publish jobs hold it; they run no agent code.
//! - **Evidence snapshot:** the run's evidence is frozen on the row when its session opens,
//!   so the agent and the publish job see the same reports. It is cleared at finish.
//! - **Sessions:** the agent job exchanges a GitHub Actions OIDC token for a **run token**
//!   (`POST /api/agent/runs/{id}/session`, see [`crate::oidc`]). One session per run; the
//!   token is 32 random bytes, stored only as its SHA-256, and valid until the run finishes
//!   or three hours after it started.
//! - **Run token** (`Authorization: Bearer` or `x-api-key`): that run's issue evidence and
//!   its model calls (`crate::llm_proxy`), nothing else.
//!
//! Every route answers 404 while the ledger token is unset, and the per-IP limit (one
//! limiter shared by all of them) applies before any token check. A wrong token is 401.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;
use uuid::Uuid;

use crate::auth::{bearer_secret, constant_time_eq, secret_hash, ClientIp};
use crate::error::{AppError, AppResult};
use crate::evidence::{build_evidence, evidence_response, log_tail, EvidenceRow, MAX_REPORTS};
use crate::{AppState, MAX_BUNDLE_BYTES};

/// Longest accepted `label`, `model` and `pr_url`.
const MAX_TEXT: usize = 500;
/// Per-run dollar caps by trigger label (a `:rerun` suffix keeps its label's cap).
pub const RUN_CAPS: [(&str, f64); 4] =
    [("agent:fix", 5.0), ("agent:upkeep", 5.0), ("agent:design", 3.0), ("agent:build", 20.0)];
/// Postgres `unique_violation`.
const UNIQUE_VIOLATION: &str = "23505";
/// How long a run (and so its token) may last, from when it was opened.
pub const RUN_HOURS: i32 = 3;

fn unauthorized() -> AppError {
    AppError::new(StatusCode::UNAUTHORIZED, "unauthorized", "missing or invalid token")
}

/// 404 while the ledger token is unset; then the per-IP limit.
fn enabled(state: &AppState, ip: &str) -> AppResult<()> {
    if state.agent_ledger_token.is_none() {
        return Err(AppError::not_found("endpoint"));
    }
    state.limiter.per_ip_agent.check(&ip.to_string()).map_err(AppError::rate_limited)
}

/// [`enabled`], then the ledger bearer check.
fn gate(state: &AppState, ip: &str, headers: &HeaderMap) -> AppResult<()> {
    enabled(state, ip)?;
    let token = state.agent_ledger_token.as_ref().ok_or_else(|| AppError::not_found("endpoint"))?;
    // Compare digests: constant time, and independent of the token's length.
    let ok = bearer_secret(headers).is_some_and(|s| constant_time_eq(&secret_hash(s), &secret_hash(token)));
    if ok {
        Ok(())
    } else {
        Err(unauthorized())
    }
}

/// The run token: `Authorization: Bearer` (Claude Code's `ANTHROPIC_AUTH_TOKEN`) or
/// `x-api-key` (its `ANTHROPIC_API_KEY`).
pub fn run_token(headers: &HeaderMap) -> Option<&str> {
    bearer_secret(headers).or_else(|| {
        let v = headers.get("x-api-key")?.to_str().ok()?;
        (!v.is_empty() && v.len() <= 512 && !v.chars().any(|c| c.is_whitespace() || c.is_control())).then_some(v)
    })
}

/// The open run a token belongs to.
#[derive(Debug, Clone, Copy)]
pub struct RunAuth {
    pub id: i64,
    pub issue_number: i32,
}

/// The run whose live token the request carries; `None` for a missing, unknown, expired,
/// revoked or finished one.
pub async fn authenticate_run(state: &AppState, headers: &HeaderMap) -> AppResult<Option<RunAuth>> {
    let Some(token) = run_token(headers) else { return Ok(None) };
    let hash = secret_hash(token);
    let row = sqlx::query(
        "SELECT id, issue_number, token_hash FROM agent_runs
         WHERE token_hash = $1 AND finished_at IS NULL AND token_expires_at > now()",
    )
    .bind(&hash)
    .fetch_optional(&state.db)
    .await?;
    Ok(row.and_then(|r| {
        let stored: String = r.get("token_hash");
        constant_time_eq(&stored, &hash).then(|| RunAuth { id: r.get("id"), issue_number: r.get("issue_number") })
    }))
}

fn parse<T: for<'de> Deserialize<'de>>(body: &Bytes) -> AppResult<T> {
    serde_json::from_slice(body).map_err(|e| AppError::bad_request("invalid_body", e.to_string()))
}

fn text(field: &str, v: &str) -> AppResult<()> {
    if v.trim().is_empty() || v.chars().count() > MAX_TEXT {
        return Err(AppError::bad_request("invalid_body", format!("{field} must be 1 to {MAX_TEXT} characters")));
    }
    Ok(())
}

/// The cap of a trigger label.
pub fn run_cap(label: &str) -> Option<f64> {
    let base = label.strip_suffix(":rerun").unwrap_or(label);
    RUN_CAPS.iter().find(|(l, _)| *l == base).map(|(_, c)| *c)
}

/// Any other `/api/agent/*` path (the retired `/api/agent/issues/{n}/evidence` included).
pub async fn not_found() -> AppError {
    AppError::not_found("endpoint")
}

/// 404 `no_evidence`: the run's session opened while its issue had no eligible evidence.
/// Distinct from every other 404, so a caller can tell "ran without evidence" apart.
fn no_evidence() -> AppError {
    AppError::new(StatusCode::NOT_FOUND, "no_evidence", "the run has no evidence")
}

/// `GET /api/agent/runs/{id}/evidence` (that run's token): the evidence snapshot taken when
/// the run's session opened, so later reports never change what the run sees.
pub async fn run_evidence(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    enabled(&state, &ip)?;
    if run_token(&headers).is_none() {
        return Err(unauthorized());
    }
    let run = authenticate_run(&state, &headers).await?.ok_or_else(unauthorized)?;
    // A token only works on its own run's routes.
    if id.parse::<i64>().ok() != Some(run.id) {
        return Err(unauthorized());
    }
    let row = sqlx::query("SELECT evidence_state, evidence_snapshot FROM agent_runs WHERE id = $1")
        .bind(run.id)
        .fetch_one(&state.db)
        .await?;
    snapshot_response(&row)
}

/// The answer for a run whose session opened, from its evidence state: `present` -> 200
/// with the snapshot, `none` -> 404 `no_evidence`, anything else (`cleared` by finish, the
/// reaper or a "Delete my data", or a missing snapshot) -> 409 `evidence_cleared`, so a
/// caller never mistakes a dropped snapshot for "there was no evidence".
fn snapshot_response(row: &sqlx::postgres::PgRow) -> AppResult<Json<Value>> {
    let state: Option<String> = row.get("evidence_state");
    let snapshot: Option<Value> = row.get("evidence_snapshot");
    match (state.as_deref(), snapshot) {
        (Some("present"), Some(v)) => Ok(Json(v)),
        (Some("none"), None) => Err(no_evidence()),
        _ => Err(AppError::new(StatusCode::CONFLICT, "evidence_cleared", "the run's evidence snapshot was cleared")),
    }
}

/// `GET /api/agent/runs/{id}/evidence-snapshot` (ledger token): the same snapshot, for the
/// publish job's leak check. 200 with the snapshot; 404 `no_evidence` when the session
/// opened without evidence; 409 `evidence_cleared` when the snapshot was dropped (reaper,
/// "Delete my data"); 409 `no_session` before a session opened; 409 `already_finished`
/// once the run finished; 404 for an unknown run.
pub async fn evidence_snapshot(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    gate(&state, &ip, &headers)?;
    let id: i64 = id.parse().map_err(|_| AppError::not_found("run"))?;
    let row = sqlx::query(
        "SELECT finished_at IS NOT NULL AS finished, session_opened_at IS NOT NULL AS opened, evidence_state,
                evidence_snapshot
         FROM agent_runs WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| AppError::not_found("run"))?;
    if row.get::<bool, _>("finished") {
        return Err(AppError::new(StatusCode::CONFLICT, "already_finished", "the run is already finished"));
    }
    if !row.get::<bool, _>("opened") {
        return Err(AppError::new(StatusCode::CONFLICT, "no_session", "the run has not opened a session"));
    }
    snapshot_response(&row)
}

/// A run's frozen evidence and the installs whose reports it holds (for "Delete my data").
#[derive(Debug, Clone)]
pub struct EvidenceSnapshot {
    pub evidence: Value,
    pub install_ids: Vec<Uuid>,
}

/// The evidence of issue `number` as the agent would see it, or `None` when there is none.
pub async fn issue_evidence_snapshot(state: &AppState, number: i32) -> AppResult<Option<EvidenceSnapshot>> {
    match issue_evidence(state, number).await {
        Ok(s) => Ok(Some(s)),
        // Both "no linked group" and "no eligible report" are 404: no evidence.
        Err(e) if e.status == StatusCode::NOT_FOUND => Ok(None),
        Err(e) => Err(e),
    }
}

/// The evidence of issue `number`: the newest eligible reports of the group linked to it.
async fn issue_evidence(state: &AppState, number: i32) -> AppResult<EvidenceSnapshot> {
    let group = sqlx::query(
        "SELECT id, title FROM groups WHERE issue_url = 'https://github.com/' || $2::text || '/issues/' || $1::text
         ORDER BY last_seen DESC, id DESC LIMIT 1",
    )
    .bind(number)
    .bind(&state.github_repo)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| AppError::not_found("issue"))?;
    let (group_id, title): (i64, String) = (group.get("id"), group.get("title"));
    let found = sqlx::query(
        "SELECT app_version, trigger, manifest, object_key, install_id FROM reports
         WHERE group_id = $1 AND state = 'complete' AND consent_version >= $2
         ORDER BY completed_at DESC NULLS LAST, created_at DESC LIMIT $3",
    )
    .bind(group_id)
    .bind(state.agent_min_consent_version)
    .bind(MAX_REPORTS as i64)
    .fetch_all(&state.db)
    .await?;
    if found.is_empty() {
        return Err(AppError::not_found("evidence"));
    }
    // Bundle reads are bounded like the ingest scans.
    let _permit = match tokio::time::timeout(state.scan_wait, state.scan_permits.clone().acquire_owned()).await {
        Ok(Ok(p)) => p,
        _ => return Err(AppError::busy()),
    };
    let mut rows = Vec::with_capacity(found.len());
    let mut tails = Vec::with_capacity(found.len());
    let mut install_ids: Vec<Uuid> = found.iter().map(|r| r.get("install_id")).collect();
    install_ids.sort_unstable();
    install_ids.dedup();
    for r in &found {
        rows.push(EvidenceRow {
            app_version: r.get("app_version"),
            trigger: r.get("trigger"),
            manifest: r.get("manifest"),
        });
        let key: String = r.get("object_key");
        tails.push(read_tail(state, &key).await);
    }
    Ok(EvidenceSnapshot { evidence: evidence_response(number, &title, build_evidence(rows, tails)), install_ids })
}

/// The log tail of a stored bundle; empty (and a warning) when it cannot be read, so one
/// bad bundle does not hide the other reports.
async fn read_tail(state: &AppState, key: &str) -> Vec<String> {
    match state.storage.get(key, MAX_BUNDLE_BYTES).await {
        Ok(Some(bytes)) => log_tail(&bytes).unwrap_or_else(|e| {
            tracing::warn!("agent evidence: unreadable bundle: {e}");
            Vec::new()
        }),
        Ok(None) => Vec::new(),
        Err(e) => {
            tracing::warn!("agent evidence: GET bundle failed: {e:#}");
            Vec::new()
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenSession {
    oidc_token: String,
}

/// `POST /api/agent/runs/{id}/session` (GitHub OIDC token): the run token, once per run.
/// 401 for a token that does not verify, 404 for an unknown run, 403 for a run that is
/// finished, older than three hours or opened for another GitHub run or run attempt, 409
/// if the run already has a session.
pub async fn open_session(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    body: Bytes,
) -> AppResult<Json<Value>> {
    enabled(&state, &ip)?;
    let verifier = state.oidc.clone().ok_or_else(|| AppError::not_found("endpoint"))?;
    let id: i64 = id.parse().map_err(|_| AppError::not_found("run"))?;
    let b: OpenSession = parse(&body)?;
    let identity = verifier.verify(&b.oidc_token).await.map_err(|e| {
        tracing::info!(run = id, "agent session refused: {e}");
        AppError::new(StatusCode::UNAUTHORIZED, "unauthorized", "invalid OIDC token")
    })?;
    let row = sqlx::query(
        "SELECT issue_number, github_run_id, github_run_attempt, finished_at IS NOT NULL AS finished,
                started_at + make_interval(hours => $2) <= now() AS expired,
                session_opened_at IS NOT NULL AS opened
         FROM agent_runs WHERE id = $1",
    )
    .bind(id)
    .bind(RUN_HOURS)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| AppError::not_found("run"))?;
    let (row_run, row_attempt, finished, expired, opened): (Option<i64>, Option<i32>, bool, bool, bool) = (
        row.get("github_run_id"),
        row.get("github_run_attempt"),
        row.get("finished"),
        row.get("expired"),
        row.get("opened"),
    );
    let same_run = row_run == Some(identity.run_id) && row_attempt == Some(identity.run_attempt);
    if finished || expired || !same_run {
        return Err(AppError::new(StatusCode::FORBIDDEN, "forbidden", "the run cannot open a session"));
    }
    if opened {
        return Err(conflict_session());
    }
    // Freeze the run's evidence now; the token, the snapshot, its state and its installs are
    // written by the one conditional UPDATE below, so a run with a session always has a
    // state ('present' with its snapshot, or 'none'). Built before the transaction: it
    // reads bundles from storage.
    let snapshot = issue_evidence_snapshot(&state, row.get("issue_number")).await?;
    let (evidence, evidence_state, install_ids) = match snapshot {
        Some(s) => (Some(s.evidence), "present", Some(s.install_ids)),
        None => (None, "none", None),
    };
    let mut raw = [0u8; 32];
    getrandom::getrandom(&mut raw).map_err(|e| AppError::internal("run token", e))?;
    let token = URL_SAFE_NO_PAD.encode(raw);
    let mut tx = state.db.begin().await?;
    // "Delete my data" must not miss this snapshot: share-lock the installs it holds (a
    // delete takes FOR UPDATE on its install row first, so it waits for this commit and its
    // purge then sees the row), and refuse if one was deleted while the evidence was built.
    if let Some(ids) = &install_ids {
        let live: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM (SELECT id FROM installs WHERE id = ANY($1) AND deleted_at IS NULL FOR SHARE) l",
        )
        .bind(ids)
        .fetch_one(&mut *tx)
        .await?;
        if live != ids.len() as i64 {
            // Not consumed: the session can be retried and will rebuild the evidence.
            return Err(AppError::busy());
        }
    }
    let done = sqlx::query_scalar::<_, i64>(
        "UPDATE agent_runs SET token_hash = $2, session_opened_at = now(),
                token_expires_at = LEAST(now(), started_at) + make_interval(hours => $4),
                evidence_snapshot = $6, evidence_state = $7, evidence_install_ids = $8
         WHERE id = $1 AND session_opened_at IS NULL AND finished_at IS NULL AND github_run_id = $3
               AND github_run_attempt = $5 AND started_at + make_interval(hours => $4) > now()
         RETURNING id",
    )
    .bind(id)
    .bind(secret_hash(&token))
    .bind(identity.run_id)
    .bind(RUN_HOURS)
    .bind(identity.run_attempt)
    .bind(&evidence)
    .bind(evidence_state)
    .bind(&install_ids)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    match done {
        Some(_) => Ok(Json(json!({ "run_token": token }))),
        None => Err(conflict_session()), // another session won the race
    }
}

fn conflict_session() -> AppError {
    AppError::new(StatusCode::CONFLICT, "session_exists", "the run already has a session")
}

/// `GET /api/agent/budget` (ledger token): spend since the start of the current UTC month.
pub async fn budget(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
) -> AppResult<Json<Value>> {
    gate(&state, &ip, &headers)?;
    let r = sqlx::query(
        "SELECT to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM') AS month,
                COALESCE(SUM(est_usd), 0)::float8 AS spent,
                COALESCE(SUM(reserved_usd), 0)::float8 AS reserved
         FROM agent_runs
         WHERE started_at >= date_trunc('month', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'",
    )
    .fetch_one(&state.db)
    .await?;
    let (month, spent, reserved): (String, f64, f64) = (r.get("month"), r.get("spent"), r.get("reserved"));
    let cap = state.agent_monthly_cap_usd;
    Ok(Json(json!({
        "month": month,
        "spent_usd": spent,
        "reserved_usd": reserved,
        "cap_usd": cap,
        "remaining_usd": cap - spent - reserved,
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartRun {
    issue_number: i32,
    label: String,
    model: String,
    github_run_id: i64,
    github_run_attempt: i32,
}

/// `POST /api/agent/runs` (ledger token): opens a run for a GitHub Actions run; its cap
/// comes from the label.
pub async fn start_run(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<(StatusCode, Json<Value>)> {
    gate(&state, &ip, &headers)?;
    let b: StartRun = parse(&body)?;
    if b.issue_number < 1 {
        return Err(AppError::bad_request("invalid_body", "issue_number must be at least 1"));
    }
    if b.github_run_id < 1 || b.github_run_attempt < 1 {
        return Err(AppError::bad_request("invalid_body", "github_run_id and github_run_attempt must be at least 1"));
    }
    text("label", &b.label)?;
    text("model", &b.model)?;
    let cap = run_cap(&b.label).ok_or_else(|| {
        AppError::bad_request("invalid_body", "label must be agent:fix, agent:upkeep, agent:design or agent:build")
    })?;
    let inserted = sqlx::query_scalar::<_, i64>(
        "INSERT INTO agent_runs (issue_number, label, model, github_run_id, github_run_attempt, cap_usd)
         VALUES ($1, $2, $3, $4, $5, $6::float8) RETURNING id",
    )
    .bind(b.issue_number)
    .bind(&b.label)
    .bind(&b.model)
    .bind(b.github_run_id)
    .bind(b.github_run_attempt)
    .bind(cap)
    .fetch_one(&state.db)
    .await;
    match inserted {
        Ok(id) => Ok((StatusCode::CREATED, Json(json!({ "id": id })))),
        // One row per GitHub run attempt.
        Err(sqlx::Error::Database(d)) if d.code().as_deref() == Some(UNIQUE_VIOLATION) => {
            Err(AppError::new(StatusCode::CONFLICT, "run_exists", "a run is already open for this GitHub run attempt"))
        }
        Err(e) => Err(e.into()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FinishRun {
    outcome: String,
    pr_url: Option<String>,
    // Older callers still send these; they are ignored (the server's meter is authoritative).
    #[serde(default)]
    #[allow(dead_code)]
    input_tokens: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    #[allow(dead_code)]
    output_tokens: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    #[allow(dead_code)]
    cache_read_tokens: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    #[allow(dead_code)]
    cache_write_tokens: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    #[allow(dead_code)]
    est_usd: Option<serde::de::IgnoredAny>,
}

/// `POST /api/agent/runs/{id}/finish` (ledger token): closes a run once (409 if it already
/// was, 404 if unknown) and revokes its run token. Only `outcome` and `pr_url` are taken.
pub async fn finish_run(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> AppResult<Json<Value>> {
    gate(&state, &ip, &headers)?;
    let id: i64 = id.parse().map_err(|_| AppError::not_found("run"))?;
    let b: FinishRun = parse(&body)?;
    if !matches!(b.outcome.as_str(), "pr" | "blocked" | "over_budget" | "error") {
        return Err(AppError::bad_request("invalid_body", "outcome must be pr, blocked, over_budget or error"));
    }
    if b.pr_url.as_deref().is_some_and(|u| u.len() > MAX_TEXT) {
        return Err(AppError::bad_request("invalid_body", "pr_url is too long"));
    }
    let done = sqlx::query_scalar::<_, i64>(
        "UPDATE agent_runs SET finished_at = now(), outcome = $2, pr_url = $3,
                token_expires_at = LEAST(token_expires_at, now()), evidence_snapshot = NULL,
                evidence_install_ids = NULL,
                evidence_state = CASE WHEN evidence_state = 'present' THEN 'cleared' ELSE evidence_state END
         WHERE id = $1 AND finished_at IS NULL RETURNING id",
    )
    .bind(id)
    .bind(&b.outcome)
    .bind(&b.pr_url)
    .fetch_optional(&state.db)
    .await?;
    if done.is_some() {
        return Ok(Json(json!({ "id": id })));
    }
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM agent_runs WHERE id = $1)")
        .bind(id)
        .fetch_one(&state.db)
        .await?;
    if exists {
        Err(AppError::new(StatusCode::CONFLICT, "already_finished", "the run is already finished"))
    } else {
        Err(AppError::not_found("run"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn caps_by_label() {
        assert_eq!(run_cap("agent:fix"), Some(5.0));
        assert_eq!(run_cap("agent:upkeep"), Some(5.0));
        assert_eq!(run_cap("agent:design"), Some(3.0));
        assert_eq!(run_cap("agent:build"), Some(20.0));
        assert_eq!(run_cap("agent:build:rerun"), Some(20.0));
        for bad in ["agent:opus", "agent:fix:rerun:rerun", "bug", "", "AGENT:FIX"] {
            assert_eq!(run_cap(bad), None, "{bad}");
        }
    }

    #[test]
    fn run_token_from_either_header() {
        let mut h = HeaderMap::new();
        assert_eq!(run_token(&h), None);
        h.insert("x-api-key", HeaderValue::from_static("tok-x"));
        assert_eq!(run_token(&h), Some("tok-x"));
        h.insert("authorization", HeaderValue::from_static("Bearer tok-b"));
        assert_eq!(run_token(&h), Some("tok-b"), "Bearer wins");
        let mut h = HeaderMap::new();
        h.insert("x-api-key", HeaderValue::from_static("a b"));
        assert_eq!(run_token(&h), None);
        h.insert("x-api-key", HeaderValue::from_static(""));
        assert_eq!(run_token(&h), None);
    }
}
