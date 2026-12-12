//! Evidence for the triage agent: the newest eligible reports of one group, as a redacted
//! manifest plus the tail of the bundle's logs. Nothing here carries an install id or a
//! report id, and every string goes through the leak scanner once more on the way out.

use cliplite_diag::leak::{redact_leaks, redact_leaks_json};
use serde_json::{json, Value};

use crate::bundle::BundleError;
use crate::logs::read_viewable;

/// Reports returned per issue (the newest ones).
pub const MAX_REPORTS: usize = 5;
/// Log lines returned per report.
pub const LOG_TAIL_LINES: usize = 200;
/// Longest log line returned (characters); longer ones are cut.
pub const MAX_LOG_LINE_CHARS: usize = 2000;

/// Manifest keys that identify an install or a report; never sent to the agent.
const ID_KEYS: [&str; 2] = ["install_id", "report_local_id"];

/// What the database holds for one eligible report.
#[derive(Debug, Clone)]
pub struct EvidenceRow {
    pub app_version: String,
    pub trigger: String,
    pub manifest: Value,
}

/// The last [`LOG_TAIL_LINES`] non-empty lines of the bundle's `logs/*.log` files (archive
/// order, files concatenated), each cut to [`MAX_LOG_LINE_CHARS`].
pub fn log_tail(bundle: &[u8]) -> Result<Vec<String>, BundleError> {
    let listing = read_viewable(bundle, Some(""))?;
    let mut lines: Vec<String> = Vec::new();
    for name in listing.files.iter().filter(|n| n.starts_with("logs/")) {
        let Some((_, text)) = read_viewable(bundle, Some(name))?.chosen else { continue };
        lines.extend(
            text.lines().filter(|l| !l.trim().is_empty()).map(|l| l.chars().take(MAX_LOG_LINE_CHARS).collect()),
        );
        if lines.len() > LOG_TAIL_LINES {
            lines.drain(..lines.len() - LOG_TAIL_LINES);
        }
    }
    Ok(lines)
}

/// The `reports` array of an evidence response. `log_tails[i]` belongs to `rows[i]` (a
/// missing one counts as empty). Manifests are re-scanned with `redact_leaks_json`, log lines
/// with `redact_leaks`, and the id keys are dropped.
pub fn build_evidence(rows: Vec<EvidenceRow>, log_tails: Vec<Vec<String>>) -> Value {
    let mut tails = log_tails.into_iter();
    let reports: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let mut manifest = row.manifest;
            if let Some(o) = manifest.as_object_mut() {
                for k in ID_KEYS {
                    o.remove(k);
                }
            }
            redact_leaks_json(&mut manifest);
            let log_tail: Vec<String> = tails.next().unwrap_or_default().iter().map(|l| redact_leaks(l).0).collect();
            json!({
                "app_version": redact_leaks(&row.app_version).0,
                "trigger": row.trigger,
                "manifest": manifest,
                "log_tail": log_tail,
            })
        })
        .collect();
    Value::Array(reports)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip(entries: &[(&str, String)]) -> Vec<u8> {
        let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default();
        for (n, d) in entries {
            z.start_file(*n, o).unwrap();
            z.write_all(d.as_bytes()).unwrap();
        }
        z.finish().unwrap().into_inner()
    }

    #[test]
    fn tail_spans_files_and_keeps_the_last_200() {
        let a: String = (1..=150).map(|n| format!("a{n}\n")).collect();
        let b: String = (1..=100).map(|n| format!("b{n}\n\n")).collect();
        let bundle = zip(&[("manifest.json", "{}".into()), ("logs/a.log", a), ("logs/b.log", b)]);
        let t = log_tail(&bundle).unwrap();
        assert_eq!(t.len(), 200);
        assert_eq!((t[0].as_str(), t[199].as_str()), ("a51", "b100"));
    }

    #[test]
    fn tail_of_a_bundle_without_logs_is_empty() {
        assert!(log_tail(&zip(&[("manifest.json", "{}".into())])).unwrap().is_empty());
        assert!(log_tail(b"not a zip").is_err());
    }
}
