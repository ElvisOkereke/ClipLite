//! The offline upload queue: report zips in `app_dir()/reports/pending/`,
//! each with a JSON sidecar `{fingerprint, app_version, attempts, next_try, ...}`.
//!
//! - **Caps:** at most 20 reports or 50 MB; the oldest are dropped first.
//! - **Backoff:** 1 min doubling up to 1 h. An unreachable server (no
//!   connection at all) pauses the whole queue and never counts against a
//!   report. Any other failure backs off only that report, the pass goes on,
//!   and the report is dropped after 10 such attempts.
//! - **De-dup:** `reports/sent.json` maps `fingerprint|app_version` to the last
//!   full send. Within 24 h an automatic report becomes a `seen-again` ping
//!   (one per key and pass, with the count). Manual reports are always sent.
//! - **Consent:** automatic reports are sent only with consent; a manual report
//!   the user confirmed is sent regardless. Uploading needs an `https://`
//!   endpoint ([`upload_enabled`]).
//! - **Errors** (see `cliplite_diag::api`): 400/404/413 drop the report, 401
//!   stops uploading until the identity rotates, 410 rotates the identity and
//!   drops the queue, 429 waits `retry_after_s` (a report is dropped after 10
//!   of them). A report whose bundle is uploaded keeps its server report id:
//!   within the 10-minute upload window the next attempt only completes it,
//!   falling back to a fresh create when the server answers 400/404.
//! - **Delete my data:** remembers the old identity for deletion, then clears
//!   the queue, previews and ledger, rotates the identity and deletes on the
//!   server; failed deletes are retried with backoff (no consent needed).
//!   Pending deletes (they hold secrets) live next to `diag_identity.json`,
//!   never in the shareable `reports/` folder.
//!
//! Network calls never run under the queue lock. [`Queue::clear`] and a delete
//! bump a generation counter: an upload in flight stops before its next step
//! and writes nothing back, and a report built meanwhile is discarded
//! ([`Queue::enqueue_built`]).
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::Context;
use cliplite_diag::ReportManifest;
use serde::{Deserialize, Serialize};

pub use super::client::upload_enabled;
use super::client::{ApiClient, ClientError, Disposition, Transport};
use super::identity::{self, Identity};

pub const MAX_REPORTS: usize = 20;
pub const MAX_QUEUE_BYTES: u64 = 50 * 1024 * 1024;
pub const BACKOFF_MIN_S: u64 = 60;
pub const BACKOFF_MAX_S: u64 = 3600;
pub const DEDUP_WINDOW_S: u64 = 24 * 3600;
/// A report failing this many times (server reachable) is dropped.
pub const MAX_ATTEMPTS: u32 = 10;
/// A report rate limited (`429`) this many times is dropped.
pub const MAX_RATE_LIMITED: u32 = 10;
/// Manual-report previews kept in `reports/preview/`.
pub const MAX_PREVIEWS: usize = 3;
/// Identities whose server data still has to be deleted (next to the identity file).
pub const PENDING_DELETES_FILE: &str = "diag_pending_deletes.json";

/// May a report be built? Automatic reports need consent; a manual report
/// is built as a preview and only sent after the user confirms.
pub fn should_build(consent: Option<bool>, manual: bool) -> bool {
    manual || consent == Some(true)
}

