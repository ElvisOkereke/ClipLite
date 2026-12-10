//! Crash records: a panic hook that writes
//! `app_dir()/crash/recorder-<unix>.json` (`{ when, message, location, backtrace }`)
//! for the desktop app to pick up, runs the previous hook (stderr message),
//! then ends the process with exit code 101 — a panic on **any** thread, so a
//! dead supervisor or pump never leaves a recorder that looks alive; the
//! desktop app sees the unexpected exit.
//!
//! - The crash JSON is written synchronously before exiting, so it is never lost.
//! - `process::exit` runs no destructors: the last few buffered tracing lines
//!   (non-blocking log writer) may be dropped.
//! - The engine's FFmpeg child is not killed; it outlives the recorder until
//!   its next write to the closed stdout pipe fails, then exits.
use std::path::{Path, PathBuf};

/// The crash record for one panic.
pub fn record(when: u64, message: &str, location: &str, backtrace: &str) -> serde_json::Value {
    serde_json::json!({ "when": when, "message": message, "location": location, "backtrace": backtrace })
}

/// Write `record` as `dir/recorder-<when>.json` (with a `-<n>` suffix if
/// that name is taken), creating `dir`.
pub fn write_record(dir: &Path, when: u64, record: &serde_json::Value) -> std::io::Result<PathBuf> {
    use std::io::Write;
    std::fs::create_dir_all(dir)?;
    let bytes = serde_json::to_vec_pretty(record).map_err(std::io::Error::other)?;
    for n in 0u32..100 {
        let name = if n == 0 { format!("recorder-{when}.json") } else { format!("recorder-{when}-{n}.json") };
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

/// Install the panic hook (call once, at startup).
pub fn install() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let when = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let payload = info.payload();
        let message = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("<non-string panic payload>");
        let location = info.location().map(|l| l.to_string()).unwrap_or_default();
        let backtrace = std::backtrace::Backtrace::force_capture().to_string();
        let dir = cliplite_core::paths::app_dir().join("crash");
        match write_record(&dir, when, &record(when, message, &location, &backtrace)) {
            Ok(path) => tracing::error!(path = %path.display(), %message, %location, "panic; crash record written"),
            Err(e) => tracing::error!(error = %e, %message, %location, "panic; crash record not written"),
        }
        previous(info);
        std::process::exit(101);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crash_record_is_written_with_all_fields() {
        let dir = std::env::temp_dir().join(format!("cliplite crash test {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let r = record(1_700_000_000, "boom", "src/engine.rs:10:5", "0: main");
        let a = write_record(&dir, 1_700_000_000, &r).unwrap();
        let b = write_record(&dir, 1_700_000_000, &r).unwrap();
        assert_eq!(a.file_name().unwrap(), "recorder-1700000000.json");
        assert_ne!(a, b, "a second panic in the same second keeps the first record");
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&a).unwrap()).unwrap();
        assert_eq!(v, serde_json::json!({
            "when": 1_700_000_000u64, "message": "boom", "location": "src/engine.rs:10:5", "backtrace": "0: main"
        }));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
