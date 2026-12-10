//! Crash detection in the desktop app:
//!
//! - A panic hook writes `app_dir()/crash/app-<unix>.json`
//!   (`{ when, message, location, thread, backtrace }`), then runs the
//!   previous hook (the JSON log line).
//! - `app_dir()/running.lock` is created at start, held open without sharing
//!   for the session, and removed on a clean exit. At the next start, a
//!   marker that exists but can be opened exclusively was left by a process
//!   that died (killed, crashed, power loss); one that cannot be opened is
//!   held by a running instance.
//! - Crash records (`recorder-*.json` from the recorder, `app-*.json` from
//!   the hook) are attached to one Crash report and then moved to
//!   `crash/reported/`, so each is sent once.
use std::path::{Path, PathBuf};

pub const MARKER: &str = "running.lock";
/// Reported records kept for the user to look at.
const KEEP_REPORTED: usize = 20;

pub fn crash_dir(app_dir: &Path) -> PathBuf {
    app_dir.join("crash")
}

/// How a session started, from the marker file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionStart {
    /// No marker: the previous session exited cleanly (or there was none).
    Clean,
    /// A marker nobody holds: its owner died without a clean exit.
    Unclean,
    /// The marker is held by a running instance; this one does not own it.
    OtherInstance,
}

/// `existed`: the marker was there before we opened it; `locked`: we opened
/// it exclusively (nobody else holds it).
pub fn decide(existed: bool, locked: bool) -> SessionStart {
    match (locked, existed) {
        (false, _) => SessionStart::OtherInstance,
        (true, true) => SessionStart::Unclean,
        (true, false) => SessionStart::Clean,
    }
}

/// The marker, held open without sharing for the whole session: the OS
/// releases it when the process dies, however it dies.
pub struct SessionLock {
    file: Option<std::fs::File>,
    path: PathBuf,
}

impl SessionLock {
    /// Clean exit: close and delete the marker.
    pub fn release(mut self) {
        drop(self.file.take());
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Open `path` so that no other handle can open it while we hold it.
fn open_exclusive(path: &Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.share_mode(0);
    }
    o.open(path)
}

/// Start a session: take the marker. Returns how the previous session ended
/// and, unless another instance holds it, the lock to keep until a clean exit.
pub fn begin_session(app_dir: &Path) -> (SessionStart, Option<SessionLock>) {
    use std::io::{Seek, Write};
    let path = app_dir.join(MARKER);
    let _ = std::fs::create_dir_all(app_dir);
    let existed = path.exists();
    let mut file = match open_exclusive(&path) {
        Ok(f) => f,
        Err(e) => {
            // Sharing violation: a running instance holds it. Other errors:
            // unknown, never reported as a crash.
            if e.raw_os_error() != Some(32) {
                log::warn!("diagnostics: cannot open {}: {e}", path.display());
            }
            return (decide(existed, false), None);
        }
    };
    let body = serde_json::json!({ "pid": std::process::id(), "started": unix_now() }).to_string();
    let _ = file.set_len(0).and_then(|_| file.rewind()).and_then(|_| file.write_all(body.as_bytes()));
    (decide(existed, true), Some(SessionLock { file: Some(file), path }))
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Write `record` as `dir/<prefix>-<when>.json` (`-<n>` added if taken).
pub fn write_record(dir: &Path, prefix: &str, when: u64, record: &serde_json::Value) -> std::io::Result<PathBuf> {
    use std::io::Write;
    std::fs::create_dir_all(dir)?;
    let bytes = serde_json::to_vec_pretty(record).map_err(std::io::Error::other)?;
    for n in 0u32..100 {
        let name = if n == 0 { format!("{prefix}-{when}.json") } else { format!("{prefix}-{when}-{n}.json") };
        let path = dir.join(name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                f.write_all(&bytes)?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "too many crash records this second"))
}

/// Crash records not yet reported (`crash/*.json`), oldest name first.
pub fn pending_records(app_dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(crash_dir(app_dir))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "json"))
        .collect();
    v.sort();
    v
}

