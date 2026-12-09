//! Crash detection in the desktop app:
//!
//! - A panic hook writes `app_dir()/crash/app-<unix>.json`
//!   (`{ when, message, location, thread, backtrace }`), then runs the
//!   previous hook (the JSON log line).
//! - `app_dir()/running.lock` is created at start and removed on a clean
//!   exit; finding it at the next start means the previous session ended
//!   uncleanly (killed, crashed, power loss).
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

/// Start a session: create the marker. True if it was already there (the
/// previous session did not exit cleanly).
pub fn begin_session(app_dir: &Path) -> bool {
    let path = app_dir.join(MARKER);
    let exists = path.exists();
    let unclean = exists && is_unclean(std::fs::read_to_string(&path).ok().as_deref(), pid_alive);
    if exists && !unclean {
        // Another instance is running and owns the marker.
        return false;
    }
    let _ = std::fs::create_dir_all(app_dir);
    let body = serde_json::json!({ "pid": std::process::id(), "started": unix_now() });
    if let Err(e) = std::fs::write(&path, body.to_string()) {
        log::warn!("diagnostics: cannot write {}: {e}", path.display());
    }
    unclean
}

/// A marker left behind means an unclean exit, unless the process that wrote
/// it is still running (a second instance started).
pub fn is_unclean(marker: Option<&str>, alive: impl Fn(u32) -> bool) -> bool {
    let pid = marker
        .and_then(|m| serde_json::from_str::<serde_json::Value>(m).ok())
        .and_then(|v| v.get("pid")?.as_u64())
        .and_then(|p| u32::try_from(p).ok());
    match pid {
        Some(pid) if pid != std::process::id() => !alive(pid),
        _ => true,
    }
}

#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut code = 0u32;
        let alive = GetExitCodeProcess(h, &mut code).is_ok() && code == STILL_ACTIVE.0 as u32;
        let _ = CloseHandle(h);
        alive
    }
}

#[cfg(not(windows))]
fn pid_alive(_pid: u32) -> bool {
    false
}

/// Clean exit: remove the marker if this process wrote it.
pub fn end_session(app_dir: &Path) {
    let path = app_dir.join(MARKER);
    let ours = std::fs::read_to_string(&path)
        .ok()
        .and_then(|m| serde_json::from_str::<serde_json::Value>(&m).ok())
        .and_then(|v| v.get("pid")?.as_u64())
        .is_some_and(|p| p == u64::from(std::process::id()));
    if ours {
        let _ = std::fs::remove_file(path);
    }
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
    fn unclean_marker_detected_next_start() {
        let dir = tmp("marker");
        assert!(!begin_session(&dir), "first start is clean");
        // No end_session: the next start finds the marker.
        assert!(begin_session(&dir));
        end_session(&dir);
        assert!(!begin_session(&dir), "after a clean exit");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn marker_of_a_running_instance_is_not_unclean() {
        let m = r#"{"pid":4242,"started":1}"#;
        assert!(is_unclean(Some(m), |_| false), "writer is gone");
        assert!(!is_unclean(Some(m), |p| p == 4242), "writer still running");
        assert!(is_unclean(Some("garbage"), |_| true));
        assert!(is_unclean(None, |_| true));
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
