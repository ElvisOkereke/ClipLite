//! Private `/api/agent/*` endpoints for the triage agent: evidence for an issue, the monthly
//! budget, and the run ledger. Two bearer tokens, one per purpose: the evidence token reads
//! report evidence, the ledger token reads the budget and writes runs. A route answers 404
//! while its token is unset, 429 per client IP (one limiter shared by all of them), and
//! 401 for a wrong token (the other token included).

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;

use crate::auth::{bearer_secret, constant_time_eq, secret_hash, ClientIp};
use crate::error::{AppError, AppResult};
use crate::evidence::{build_evidence, evidence_response, log_tail, EvidenceRow, MAX_REPORTS};
use crate::{AppState, MAX_BUNDLE_BYTES};

/// Longest accepted `label`, `model` and `pr_url`.
const MAX_TEXT: usize = 500;
/// Largest accepted `est_usd` (the column is `numeric(10,4)`).
const MAX_USD: f64 = 99_999.0;

/// 404 while `token` is unset; then the per-IP limit; then the bearer check.
fn gate(state: &AppState, ip: &str, headers: &HeaderMap, token: &Option<std::sync::Arc<str>>) -> AppResult<()> {
    let token = token.as_ref().ok_or_else(|| AppError::not_found("endpoint"))?;
    state.limiter.per_ip_agent.check(&ip.to_string()).map_err(AppError::rate_limited)?;
    // Compare digests: constant time, and independent of the token's length.
    let ok = bearer_secret(headers).is_some_and(|s| constant_time_eq(&secret_hash(s), &secret_hash(token)));
    if ok {
        Ok(())
    } else {
        Err(AppError::new(StatusCode::UNAUTHORIZED, "unauthorized", "missing or invalid token"))
    }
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

/// `GET /api/agent/issues/{number}/evidence` (evidence token).
pub async fn evidence(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(number): Path<String>,
) -> AppResult<Json<Value>> {
    gate(&state, &ip, &headers, &state.agent_evidence_token)?;
    let number: i32 = number.parse().ok().filter(|n| *n > 0).ok_or_else(|| AppError::not_found("issue"))?;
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
        "SELECT app_version, trigger, manifest, object_key FROM reports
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
    for r in &found {
        rows.push(EvidenceRow {
            app_version: r.get("app_version"),
            trigger: r.get("trigger"),
            manifest: r.get("manifest"),
        });
        let key: String = r.get("object_key");
        tails.push(read_tail(&state, &key).await);
    }
    Ok(Json(evidence_response(number, &title, build_evidence(rows, tails))))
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

/// `GET /api/agent/budget` (ledger token): spend since the start of the current UTC month.
pub async fn budget(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
) -> AppResult<Json<Value>> {
    gate(&state, &ip, &headers, &state.agent_ledger_token)?;
    let r = sqlx::query(
        "SELECT to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM') AS month,
                COALESCE(SUM(est_usd), 0)::float8 AS spent
         FROM agent_runs
         WHERE started_at >= date_trunc('month', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'",
    )
    .fetch_one(&state.db)
    .await?;
    let (month, spent): (String, f64) = (r.get("month"), r.get("spent"));
    let cap = state.agent_monthly_cap_usd;
    Ok(Json(json!({ "month": month, "spent_usd": spent, "cap_usd": cap, "remaining_usd": cap - spent })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartRun {
    issue_number: i32,
    label: String,
    model: String,
}

/// `POST /api/agent/runs` (ledger token): opens a run.
pub async fn start_run(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<(StatusCode, Json<Value>)> {
    gate(&state, &ip, &headers, &state.agent_ledger_token)?;
    let b: StartRun = parse(&body)?;
    if b.issue_number < 1 {
        return Err(AppError::bad_request("invalid_body", "issue_number must be at least 1"));
    }
    text("label", &b.label)?;
    text("model", &b.model)?;
    let id: i64 =
        sqlx::query_scalar("INSERT INTO agent_runs (issue_number, label, model) VALUES ($1, $2, $3) RETURNING id")
            .bind(b.issue_number)
            .bind(&b.label)
            .bind(&b.model)
            .fetch_one(&state.db)
            .await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FinishRun {
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    cache_write_tokens: i64,
    est_usd: f64,
    outcome: String,
    pr_url: Option<String>,
}

/// `POST /api/agent/runs/{id}/finish` (ledger token): closes a run once (409 if it already
/// was, 404 if unknown).
pub async fn finish_run(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> AppResult<Json<Value>> {
    gate(&state, &ip, &headers, &state.agent_ledger_token)?;
    let id: i64 = id.parse().map_err(|_| AppError::not_found("run"))?;
    let b: FinishRun = parse(&body)?;
    if !matches!(b.outcome.as_str(), "pr" | "blocked" | "over_budget" | "error") {
        return Err(AppError::bad_request("invalid_body", "outcome must be pr, blocked, over_budget or error"));
    }
    if [b.input_tokens, b.output_tokens, b.cache_read_tokens, b.cache_write_tokens].iter().any(|n| *n < 0) {
        return Err(AppError::bad_request("invalid_body", "token counts must not be negative"));
    }
    if !b.est_usd.is_finite() || !(0.0..=MAX_USD).contains(&b.est_usd) {
        return Err(AppError::bad_request("invalid_body", "est_usd must be between 0 and 99999"));
    }
    if b.pr_url.as_deref().is_some_and(|u| u.len() > MAX_TEXT) {
        return Err(AppError::bad_request("invalid_body", "pr_url is too long"));
    }
    let done = sqlx::query_scalar::<_, i64>(
        "UPDATE agent_runs SET finished_at = now(), input_tokens = $2, output_tokens = $3,
                cache_read_tokens = $4, cache_write_tokens = $5, est_usd = $6::float8::numeric,
                outcome = $7, pr_url = $8
         WHERE id = $1 AND finished_at IS NULL RETURNING id",
    )
    .bind(id)
    .bind(b.input_tokens)
    .bind(b.output_tokens)
    .bind(b.cache_read_tokens)
    .bind(b.cache_write_tokens)
    .bind(b.est_usd)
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