/// Read records as (file name, text).
pub fn read_records(paths: &[PathBuf]) -> Vec<(String, String)> {
    paths
        .iter()
        .filter_map(|p| {
            let text = std::fs::read_to_string(p).ok()?;
            Some((p.file_name()?.to_string_lossy().into_owned(), text))
        })
        .collect()
}

/// The `message` of a crash record, if it has one.
pub fn record_message(text: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    Some(v.get("message")?.as_str()?.to_string())
}

/// Move reported records to `crash/reported/` (keeping the newest few).
pub fn mark_reported(app_dir: &Path, paths: &[PathBuf]) {
    let done = crash_dir(app_dir).join("reported");
    let _ = std::fs::create_dir_all(&done);
    for p in paths {
        if let Some(name) = p.file_name() {
            if std::fs::rename(p, done.join(name)).is_err() {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    let mut old: Vec<PathBuf> = std::fs::read_dir(&done).into_iter().flatten().flatten().map(|e| e.path()).collect();
    old.sort();
    if old.len() > KEEP_REPORTED {
        for p in &old[..old.len() - KEEP_REPORTED] {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Install the app's panic hook (after logging is initialised, so the
/// logging hook still runs as the previous hook).
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let when = unix_now();
        let payload = info.payload();
        let message = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("<non-string panic payload>");
        let location = info.location().map(|l| l.to_string()).unwrap_or_default();
        let thread = std::thread::current().name().unwrap_or("<unnamed>").to_string();
        let backtrace = std::backtrace::Backtrace::force_capture().to_string();
        let record = serde_json::json!({
            "when": when, "message": message, "location": location, "thread": thread, "backtrace": backtrace,
        });
        let dir = crash_dir(&cliplite_core::paths::app_dir());
        if let Err(e) = write_record(&dir, "app", when, &record) {
            eprintln!("cliplite: crash record not written: {e}");
        }
        previous(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("cliplite crash {tag} {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn session_start_decision() {
        assert_eq!(decide(false, true), SessionStart::Clean);
        assert_eq!(decide(true, true), SessionStart::Unclean, "left behind and nobody holds it");
        assert_eq!(decide(true, false), SessionStart::OtherInstance);
        assert_eq!(decide(false, false), SessionStart::OtherInstance);
    }

    #[test]
    fn unclean_marker_detected_next_start() {
        let dir = tmp("marker");
        let (start, lock) = begin_session(&dir);
        assert_eq!(start, SessionStart::Clean, "first start");
        // A second instance while the first runs: not a crash, owns nothing.
        let (second, none) = begin_session(&dir);
        assert_eq!(second, SessionStart::OtherInstance);
        assert!(none.is_none());
        // The process dies: the OS closes the handle, the file stays.
        drop(lock);
        let (start, lock) = begin_session(&dir);
        assert_eq!(start, SessionStart::Unclean);
        lock.unwrap().release();
        assert_eq!(begin_session(&dir).0, SessionStart::Clean, "after a clean exit");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn records_are_reported_once() {
        let dir = tmp("records");
        let r = serde_json::json!({ "when": 1, "message": "boom", "location": "x.rs:1", "backtrace": "" });
        let a = write_record(&crash_dir(&dir), "recorder", 1_700_000_000, &r).unwrap();
        let b = write_record(&crash_dir(&dir), "app", 1_700_000_001, &r).unwrap();
        let pending = pending_records(&dir);
        assert_eq!(pending, vec![b.clone(), a.clone()]);
        let read = read_records(&pending);
        assert_eq!(record_message(&read[0].1).as_deref(), Some("boom"));
        mark_reported(&dir, &pending);
        assert!(pending_records(&dir).is_empty(), "reported records are not picked up again");
        assert!(crash_dir(&dir).join("reported").join(a.file_name().unwrap()).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
