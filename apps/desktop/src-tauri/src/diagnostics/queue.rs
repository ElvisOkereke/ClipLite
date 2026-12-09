//! The offline upload queue: report zips in `app_dir()/reports/pending/`,
//! each with a JSON sidecar `{fingerprint, app_version, attempts, next_try, ...}`.
//!
//! - **Caps:** at most 20 reports or 50 MB; the oldest are dropped first.
//! - **Backoff:** a failed attempt waits 1 min, doubling up to 1 h. While the
//!   server is unreachable the whole pass waits (one request per attempt).
//! - **De-dup:** `reports/sent.json` maps `fingerprint|app_version` to the last
//!   full send. Within 24 h an automatic report becomes a `seen-again` ping
//!   (one per key and pass, with the count). Manual reports are always sent.
//! - **Consent:** automatic reports are sent only with consent; a manual report
//!   the user confirmed is sent regardless. An empty endpoint sends nothing.
//! - **Errors** (see `cliplite_diag::api`): 400/404/413 drop the report, 401
//!   stops uploading until the identity rotates, 410 rotates the identity and
//!   drops the queue, 429 waits `retry_after_s`.
//! - **Delete my data:** clears the queue and ledger, rotates the identity and
//!   deletes on the server with the old secret, or remembers the delete and
//!   retries it on later passes (consent is not needed for that).
//!
//! Network calls never run under the queue lock; a [`Queue::clear`] or delete
//! during a pass bumps a generation counter, so a pass in flight stops and
//! never writes back.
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
/// Manual-report previews kept in `reports/preview/`.
pub const MAX_PREVIEWS: usize = 3;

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
    pub attempts: u32,
    /// Unix s; 0 = now.
    pub next_try: u64,
    /// Confirmed by the user ("Send a report now"): sent without consent and never de-duplicated.
    #[serde(default)]
    pub manual: bool,
    /// Unix s when queued (oldest first).
    #[serde(default)]
    pub queued_at: u64,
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct UploadState {
    #[serde(default)]
    last_sent: Option<u64>,
    /// No request before this (unix s): backoff or `429`.
    #[serde(default)]
    not_before: u64,
    /// The install id the server refused with `401`.
    #[serde(default)]
    auth_blocked_install: Option<String>,
    /// Identities whose server data still has to be deleted.
    #[serde(default)]
    pending_deletes: Vec<Identity>,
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
    /// `root` is `app_dir()` (identity file, `reports/`).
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

    fn guard(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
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

    // ── Queue ────────────────────────────────────────────────────────────────

    /// Queue a report zip that is already in `pending/` (written by `report::build`).
    pub fn enqueue(&self, zip: &Path, manual: bool, now: u64) -> anyhow::Result<()> {
        let _g = self.guard();
        self.enqueue_locked(zip, manual, now)?;
        self.enforce_caps_locked();
        Ok(())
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
        };
        std::fs::write(sidecar_path(zip), serde_json::to_vec_pretty(&side)?).context("write report sidecar")?;
        Ok(())
    }

    /// Queued reports, oldest first.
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

    /// Zips without a sidecar (e.g. a crash mid-enqueue) are queued as
    /// automatic reports; unreadable ones and stray sidecars are removed.
    fn adopt_orphans(&self, now: u64) {
        for zip in Self::zips_in(&self.pending_dir()) {
            if sidecar_path(&zip).exists() {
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

    /// Remove every queued report (consent turned off). A pass in flight stops.
    pub fn clear(&self) {
        let _g = self.guard();
        self.clear_locked();
    }

    fn clear_locked(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Ok(rd) = std::fs::read_dir(self.pending_dir()) {
            for p in rd.flatten().map(|e| e.path()) {
                let _ = std::fs::remove_file(p);
            }
        }
    }

    /// When a report was last sent (unix s).
    pub fn last_sent(&self) -> Option<u64> {
        self.load_state().last_sent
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
        if let Flow::Stop = self.retry_deletes(t, &cfg.endpoint, &state.pending_deletes, now) {
            return sum;
        }
        {
            let _g = self.guard();
            self.adopt_orphans(now);
            sum.dropped += self.enforce_caps_locked();
        }
        let Some(id) = identity::load(&self.root) else { return sum };
        if state.auth_blocked_install.as_deref() == Some(id.install_id.as_str()) {
            return sum;
        }
        let client = ApiClient::new(t, &cfg.endpoint, &id);
        let due: Vec<(PathBuf, Sidecar)> =
            self.items().into_iter().filter(|(_, s)| (cfg.consent || s.manual) && s.next_try <= now).collect();

        // Within the de-dup window: one seen-again per key, counting reports.
        let mut seen: BTreeMap<(String, String), Vec<PathBuf>> = BTreeMap::new();
        for (zip, side) in due {
            if self.generation() != gen {
                return sum;
            }
            let key = ledger_key(&side);
            if !side.manual && self.recently_sent(&key, now) {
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
            manifest.install_id = id.install_id.clone();
            match client.upload(&manifest, bytes) {
                Ok(report_id) => {
                    let _g = self.guard();
                    if self.generation() != gen {
                        return sum;
                    }
                    log::info!("diagnostics: report {} sent as {report_id}", file_name(&zip));
                    Self::remove_item(&zip);
                    self.record_sent(&key, now);
                    self.update_state(|s| s.last_sent = Some(now));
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
            if self.generation() != gen {
                return sum;
            }
            match client.seen_again(&fingerprint, &app_version, zips.len() as u32) {
                Ok(()) => {
                    let _g = self.guard();
                    if self.generation() != gen {
                        return sum;
                    }
                    zips.iter().for_each(|z| Self::remove_item(z));
                    self.update_state(|s| s.last_sent = Some(now));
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

    fn on_failure(&self, e: &ClientError, zips: &[PathBuf], id: &Identity, gen: u64, now: u64, sum: &mut PassSummary) -> Flow {
        let _g = self.guard();
        if self.generation() != gen {
            return Flow::Stop;
        }
        let names: Vec<String> = zips.iter().map(|z| file_name(z)).collect();
        match e.disposition() {
            Disposition::Retry => {
                log::info!("diagnostics: upload failed, will retry ({}): {e}", names.join(", "));
                let mut wait_until = now + BACKOFF_MIN_S;
                for z in zips {
                    if let Some(mut s) = read_json::<Sidecar>(&sidecar_path(z)) {
                        s.attempts = s.attempts.saturating_add(1);
                        s.next_try = now + backoff_s(s.attempts);
                        wait_until = wait_until.max(s.next_try);
                        write_json(&sidecar_path(z), &s);
                    }
                }
                // The server is unreachable: the whole queue waits.
                self.update_state(|s| s.not_before = wait_until);
                sum.retry += 1;
                Flow::Stop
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
                Flow::Stop
            }
        }
    }

    /// Delete server data for identities whose delete did not get through.
    fn retry_deletes(&self, t: &dyn Transport, endpoint: &str, pending: &[Identity], now: u64) -> Flow {
        for old in pending {
            match delete_outcome(ApiClient::new(t, endpoint, old).delete_install()) {
                Ok(()) => {
                    let _g = self.guard();
                    self.update_state(|s| s.pending_deletes.retain(|i| i != old));
                    log::info!("diagnostics: queued delete done");
                }
                Err(wait) => {
                    let _g = self.guard();
                    self.update_state(|s| s.not_before = now + wait);
                    return Flow::Stop;
                }
            }
        }
        Flow::Continue
    }

    /// "Delete my data": clear the queue, ledger and send state, rotate the
    /// identity, then delete on the server with the old secret (queued for
    /// later passes when that fails). Blocking (network).
    pub fn delete_my_data(&self, t: &dyn Transport, endpoint: &str) -> DeleteOutcome {
        let old = {
            let _g = self.guard();
            self.clear_locked();
            let _ = std::fs::remove_file(self.ledger_path());
            let old = identity::load(&self.root);
            let mut state = self.load_state();
            state.last_sent = None;
            state.not_before = 0;
            state.auth_blocked_install = None;
            if let Some(old) = &old {
                if let Err(e) = identity::rotate(&self.root) {
                    log::warn!("diagnostics: identity not rotated: {e:#}");
                }
                // Remembered before the request, so a crash mid-way still deletes later.
                state.pending_deletes.push(old.clone());
            }
            self.save_state(&state);
            old
        };
        let Some(old) = old else { return DeleteOutcome::NothingToDelete };
        if !upload_enabled(endpoint) {
            return DeleteOutcome::Queued;
        }
        let result = delete_outcome(ApiClient::new(t, endpoint, &old).delete_install());
        let _g = self.guard();
        match result {
            Ok(()) => {
                self.update_state(|s| s.pending_deletes.retain(|i| *i != old));
                DeleteOutcome::Deleted
            }
            Err(_) => DeleteOutcome::Queued,
        }
    }
}

/// A delete result: done (including "nothing there": 404, 410, or 401 for a
/// secret the server never registered), or the seconds to wait before retrying.
fn delete_outcome(r: Result<(), ClientError>) -> Result<(), u64> {
    match r {
        Ok(()) => Ok(()),
        Err(e) => match e.disposition() {
            Disposition::Drop | Disposition::InstallGone | Disposition::AuthRejected => {
                log::info!("diagnostics: nothing to delete on the server: {e}");
                Ok(())
            }
            Disposition::Retry => {
                log::info!("diagnostics: delete failed, will retry: {e}");
                Err(BACKOFF_MIN_S)
            }
            Disposition::RateLimited(s) => Err(s as u64),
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

/// Write via a temp file and rename; failures are logged (diagnostics never fail the app).
fn write_json<T: Serialize>(path: &Path, v: &T) {
    let write = || -> anyhow::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(v)?)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    };
    if let Err(e) = write() {
        log::warn!("diagnostics: cannot write {}: {e:#}", path.display());
    }
}

#[cfg(test)]
#[path = "queue_tests.rs"]
mod tests;