/// Wait after the `attempts`-th failure: 1 min doubling, at most 1 h.
pub fn backoff_s(attempts: u32) -> u64 {
    let doublings = attempts.saturating_sub(1).min(16);
    (BACKOFF_MIN_S << doublings).min(BACKOFF_MAX_S)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sidecar {
    pub fingerprint: String,
    pub app_version: String,
    /// Failures with the server reachable (dropped at [`MAX_ATTEMPTS`]).
    pub attempts: u32,
    /// Unix s; 0 = now.
    pub next_try: u64,
    /// Confirmed by the user ("Send a report now"): sent without consent and never de-duplicated.
    #[serde(default)]
    pub manual: bool,
    /// Unix s when queued (oldest first).
    #[serde(default)]
    pub queued_at: u64,
    /// A server report whose bundle is uploaded but not yet completed: the
    /// next attempt only completes it (until [`Sidecar::report_expires`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_id: Option<String>,
    /// Unix s when `report_id`'s upload window ends.
    #[serde(default)]
    pub report_expires: u64,
    /// `429` answers for this report (dropped at [`MAX_RATE_LIMITED`]).
    #[serde(default)]
    pub rate_limited: u32,
}

impl Sidecar {
    /// The uploaded report to complete, while its upload window lasts.
    pub fn live_report(&self, now: u64) -> Option<&str> {
        self.report_id.as_deref().filter(|_| now < self.report_expires)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueLimits {
    pub max_reports: usize,
    pub max_bytes: u64,
}

impl Default for QueueLimits {
    fn default() -> Self {
        QueueLimits { max_reports: MAX_REPORTS, max_bytes: MAX_QUEUE_BYTES }
    }
}

/// What a pass may do.
#[derive(Debug, Clone)]
pub struct UploadConfig {
    pub consent: bool,
    pub endpoint: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PassSummary {
    pub sent: usize,
    pub seen_again: usize,
    pub dropped: usize,
    pub retry: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeleteOutcome {
    /// The server confirmed (or had nothing for this install).
    Deleted,
    /// Offline or uploading disabled: retried on later passes.
    Queued,
    /// No identity: nothing was ever sent.
    NothingToDelete,
}

/// `reports/upload_state.json` (no secrets: the reports folder may be shared).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct UploadState {
    #[serde(default)]
    last_sent: Option<u64>,
    /// No request before this (unix s): unreachable server or `429`.
    #[serde(default)]
    not_before: u64,
    /// Consecutive passes that could not reach the server.
    #[serde(default)]
    offline_attempts: u32,
    /// The install id the server refused with `401`.
    #[serde(default)]
    auth_blocked_install: Option<String>,
}

/// An identity whose server data still has to be deleted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PendingDelete {
    identity: Identity,
    attempts: u32,
    next_try: u64,
}

#[derive(Clone)]
pub struct Queue {
    root: PathBuf,
    limits: QueueLimits,
    lock: Arc<Mutex<()>>,
    generation: Arc<AtomicU64>,
}

enum Flow {
    Continue,
    Stop,
}

impl Queue {
    /// `root` is `app_dir()` (identity files, `reports/`).
    pub fn new(root: &Path) -> Queue {
        Queue::with_limits(root, QueueLimits::default())
    }

    pub fn with_limits(root: &Path, limits: QueueLimits) -> Queue {
        Queue { root: root.to_path_buf(), limits, lock: Arc::default(), generation: Arc::default() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn reports_dir(&self) -> PathBuf {
        self.root.join("reports")
    }

    pub fn pending_dir(&self) -> PathBuf {
        self.reports_dir().join("pending")
    }

    pub fn preview_dir(&self) -> PathBuf {
        self.reports_dir().join("preview")
    }

    fn state_path(&self) -> PathBuf {
        self.reports_dir().join("upload_state.json")
    }

    fn ledger_path(&self) -> PathBuf {
        self.reports_dir().join("sent.json")
    }

    fn deletes_path(&self) -> PathBuf {
        self.root.join(PENDING_DELETES_FILE)
    }

    fn guard(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Bumped by [`Queue::clear`], deletes and a `410`. Take it before building
    /// a report and pass it to [`Queue::enqueue_built`].
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// May an automatic report be built? Only with consent, and only in a
    /// build that can send ([`upload_enabled`]). Returns the generation to pass
    /// to [`Queue::enqueue_built`]. The generation is taken before consent is
    /// read, so turning diagnostics off at any point after discards the build.
    pub fn build_ticket(&self, read: impl FnOnce() -> UploadConfig) -> Option<u64> {
        let generation = self.generation();
        let cfg = read();
        (upload_enabled(&cfg.endpoint) && should_build(Some(cfg.consent), false)).then_some(generation)
    }

    // ── Files ────────────────────────────────────────────────────────────────

    fn load_state(&self) -> UploadState {
        read_json(&self.state_path()).unwrap_or_default()
    }

    fn save_state(&self, s: &UploadState) {
        write_json(&self.state_path(), s);
    }

    fn update_state(&self, f: impl FnOnce(&mut UploadState)) {
        let mut s = self.load_state();
        f(&mut s);
        self.save_state(&s);
    }

    fn load_deletes(&self) -> Vec<PendingDelete> {
        read_json(&self.deletes_path()).unwrap_or_default()
    }

    fn save_deletes(&self, d: &[PendingDelete]) {
        if d.is_empty() {
            let _ = std::fs::remove_file(self.deletes_path());
        } else {
            write_json(&self.deletes_path(), &d);
        }
    }

    fn update_delete(&self, install_id: &str, f: impl FnOnce(&mut Vec<PendingDelete>, usize)) {
        let mut d = self.load_deletes();
        if let Some(i) = d.iter().position(|p| p.identity.install_id == install_id) {
            f(&mut d, i);
            self.save_deletes(&d);
        }
    }

    fn load_ledger(&self) -> BTreeMap<String, u64> {
        read_json(&self.ledger_path()).unwrap_or_default()
    }

    fn record_sent(&self, key: &str, now: u64) {
        let mut l = self.load_ledger();
        l.retain(|_, t| now.saturating_sub(*t) < DEDUP_WINDOW_S);
        l.insert(key.to_string(), now);
        write_json(&self.ledger_path(), &l);
    }

    fn recently_sent(&self, key: &str, now: u64) -> bool {
        self.load_ledger().get(key).is_some_and(|t| now.saturating_sub(*t) < DEDUP_WINDOW_S)
    }

    fn remove_item(zip: &Path) {
        let _ = std::fs::remove_file(zip);
        let _ = std::fs::remove_file(sidecar_path(zip));
    }

    fn zips_in(dir: &Path) -> Vec<PathBuf> {
        let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
        rd.flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("zip")))
            .collect()
    }

    fn empty_dir(dir: &Path) {
        if let Ok(rd) = std::fs::read_dir(dir) {
            for p in rd.flatten().map(|e| e.path()) {
                let _ = std::fs::remove_file(p);
            }
        }
    }

    // ── Queue ────────────────────────────────────────────────────────────────

    /// Queue a report zip that is already in `pending/`.
    pub fn enqueue(&self, zip: &Path, manual: bool, now: u64) -> anyhow::Result<()> {
        let _g = self.guard();
        self.enqueue_locked(zip, manual, now)?;
        self.enforce_caps_locked();
        Ok(())
    }

    /// Queue an automatic report built since `generation` was taken. If the
    /// queue was cleared meanwhile (diagnostics turned off, data deleted), the
    /// zip is removed instead; returns whether it was queued.
    pub fn enqueue_built(&self, zip: &Path, generation: u64, now: u64) -> anyhow::Result<bool> {
        let _g = self.guard();
        if self.generation() != generation {
            Self::remove_item(zip);
            return Ok(false);
        }
        self.enqueue_locked(zip, false, now)?;
        self.enforce_caps_locked();
        Ok(true)
    }

    fn enqueue_locked(&self, zip: &Path, manual: bool, now: u64) -> anyhow::Result<()> {
        let manifest = read_manifest(zip)?;
        let side = Sidecar {
            fingerprint: cliplite_diag::fingerprint(&manifest.fingerprint_inputs),
            app_version: manifest.app_version,
            attempts: 0,
            next_try: 0,
            manual,
            queued_at: now,
            report_id: None,
            report_expires: 0,
            rate_limited: 0,
        };
        try_write_json(&sidecar_path(zip), &side).context("write report sidecar")
    }

    /// Queued reports, oldest first (a zip without a readable sidecar is not
    /// an item yet: the next pass adopts it).
    pub fn items(&self) -> Vec<(PathBuf, Sidecar)> {
        let mut v: Vec<(PathBuf, Sidecar)> = Self::zips_in(&self.pending_dir())
            .into_iter()
            .filter_map(|z| read_json::<Sidecar>(&sidecar_path(&z)).map(|s| (z, s)))
            .collect();
        v.sort_by(|a, b| (a.1.queued_at, &a.0).cmp(&(b.1.queued_at, &b.0)));
        v
    }

    /// Drop the oldest reports beyond the caps; returns how many.
    fn enforce_caps_locked(&self) -> usize {
        let items = self.items();
        let sizes: Vec<u64> = items.iter().map(|(z, _)| std::fs::metadata(z).map_or(0, |m| m.len())).collect();
        let mut total: u64 = sizes.iter().sum();
        let mut count = items.len();
        let mut dropped = 0;
        for ((zip, _), size) in items.iter().zip(&sizes) {
            if count <= self.limits.max_reports && total <= self.limits.max_bytes {
                break;
            }
            log::info!("diagnostics: queue full, dropping {}", file_name(zip));
            Self::remove_item(zip);
            count -= 1;
            total -= size;
            dropped += 1;
        }
        dropped
    }

    /// Zips without a readable sidecar (a crash mid-enqueue, a corrupt file)
    /// are queued as automatic reports; unreadable zips and stray sidecars
    /// are removed.
    fn adopt_orphans(&self, now: u64) {
        for zip in Self::zips_in(&self.pending_dir()) {
            if read_json::<Sidecar>(&sidecar_path(&zip)).is_some() {
                continue;
            }
            if let Err(e) = self.enqueue_locked(&zip, false, now) {
                log::warn!("diagnostics: unreadable report {} removed: {e:#}", file_name(&zip));
                Self::remove_item(&zip);
            }
        }
        if let Ok(rd) = std::fs::read_dir(self.pending_dir()) {
            for p in rd.flatten().map(|e| e.path()) {
                if p.extension().is_some_and(|x| x == "json") && !p.with_extension("zip").exists() {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
    }

    /// Remove every queued report and preview (consent turned off). An upload
    /// in flight stops and a report being built is discarded.
    pub fn clear(&self) {
        let _g = self.guard();
        self.clear_locked();
    }

    fn clear_locked(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        Self::empty_dir(&self.pending_dir());
        Self::empty_dir(&self.preview_dir());
    }

    /// Delete queued automatic reports built under a consent version below
    /// `min` (or with none): they were collected under an older policy and are
    /// not sent after re-consent. Manual reports (confirmed by the user) stay.
    /// Returns how many were deleted.
    pub fn purge_below_consent(&self, min: u32) -> usize {
        let _g = self.guard();
        let mut n = 0;
        for (zip, side) in self.items() {
            if side.manual {
                continue;
            }
            let version = read_manifest(&zip).ok().and_then(|m| m.consent_version);
            if version.is_none_or(|v| v < min) {
                Self::remove_item(&zip);
                n += 1;
            }
        }
        n
    }

    /// Record a consent yes under policy version `min`: first delete reports
    /// built under older versions, then run `store` (which makes the consent
    /// effective). The order matters: once `store` ran, an upload pass may
    /// send whatever is queued.
    pub fn accept_consent<R>(&self, min: u32, store: impl FnOnce() -> R) -> R {
        let n = self.purge_below_consent(min);
        if n > 0 {
            log::info!("diagnostics: {n} queued report(s) from an older consent version deleted");
        }
        store()
    }

    /// When a report was last sent (unix s).
    pub fn last_sent(&self) -> Option<u64> {
        self.load_state().last_sent
    }

    /// No request before this (unix s; 0 = none): unreachable server or `429`.
    #[cfg(test)]
    pub fn not_before(&self) -> u64 {
        self.load_state().not_before
    }

    /// When the next pending server delete is due (`None` = none pending).
    #[cfg(test)]
    pub fn next_delete_try(&self) -> Option<u64> {
        self.load_deletes().iter().map(|d| d.next_try).min()
    }

    // ── Manual previews ─────────────────────────────────────────────────────

    /// Keep only the newest previews (before building another).
    pub fn prune_previews(&self, keep: usize) {
        let mut zips = Self::zips_in(&self.preview_dir());
        zips.sort();
        let n = zips.len().saturating_sub(keep);
        for z in zips.into_iter().take(n) {
            let _ = std::fs::remove_file(z);
        }
    }

    /// Move a confirmed preview into the queue as a manual report.
    /// Only a `.zip` directly inside `reports/preview/` is accepted.
    pub fn promote_preview(&self, path: &Path, now: u64) -> anyhow::Result<PathBuf> {
        let preview = std::fs::canonicalize(self.preview_dir()).context("no report preview")?;
        let file = std::fs::canonicalize(path).context("the report preview no longer exists")?;
        if file.parent() != Some(preview.as_path()) || !file.extension().is_some_and(|x| x.eq_ignore_ascii_case("zip")) {
            anyhow::bail!("not a report preview");
        }
        std::fs::create_dir_all(self.pending_dir())?;
        let dest = self.pending_dir().join(file.file_name().context("preview name")?);
        std::fs::rename(&file, &dest).context("queue the report")?;
        if let Err(e) = self.enqueue(&dest, true, now) {
            Self::remove_item(&dest);
            return Err(e);
        }
        Ok(dest)
    }

    // ── Upload pass ─────────────────────────────────────────────────────────

    /// Send what is due. Blocking (network): call from the uploader thread.
    pub fn process(&self, t: &dyn Transport, cfg: &UploadConfig, now: u64) -> PassSummary {
        let mut sum = PassSummary::default();
        if !upload_enabled(&cfg.endpoint) {
            return sum;
        }
        let gen = self.generation();
        let state = self.load_state();
        if state.not_before > now {
            return sum;
        }
        self.retry_deletes(t, &cfg.endpoint, now);
        {
            let _g = self.guard();
            self.adopt_orphans(now);
            sum.dropped += self.enforce_caps_locked();
        }
        let id = match identity::load(&self.root) {
            Some(id) => id,
            // Consent is on but creating the identity failed back then: try again.
            None if cfg.consent => match identity::load_or_create(&self.root) {
                Ok(id) => id,
                Err(e) => {
                    log::warn!("diagnostics: identity not created: {e:#}");
                    return sum;
                }
            },
            None => return sum,
        };
        if state.auth_blocked_install.as_deref() == Some(id.install_id.as_str()) {
            return sum;
        }
        let client = ApiClient::new(t, &cfg.endpoint, &id);
        let cancelled = || self.generation() != gen;
        let due: Vec<(PathBuf, Sidecar)> =
            self.items().into_iter().filter(|(_, s)| (cfg.consent || s.manual) && s.next_try <= now).collect();

        // Within the de-dup window: one seen-again per key, counting reports.
        let mut seen: BTreeMap<(String, String), Vec<PathBuf>> = BTreeMap::new();
        for (zip, side) in due {
            if cancelled() {
                return sum;
            }
            let key = ledger_key(&side);
            if !side.manual && side.live_report(now).is_none() && self.recently_sent(&key, now) {
                seen.entry((side.fingerprint.clone(), side.app_version.clone())).or_default().push(zip);
                continue;
            }
            let loaded = read_manifest(&zip).and_then(|m| Ok((m, std::fs::read(&zip)?)));
            let (mut manifest, bytes) = match loaded {
                Ok(v) => v,
                Err(e) => {
                    log::warn!("diagnostics: unreadable report {} dropped: {e:#}", file_name(&zip));
                    Self::remove_item(&zip);
                    sum.dropped += 1;
                    continue;
                }
            };
            // The zip carries no install id; the request names the current one.
            manifest.install_id = id.install_id.clone();
            match self.send_item(&client, &zip, &side, manifest, bytes, &cancelled, now) {
                Ok(report_id) => {
                    let _g = self.guard();
                    if cancelled() {
                        return sum;
                    }
                    log::info!("diagnostics: report {} sent as {report_id}", file_name(&zip));
                    Self::remove_item(&zip);
                    self.record_sent(&key, now);
                    self.update_state(|s| {
                        s.last_sent = Some(now);
                        s.offline_attempts = 0;
                    });
                    sum.sent += 1;
                }
                Err(e) => {
                    if let Flow::Stop = self.on_failure(&e, &[zip], &id, gen, now, &mut sum) {
                        return sum;
                    }
                }
            }
        }
        for ((fingerprint, app_version), zips) in seen {
            if cancelled() {
                return sum;
            }
            match client.seen_again(&fingerprint, &app_version, zips.len() as u32) {
                Ok(()) => {
                    let _g = self.guard();
                    if cancelled() {
                        return sum;
                    }
                    zips.iter().for_each(|z| Self::remove_item(z));
                    self.update_state(|s| {
                        s.last_sent = Some(now);
                        s.offline_attempts = 0;
                    });
                    sum.seen_again += 1;
                }
                Err(e) => {
                    if let Flow::Stop = self.on_failure(&e, &zips, &id, gen, now, &mut sum) {
                        return sum;
                    }
                }
            }
        }
        sum
    }

    /// Completes the item's uploaded report if it has a live one; when the
    /// server no longer knows it (`400`/`404`), or there is none, a full upload
    /// (whose report id is kept in the sidecar once the bundle is in the bucket).
    #[allow(clippy::too_many_arguments)]
    fn send_item(
        &self,
        client: &ApiClient<'_>,
        zip: &Path,
        side: &Sidecar,
        manifest: ReportManifest,
        bytes: Vec<u8>,
        cancelled: &dyn Fn() -> bool,
        now: u64,
    ) -> Result<String, ClientError> {
        if let Some(report_id) = side.live_report(now) {
            if cancelled() {
                return Err(ClientError::Cancelled);
            }
            match client.complete(report_id) {
                Ok(()) => return Ok(report_id.to_string()),
                Err(ClientError::Api { status: 400 | 404, .. }) => {
                    log::info!("diagnostics: {} is unknown to the server, uploading again", file_name(zip));
                    self.remember_report(zip, None, 0, cancelled);
                }
                Err(e) => return Err(e),
            }
        }
        let mut uploaded = |c: &cliplite_diag::CreateReportResponse| {
            self.remember_report(zip, Some(c.report_id.clone()), now + u64::from(c.expires_in_s), cancelled);
        };
        client.upload(&manifest, bytes, cancelled, &mut uploaded)
    }

    /// Stores (or clears) the item's uploaded report id; never recreates a
    /// sidecar that is gone, nor writes after the queue was cleared.
    fn remember_report(&self, zip: &Path, report_id: Option<String>, expires: u64, cancelled: &dyn Fn() -> bool) {
        let _g = self.guard();
        if cancelled() {
            return;
        }
        let Some(mut s) = read_json::<Sidecar>(&sidecar_path(zip)) else { return };
        s.report_id = report_id;
        s.report_expires = expires;
        write_json(&sidecar_path(zip), &s);
    }

    fn on_failure(&self, e: &ClientError, zips: &[PathBuf], id: &Identity, gen: u64, now: u64, sum: &mut PassSummary) -> Flow {
        let _g = self.guard();
        if self.generation() != gen {
            return Flow::Stop;
        }
        let names: Vec<String> = zips.iter().map(|z| file_name(z)).collect();
        match e.disposition() {
            Disposition::Cancelled => Flow::Stop,
            Disposition::Unreachable => {
                // The whole queue waits; reports keep their attempt counts.
                let mut st = self.load_state();
                st.offline_attempts = st.offline_attempts.saturating_add(1);
                st.not_before = now + backoff_s(st.offline_attempts);
                log::info!("diagnostics: server unreachable, next try in {} s: {e}", st.not_before - now);
                self.save_state(&st);
                sum.retry += 1;
                Flow::Stop
            }
            Disposition::Retry => {
                for z in zips {
                    let Some(mut s) = read_json::<Sidecar>(&sidecar_path(z)) else { continue };
                    s.attempts = s.attempts.saturating_add(1);
                    if s.attempts >= MAX_ATTEMPTS {
                        log::warn!("diagnostics: {} failed {} times, dropped: {e}", file_name(z), s.attempts);
                        Self::remove_item(z);
                        sum.dropped += 1;
                    } else {
                        s.next_try = now + backoff_s(s.attempts);
                        log::info!("diagnostics: {} failed (attempt {}), will retry: {e}", file_name(z), s.attempts);
                        write_json(&sidecar_path(z), &s);
                        sum.retry += 1;
                    }
                }
                Flow::Continue
            }
            Disposition::Drop => {
                log::warn!("diagnostics: report rejected, dropped ({}): {e}", names.join(", "));
                zips.iter().for_each(|z| Self::remove_item(z));
                sum.dropped += zips.len();
                Flow::Continue
            }
            Disposition::AuthRejected => {
                log::warn!("diagnostics: the server refused this install's secret; uploads paused until it changes: {e}");
                self.update_state(|s| s.auth_blocked_install = Some(id.install_id.clone()));
                Flow::Stop
            }
            Disposition::InstallGone => {
                log::warn!("diagnostics: this install was deleted on the server; new identity, queue dropped: {e}");
                self.clear_locked();
                let _ = std::fs::remove_file(self.ledger_path());
                if let Err(e) = identity::rotate(&self.root) {
                    log::warn!("diagnostics: identity not rotated: {e:#}");
                }
                self.update_state(|s| s.auth_blocked_install = None);
                Flow::Stop
            }
            Disposition::RateLimited(secs) => {
                log::info!("diagnostics: rate limited, waiting {secs} s");
                self.update_state(|s| s.not_before = now + secs as u64);
                // Bounded: a report that keeps hitting 429 is dropped eventually.
                for z in zips {
                    let Some(mut s) = read_json::<Sidecar>(&sidecar_path(z)) else { continue };
                    s.rate_limited = s.rate_limited.saturating_add(1);
                    if s.rate_limited >= MAX_RATE_LIMITED {
                        log::warn!("diagnostics: {} rate limited {} times, dropped", file_name(z), s.rate_limited);
                        Self::remove_item(z);
                        sum.dropped += 1;
                    } else {
                        write_json(&sidecar_path(z), &s);
                    }
                }
                Flow::Stop
            }
        }
    }

    /// Retry due server deletes; each failure backs off that delete (1 min doubling to 1 h).
    fn retry_deletes(&self, t: &dyn Transport, endpoint: &str, now: u64) {
        let due: Vec<PendingDelete> = self.load_deletes().into_iter().filter(|d| d.next_try <= now).collect();
        for d in due {
            let result = delete_outcome(ApiClient::new(t, endpoint, &d.identity).delete_install());
            self.record_delete_result(&d.identity, result, now);
        }
    }

    fn record_delete_result(&self, old: &Identity, result: Result<(), Option<u64>>, now: u64) {
        let _g = self.guard();
        match result {
            Ok(()) => {
                self.update_delete(&old.install_id, |d, i| {
                    d.remove(i);
                });
                log::info!("diagnostics: server data deleted");
            }
            Err(wait) => self.update_delete(&old.install_id, |d, i| {
                d[i].attempts = d[i].attempts.saturating_add(1);
                d[i].next_try = now + wait.unwrap_or_else(|| backoff_s(d[i].attempts));
            }),
        }
    }

    /// "Delete my data": remember the old identity for deletion, clear the
    /// queue, previews, ledger and send state, rotate the identity, then delete
    /// on the server with the old secret (retried on later passes when that
    /// fails). Blocking (network).
    pub fn delete_my_data(&self, t: &dyn Transport, endpoint: &str, now: u64) -> DeleteOutcome {
        let old = {
            let _g = self.guard();
            self.clear_locked();
            let _ = std::fs::remove_file(self.ledger_path());
            let old = identity::load(&self.root);
            if let Some(old) = &old {
                // Persisted before rotating, so a crash in between still deletes later.
                let mut d = self.load_deletes();
                d.push(PendingDelete { identity: old.clone(), attempts: 0, next_try: 0 });
                self.save_deletes(&d);
                if let Err(e) = identity::rotate(&self.root) {
                    log::warn!("diagnostics: identity not rotated: {e:#}");
                }
            }
            self.save_state(&UploadState::default());
            old
        };
        let Some(old) = old else { return DeleteOutcome::NothingToDelete };
        if !upload_enabled(endpoint) {
            return DeleteOutcome::Queued;
        }
        let result = delete_outcome(ApiClient::new(t, endpoint, &old).delete_install());
        let done = result.is_ok();
        self.record_delete_result(&old, result, now);
        if done {
            DeleteOutcome::Deleted
        } else {
            DeleteOutcome::Queued
        }
    }
}

/// A delete result: done (including "nothing there": 404, 410, or 401 for a
/// secret the server never registered), or retry later (`Some(s)` after a `429`,
/// `None` = normal backoff).
fn delete_outcome(r: Result<(), ClientError>) -> Result<(), Option<u64>> {
    match r {
        Ok(()) => Ok(()),
        Err(e) => match e.disposition() {
            Disposition::Drop | Disposition::InstallGone | Disposition::AuthRejected => {
                log::info!("diagnostics: nothing to delete on the server: {e}");
                Ok(())
            }
            Disposition::RateLimited(s) => Err(Some(s as u64)),
            Disposition::Unreachable | Disposition::Retry | Disposition::Cancelled => {
                log::info!("diagnostics: delete failed, will retry: {e}");
                Err(None)
            }
        },
    }
}

fn ledger_key(s: &Sidecar) -> String {
    format!("{}|{}", s.fingerprint, s.app_version)
}

fn sidecar_path(zip: &Path) -> PathBuf {
    zip.with_extension("json")
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// `manifest.json` from a report zip.
pub fn read_manifest(zip: &Path) -> anyhow::Result<ReportManifest> {
    let f = std::fs::File::open(zip).with_context(|| format!("open {}", file_name(zip)))?;
    let mut z = zip::ZipArchive::new(f).context("read zip")?;
    let mut entry = z.by_name("manifest.json").context("no manifest.json")?;
    let mut text = String::new();
    entry.read_to_string(&mut text).context("read manifest.json")?;
    serde_json::from_str(&text).context("parse manifest.json")
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Write via a temp file and rename (never a half-written file).
fn try_write_json<T: Serialize>(path: &Path, v: &T) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(v)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// [`try_write_json`], failures logged (diagnostics never fail the app).
fn write_json<T: Serialize>(path: &Path, v: &T) {
    if let Err(e) = try_write_json(path, v) {
        log::warn!("diagnostics: cannot write {}: {e:#}", path.display());
    }
}

#[cfg(test)]
#[path = "queue_tests.rs"]
mod tests;
