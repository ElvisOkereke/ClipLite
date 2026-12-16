//! Clean-up, run hourly in-process (`REAPER_MODE=internal`) or on demand through
//! `POST /internal/reap` (`external`, see [`crate::routes::internal`]):
//! - pending reports older than 24 h (uploads never completed) and their objects
//! - bucket objects older than 24 h that no completed report references (abandoned or
//!   repeated uploads, leftovers of a failed delete)
//! - metadata older than the 1-year retention
//! - groups left with no reports, no seen-again rows and no triage notes
//! - agent evidence snapshots of finished runs, or of runs older than their token window

use std::collections::HashSet;
use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};
use sqlx::Row;

use crate::grouping::refresh_counts;
use crate::routes::agent::RUN_HOURS;
use crate::{AppState, PENDING_TTL_HOURS};

#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ReapStats {
    pub pending_reports: u64,
    pub expired_reports: u64,
    pub orphan_objects: u64,
    pub empty_groups: u64,
}

/// Metadata retention.
pub const RETENTION_DAYS: i64 = 365;
/// Prefixes the service writes under.
const PREFIXES: [&str; 2] = ["uploads/", "reports/"];

pub async fn reap_once(state: &AppState, now: DateTime<Utc>) -> anyhow::Result<ReapStats> {
    let mut stats = ReapStats::default();
    let pending_cutoff = now - chrono::Duration::hours(PENDING_TTL_HOURS);
    let retention_cutoff = now - chrono::Duration::days(RETENTION_DAYS);

    // 1. Uploads that never completed, and 2. metadata past retention.
    let mut tx = state.db.begin().await?;
    let stale = sqlx::query(
        "DELETE FROM reports WHERE (state = 'pending' AND created_at < $1) OR created_at < $2
         RETURNING object_key, group_id, state",
    )
    .bind(pending_cutoff)
    .bind(retention_cutoff)
    .fetch_all(&mut *tx)
    .await?;
    let seen_groups: Vec<i64> = sqlx::query_scalar(
        "WITH gone AS (DELETE FROM report_seen WHERE last_seen < $1 RETURNING fingerprint)
         SELECT DISTINCT g.id FROM groups g JOIN gone ON gone.fingerprint = g.fingerprint",
    )
    .bind(retention_cutoff)
    .fetch_all(&mut *tx)
    .await?;
    let mut groups: Vec<i64> = stale.iter().map(|r| r.get("group_id")).chain(seen_groups).collect();
    groups.sort_unstable();
    groups.dedup();
    for g in &groups {
        refresh_counts(&mut tx, *g).await?;
    }
    // 3. Groups nobody triaged that have nothing left.
    stats.empty_groups = sqlx::query(
        "DELETE FROM groups g
         WHERE g.status = 'new' AND g.note IS NULL AND g.issue_url IS NULL
           AND NOT EXISTS (SELECT 1 FROM reports r WHERE r.group_id = g.id)
           AND NOT EXISTS (SELECT 1 FROM report_seen s WHERE s.fingerprint = g.fingerprint)",
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    // 3b. Agent evidence snapshots outlive neither their run nor its token window (finish
    // clears them; this catches runs whose publish job never finished them).
    sqlx::query(
        "UPDATE agent_runs SET evidence_snapshot = NULL, evidence_install_ids = NULL,
                evidence_state = CASE WHEN evidence_state = 'present' THEN 'cleared' ELSE evidence_state END
         WHERE evidence_snapshot IS NOT NULL
           AND (finished_at IS NOT NULL OR started_at < $1 - make_interval(hours => $2))",
    )
    .bind(now)
    .bind(RUN_HOURS + 1)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    for r in &stale {
        if r.get::<String, _>("state") == "pending" {
            stats.pending_reports += 1;
        } else {
            stats.expired_reports += 1;
        }
        let key: String = r.get("object_key");
        if let Err(e) = state.storage.delete(&key).await {
            tracing::warn!("reaper: could not delete an object: {e:#}");
        }
    }

    // 4. Objects older than the pending TTL that no completed report references.
    for prefix in PREFIXES {
        let objects = state.storage.list(prefix).await?;
        let old: Vec<String> =
            objects.into_iter().filter(|o| o.last_modified < pending_cutoff).map(|o| o.key).collect();
        for chunk in old.chunks(500) {
            let keep: HashSet<String> =
                sqlx::query_scalar("SELECT object_key FROM reports WHERE object_key = ANY($1) AND state <> 'pending'")
                    .bind(chunk)
                    .fetch_all(&state.db)
                    .await?
                    .into_iter()
                    .collect();
            for key in chunk.iter().filter(|k| !keep.contains(*k)) {
                match state.storage.delete(key).await {
                    Ok(()) => stats.orphan_objects += 1,
                    Err(e) => tracing::warn!("reaper: could not delete an orphan object: {e:#}"),
                }
            }
        }
    }
    state.limiter.prune();
    Ok(stats)
}

/// Runs [`reap_once`] every `every` (first run after one minute), forever.
pub fn spawn(state: AppState, every: StdDuration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        tokio::time::sleep(StdDuration::from_secs(60)).await;
        let mut tick = tokio::time::interval(every);
        loop {
            tick.tick().await;
            match reap_once(&state, Utc::now()).await {
                Ok(s) => tracing::info!(
                    pending = s.pending_reports,
                    expired = s.expired_reports,
                    orphans = s.orphan_objects,
                    groups = s.empty_groups,
                    "reaper run"
                ),
                Err(e) => tracing::error!("reaper run failed: {e:#}"),
            }
        }
    })
}
