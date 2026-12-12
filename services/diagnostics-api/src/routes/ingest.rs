//! Ingest handlers; the contract is `cliplite_diag::api`.
//!
//! Every request: per-IP limit first, then the bearer secret (401 if missing), then the
//! install (404 unknown / 410 deleted / 401 wrong secret), then the per-install limit
//! (not on complete: its create already paid). Rejected requests store nothing.

use axum::body::{to_bytes, Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use cliplite_diag::{
    check_version, redact_leaks, redact_leaks_json, CreateReportRequest, CreateReportResponse, SeenAgainRequest,
};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::auth::{bearer_secret, constant_time_eq, is_valid_hash, secret_hash, ClientIp};
use crate::db::{find_install, is_deleted_secret, lock_install, register_or_verify, share_lock_install, verify};
use crate::error::{AppError, AppResult};
use crate::grouping::{
    clear_empty_titles, is_valid_fingerprint, refresh_counts, server_fingerprint, title, upsert_group,
};
use crate::regress::reopen_if_regressed;
use crate::{bundle, AppState, MAX_BUNDLE_BYTES, MAX_MANIFEST_BYTES, UPLOAD_URL_EXPIRY};

/// Create body: the manifest plus a little room for the other two fields.
const MAX_CREATE_BODY: usize = MAX_MANIFEST_BYTES + 4 * 1024;
const MAX_SEEN_AGAIN_BODY: usize = 4 * 1024;
const MAX_SHORT_FIELD: usize = 64;
/// How long create waits for the install row lock before answering 429 `busy`.
const CREATE_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
/// Most occurrences one seen-again may report, and most stored per (install,
/// fingerprint, app version).
const MAX_SEEN_COUNT: u32 = 1000;

fn limit_ip(state: &AppState, ip: &str) -> AppResult<()> {
    state.limiter.per_ip.check(&ip.to_string()).map_err(AppError::rate_limited)
}

fn limit_install(state: &AppState, id: Uuid) -> AppResult<()> {
    state.limiter.per_install.check(&id).map_err(AppError::rate_limited)
}

fn limit_ip_create(state: &AppState, ip: &str) -> AppResult<()> {
    state.limiter.per_ip_create.check(&ip.to_string()).map_err(AppError::rate_limited)
}

fn limit_global_create(state: &AppState) -> AppResult<()> {
    state.limiter.global_create.check(&()).map_err(AppError::rate_limited)
}

/// The SHA-256 of the bearer secret; the secret itself goes no further.
fn bearer_hash(headers: &HeaderMap) -> AppResult<String> {
    bearer_secret(headers).map(secret_hash).ok_or_else(AppError::unauthorized)
}

async fn read_body(body: Body, max: usize, code: &'static str) -> AppResult<Bytes> {
    to_bytes(body, max).await.map_err(|_| AppError::too_large(code, format!("request body over {max} bytes")))
}

fn invalid(message: impl Into<String>) -> AppError {
    AppError::bad_request("invalid_request", message)
}

/// `app_version` / `git_sha`: 1-64 characters from `[A-Za-z0-9._+-]`.
fn version_field(name: &str, v: &str) -> AppResult<()> {
    let ok = !v.is_empty()
        && v.len() <= MAX_SHORT_FIELD
        && v.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'));
    if !ok {
        return Err(invalid(format!("{name} must be 1-{MAX_SHORT_FIELD} characters from [A-Za-z0-9._+-]")));
    }
    Ok(())
}

fn parse_install_id(s: &str) -> AppResult<Uuid> {
    Uuid::parse_str(s).map_err(|_| AppError::bad_request("invalid_install_id", "install_id must be a UUID"))
}

fn upload_key(install: Uuid, report: Uuid) -> String {
    format!("uploads/{install}/{report}.zip")
}

fn bundle_key(install: Uuid, report: Uuid) -> String {
    format!("reports/{install}/{report}.zip")
}

/// `POST /v1/reports`
pub async fn create_report(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    body: Body,
) -> AppResult<Json<CreateReportResponse>> {
    limit_ip(&state, &ip)?;
    let hash = bearer_hash(&headers)?;
    let raw = read_body(body, MAX_CREATE_BODY, "manifest_too_large").await?;

    // Version first, so a future manifest shape is reported as a schema problem.
    let v: Value = serde_json::from_slice(&raw).map_err(|_| invalid("body is not valid JSON"))?;
    let manifest_value = v.get("manifest").filter(|m| m.is_object()).ok_or_else(|| invalid("manifest missing"))?;
    let version = manifest_value.get("schema_version").and_then(Value::as_u64);
    match version.map(u32::try_from) {
        Some(Ok(n)) if check_version(n).is_ok() => {}
        _ => {
            return Err(AppError::bad_request(
                "unsupported_schema",
                format!("unsupported schema_version (supported: {})", cliplite_diag::SCHEMA_VERSION),
            ))
        }
    }
    let manifest_len = serde_json::to_vec(manifest_value).map(|b| b.len()).unwrap_or(usize::MAX);
    if manifest_len > MAX_MANIFEST_BYTES {
        return Err(AppError::too_large("manifest_too_large", format!("manifest over {MAX_MANIFEST_BYTES} bytes")));
    }
    let req: CreateReportRequest = serde_json::from_value(v).map_err(|e| invalid(format!("invalid request: {e}")))?;
    if req.bundle_bytes == 0 {
        return Err(invalid("bundle_bytes must be positive"));
    }
    if req.bundle_bytes > MAX_BUNDLE_BYTES {
        return Err(AppError::too_large("bundle_too_large", format!("bundle over {MAX_BUNDLE_BYTES} bytes")));
    }
    if !is_valid_hash(&req.install_secret_hash) {
        return Err(invalid("install_secret_hash must be 64 lowercase hex characters"));
    }
    if !constant_time_eq(&hash, &req.install_secret_hash) {
        return Err(AppError::unauthorized());
    }
    let m = &req.manifest;
    let install_id = parse_install_id(&m.install_id)?;
    version_field("app_version", &m.app_version)?;
    version_field("git_sha", &m.git_sha)?;

    // Never trust a client fingerprint: computed here from the inputs.
    let (fp_version, fingerprint) = server_fingerprint(&m.fingerprint_inputs);
    let mut title_inputs = m.fingerprint_inputs.clone();
    title_inputs.encoder = redact_leaks(&title_inputs.encoder).0;
    title_inputs.capture_source = redact_leaks(&title_inputs.capture_source).0;
    title_inputs.error_template = title_inputs.error_template.map(|t| redact_leaks(&t).0);
    let mut stored = serde_json::to_value(m).map_err(|e| AppError::internal("encode manifest", e))?;
    let manifest_redactions = redact_leaks_json(&mut stored);
    let trigger =
        serde_json::to_value(m.trigger.kind).ok().and_then(|t| t.as_str().map(str::to_string)).unwrap_or_default();

    let report_id = Uuid::new_v4();
    let key = upload_key(install_id, report_id);
    let mut tx = state.db.begin().await?;
    // A complete may hold this install's share lock while it scans; don't wait long.
    sqlx::query(&format!("SET LOCAL lock_timeout = '{}ms'", CREATE_LOCK_TIMEOUT.as_millis())).execute(&mut *tx).await?;
    register_or_verify(&mut tx, install_id, &hash).await?;
    // Cheapest-to-spend limits last: a create refused by the per-IP share must not have
    // taken an install token, and one refused per install or per IP must not take a global
    // one. The install budget is only touched after the secret is verified, so a stranger
    // cannot spend it (on 429 the transaction rolls back, including a first registration).
    limit_ip_create(&state, &ip)?;
    limit_install(&state, install_id)?;
    limit_global_create(&state)?;
    let group_id = upsert_group(&mut tx, fp_version, &fingerprint, &title(&title_inputs)).await?;
    sqlx::query(
        "INSERT INTO reports (id, install_id, group_id, app_version, git_sha, trigger, manifest, object_key,
                              bundle_bytes, server_redacted, consent_version)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(report_id)
    .bind(install_id)
    .bind(group_id)
    .bind(&m.app_version)
    .bind(&m.git_sha)
    .bind(&trigger)
    .bind(&stored)
    .bind(&key)
    .bind(req.bundle_bytes as i64)
    .bind(manifest_redactions > 0)
    // Out of range means unknown, like an old client: NULL, never a huge consented version.
    .bind(m.consent_version.and_then(|v| i32::try_from(v).ok()))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let put = state.storage.presign_put(&key, req.bundle_bytes, UPLOAD_URL_EXPIRY);
    tracing::info!(report = %report_id, install = %install_id, group = group_id, manifest_redactions, "report created");
    Ok(Json(CreateReportResponse {
        report_id: report_id.to_string(),
        upload_url: put.url,
        expires_in_s: UPLOAD_URL_EXPIRY.as_secs() as u32,
        upload_headers: put.headers,
    }))
}

/// `POST /v1/reports/{id}/complete`
///
/// Runs under a scan slot ([`AppState::scan_permits`]) and holds the report row lock
/// (`FOR UPDATE`, after a share lock on the install, the same order as delete) from the
/// state check to the final update, so a second complete waits and then sees `complete`.
pub async fn complete_report(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> AppResult<StatusCode> {
    limit_ip(&state, &ip)?;
    let hash = bearer_hash(&headers)?;
    let report_id = Uuid::parse_str(&id).map_err(|_| AppError::not_found("report"))?;

    let install_id: Uuid = {
        let mut conn = state.db.acquire().await?;
        let install: Option<Uuid> = sqlx::query_scalar("SELECT install_id FROM reports WHERE id = $1")
            .bind(report_id)
            .fetch_optional(&mut *conn)
            .await?;
        let Some(install_id) = install else {
            // A late complete after "Delete my data" is told the install is gone.
            return Err(if is_deleted_secret(&mut conn, &hash).await? {
                AppError::gone()
            } else {
                AppError::not_found("report")
            });
        };
        verify(find_install(&mut conn, install_id).await?, &hash)?;
        install_id
    };
    // No per-install charge: a complete is 1:1 with a create that already paid, and
    // charging it could leave an uploaded report unable to ever complete.

    let _permit = match tokio::time::timeout(state.scan_wait, state.scan_permits.clone().acquire_owned()).await {
        Ok(Ok(p)) => p,
        _ => return Err(AppError::busy()),
    };

    let mut tx = state.db.begin().await?;
    verify(share_lock_install(&mut tx, install_id).await?, &hash)?;
    let row = sqlx::query("SELECT state, object_key, bundle_bytes FROM reports WHERE id = $1 FOR UPDATE")
        .bind(report_id)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(row) = row else {
        return Err(AppError::not_found("report"));
    };
    if row.get::<String, _>("state") != "pending" {
        return Ok(StatusCode::OK);
    }
    let key: String = row.get("object_key");
    let expected = row.get::<i64, _>("bundle_bytes") as u64;

    // Drops a pending report that can never complete, with its object.
    async fn discard(
        state: &AppState,
        mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
        report_id: Uuid,
        key: &str,
        err: AppError,
    ) -> AppResult<StatusCode> {
        sqlx::query("DELETE FROM reports WHERE id = $1").bind(report_id).execute(&mut *tx).await?;
        tx.commit().await?;
        if let Err(e) = state.storage.delete(key).await {
            tracing::warn!(report = %report_id, "could not delete a rejected upload (the reaper will): {e:#}");
        }
        Err(err)
    }
    let missing = || AppError::bad_request("upload_missing", "no uploaded bundle for this report");

    let head = state.storage.head(&key).await.map_err(|e| AppError::internal("HEAD upload", format!("{e:#}")))?;
    let Some(head) = head else {
        return discard(&state, tx, report_id, &key, missing()).await;
    };
    if head.size != expected {
        let e = AppError::bad_request("size_mismatch", "uploaded bundle size does not match bundle_bytes");
        return discard(&state, tx, report_id, &key, e).await;
    }
    let bytes = state
        .storage
        .get(&key, MAX_BUNDLE_BYTES)
        .await
        .map_err(|e| AppError::internal("GET upload", format!("{e:#}")))?;
    let Some(bytes) = bytes else {
        return discard(&state, tx, report_id, &key, missing()).await;
    };
    let cleaned = tokio::task::spawn_blocking(move || bundle::clean(&bytes))
        .await
        .map_err(|e| AppError::internal("scan bundle", e))?;
    let cleaned = match cleaned {
        Ok(c) => c,
        Err(e) => {
            return discard(&state, tx, report_id, &key, AppError::bad_request("invalid_bundle", e.to_string())).await
        }
    };

    // Only the rebuilt, scanned copy is kept, under a key the client was never given a
    // URL for (a still-valid upload URL could otherwise replace it after this check).
    let final_key = bundle_key(install_id, report_id);
    state
        .storage
        .put(&final_key, Bytes::from(cleaned.bytes))
        .await
        .map_err(|e| AppError::internal("PUT bundle", format!("{e:#}")))?;
    let new_state = if cleaned.redactions > 0 { "redacted" } else { "complete" };
    let (group_id, app_version): (i64, String) = sqlx::query_as(
        "UPDATE reports SET state = $2, server_redacted = server_redacted OR $3, object_key = $4,
                completed_at = now()
         WHERE id = $1
         RETURNING group_id, app_version",
    )
    .bind(report_id)
    .bind(new_state)
    .bind(cleaned.redactions > 0)
    .bind(&final_key)
    .fetch_one(&mut *tx)
    .await?;
    // Only a verified, clean report is evidence of a regression (not a pending or
    // redacted one).
    if new_state == "complete" {
        reopen_if_regressed(&mut tx, group_id, &app_version).await?;
    }
    refresh_counts(&mut tx, group_id).await?;
    // If the commit fails, the bundle under `final_key` has no completed row and the
    // reaper removes it.
    tx.commit().await?;

    if let Err(e) = state.storage.delete(&key).await {
        tracing::warn!(report = %report_id, "could not delete the original upload (the reaper will): {e:#}");
    }
    tracing::info!(report = %report_id, install = %install_id, redactions = cleaned.redactions, state = new_state, "report completed");
    Ok(StatusCode::OK)
}

/// `POST /v1/reports/seen-again`
pub async fn seen_again(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    body: Body,
) -> AppResult<StatusCode> {
    limit_ip(&state, &ip)?;
    let hash = bearer_hash(&headers)?;
    let raw = read_body(body, MAX_SEEN_AGAIN_BODY, "too_large").await?;
    let req: SeenAgainRequest = serde_json::from_slice(&raw).map_err(|e| invalid(format!("invalid request: {e}")))?;
    let install_id = parse_install_id(&req.install_id)?;
    if !is_valid_fingerprint(&req.fingerprint) {
        return Err(AppError::bad_request("invalid_fingerprint", "fingerprint must be v<n>:<sha256 hex>"));
    }
    version_field("app_version", &req.app_version)?;
    if req.count == 0 || req.count > MAX_SEEN_COUNT {
        return Err(invalid(format!("count must be 1-{MAX_SEEN_COUNT}")));
    }
    {
        let mut conn = state.db.acquire().await?;
        verify(find_install(&mut conn, install_id).await?, &hash)?;
    }
    limit_install(&state, install_id)?;

    let mut tx = state.db.begin().await?;
    verify(lock_install(&mut tx, install_id).await?, &hash)?;
    // Only for a group this install has a completed report in, from the same app version:
    // nobody can inflate a group they never reported, or multiply one report by varying
    // app_version (404 makes the client drop the ping).
    let groups: Vec<i64> = sqlx::query_scalar(
        "SELECT DISTINCT g.id FROM groups g JOIN reports r ON r.group_id = g.id
         WHERE g.fingerprint = $1 AND r.install_id = $2 AND r.app_version = $3 AND r.state <> 'pending'",
    )
    .bind(&req.fingerprint)
    .bind(install_id)
    .bind(&req.app_version)
    .fetch_all(&mut *tx)
    .await?;
    if groups.is_empty() {
        return Err(AppError::not_found("report group for this install"));
    }
    sqlx::query(
        "INSERT INTO report_seen (install_id, fingerprint, app_version, count, last_seen)
         VALUES ($1, $2, $3, LEAST($4, $5), now())
         ON CONFLICT (install_id, fingerprint, app_version)
         DO UPDATE SET count = LEAST(report_seen.count + EXCLUDED.count, $5), last_seen = now()",
    )
    .bind(install_id)
    .bind(&req.fingerprint)
    .bind(&req.app_version)
    .bind(i64::from(req.count))
    .bind(i64::from(MAX_SEEN_COUNT))
    .execute(&mut *tx)
    .await?;
    for g in groups {
        reopen_if_regressed(&mut tx, g, &req.app_version).await?;
        refresh_counts(&mut tx, g).await?;
    }
    tx.commit().await?;
    tracing::info!(install = %install_id, count = req.count, "seen again");
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /v1/installs/{id}`: deletes every row and object of the install and marks
/// it deleted; later requests for it get 410.
pub async fn delete_install(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> AppResult<StatusCode> {
    limit_ip(&state, &ip)?;
    let hash = bearer_hash(&headers)?;
    let install_id = Uuid::parse_str(&id).map_err(|_| AppError::not_found("install"))?;
    {
        let mut conn = state.db.acquire().await?;
        verify(find_install(&mut conn, install_id).await?, &hash)?;
    }
    limit_install(&state, install_id)?;

    let mut tx = state.db.begin().await?;
    verify(lock_install(&mut tx, install_id).await?, &hash)?;
    sqlx::query("UPDATE installs SET deleted_at = now() WHERE id = $1").bind(install_id).execute(&mut *tx).await?;
    let reports = sqlx::query("DELETE FROM reports WHERE install_id = $1 RETURNING object_key, group_id")
        .bind(install_id)
        .fetch_all(&mut *tx)
        .await?;
    let seen: Vec<String> = sqlx::query_scalar("DELETE FROM report_seen WHERE install_id = $1 RETURNING fingerprint")
        .bind(install_id)
        .fetch_all(&mut *tx)
        .await?;
    let mut keys: Vec<String> = reports.iter().map(|r| r.get("object_key")).collect();
    let mut groups: Vec<i64> = reports.iter().map(|r| r.get("group_id")).collect();
    if !seen.is_empty() {
        let g: Vec<i64> = sqlx::query_scalar("SELECT id FROM groups WHERE fingerprint = ANY($1)")
            .bind(&seen)
            .fetch_all(&mut *tx)
            .await?;
        groups.extend(g);
    }
    groups.sort_unstable();
    groups.dedup();
    for &g in &groups {
        refresh_counts(&mut tx, g).await?;
    }
    // A title built from this install's error text does not outlive its reports.
    clear_empty_titles(&mut tx, &groups).await?;
    // Nor do agent evidence snapshots holding its reports. 'cleared' (not 'none') makes a
    // run in progress fail closed instead of looking as if it had no evidence.
    sqlx::query(
        "UPDATE agent_runs SET evidence_snapshot = NULL, evidence_install_ids = NULL, evidence_state = 'cleared'
         WHERE $1 = ANY(evidence_install_ids)",
    )
    .bind(install_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    // Objects after the commit: anything a racing request writes later has no row and is
    // removed here or by the reaper.
    for prefix in [format!("uploads/{install_id}/"), format!("reports/{install_id}/")] {
        match state.storage.list(&prefix).await {
            Ok(objs) => keys.extend(objs.into_iter().map(|o| o.key)),
            Err(e) => tracing::warn!(install = %install_id, "could not list objects (the reaper will clean up): {e:#}"),
        }
    }
    keys.sort();
    keys.dedup();
    let mut failed = 0;
    for k in &keys {
        if state.storage.delete(k).await.is_err() {
            failed += 1;
        }
    }
    if failed > 0 {
        tracing::warn!(install = %install_id, failed, "some objects could not be deleted (the reaper will)");
    }
    tracing::info!(install = %install_id, objects = keys.len(), "install deleted");
    Ok(StatusCode::NO_CONTENT)
}
