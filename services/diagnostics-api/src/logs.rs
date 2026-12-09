//! Server-side log viewer: reads the text entries of a stored bundle with the same limits
//! as ingestion ([`bundle::MAX_ENTRIES`], [`bundle::MAX_UNCOMPRESSED`]) and turns log
//! files into structured lines for the dashboard.
//!
//! Desktop logs are JSON lines (`{"timestamp","level","message",…}`, sometimes with the
//! message under `fields.message`); anything else is shown as plain text with a level
//! picked from its first few words.

use std::io::{Cursor, Read};

use serde::Serialize;

use crate::bundle::{BundleError, MAX_ENTRIES, MAX_UNCOMPRESSED};

/// Most lines one page may return.
pub const MAX_PAGE: usize = 5000;
pub const DEFAULT_PAGE: usize = 2000;
/// Longest message returned per line (characters); longer ones are cut.
pub const MAX_LINE_CHARS: usize = 8 * 1024;

/// Entries the viewer shows: `logs/*.log` and `crash/*.json`.
pub fn is_viewable(name: &str) -> bool {
    (name.starts_with("logs/") && name.ends_with(".log")) || (name.starts_with("crash/") && name.ends_with(".json"))
}

/// Every viewable entry of the zip as `(name, text)`, in archive order. Entries that are
/// not UTF-8 are skipped (the server never stores those).
pub fn read_viewable(bytes: &[u8]) -> Result<Vec<(String, String)>, BundleError> {
    let not_zip = |e: zip::result::ZipError| BundleError::NotAZip(e.to_string());
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(not_zip)?;
    if archive.len() > MAX_ENTRIES {
        return Err(BundleError::TooManyEntries);
    }
    let mut total = 0u64;
    let mut out = Vec::new();
    for i in 0..archive.len() {
        let mut f = archive.by_index(i).map_err(not_zip)?;
        let name = f.name().to_string();
        if !f.is_file() || !is_viewable(&name) {
            continue;
        }
        let mut data = Vec::new();
        (&mut f)
            .take(MAX_UNCOMPRESSED - total + 1)
            .read_to_end(&mut data)
            .map_err(|e| BundleError::NotAZip(e.to_string()))?;
        total += data.len() as u64;
        if total > MAX_UNCOMPRESSED {
            return Err(BundleError::TooLarge);
        }
        if let Ok(text) = String::from_utf8(data) {
            out.push((name, text));
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogLine {
    /// 1-based line number in the file.
    pub n: usize,
    pub ts: Option<String>,
    /// `TRACE`/`DEBUG`/`INFO`/`WARN`/`ERROR`, when known.
    pub level: Option<String>,
    pub msg: String,
    /// Other JSON fields, compact, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<String>,
}

const LEVELS: [&str; 5] = ["TRACE", "DEBUG", "INFO", "WARN", "ERROR"];

fn norm_level(s: &str) -> Option<String> {
    let u = s.trim_matches(|c: char| !c.is_ascii_alphabetic()).to_ascii_uppercase();
    let u = match u.as_str() {
        "WARNING" => "WARN",
        "ERR" => "ERROR",
        other => other,
    };
    LEVELS.contains(&u).then(|| u.to_string())
}

fn cut(s: &str) -> String {
    if s.chars().count() <= MAX_LINE_CHARS {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(MAX_LINE_CHARS).collect();
        t.push('…');
        t
    }
}

/// One line of a log file.
pub fn parse_line(n: usize, raw: &str) -> LogLine {
    if let Ok(serde_json::Value::Object(mut o)) = serde_json::from_str::<serde_json::Value>(raw) {
        let take_str = |o: &mut serde_json::Map<String, serde_json::Value>, k: &str| match o.remove(k) {
            Some(serde_json::Value::String(s)) => Some(s),
            Some(other) => Some(other.to_string()),
            None => None,
        };
        let ts = take_str(&mut o, "timestamp").or_else(|| take_str(&mut o, "ts"));
        let level = take_str(&mut o, "level").and_then(|l| norm_level(&l));
        let mut msg = take_str(&mut o, "message").or_else(|| take_str(&mut o, "msg"));
        if msg.is_none() {
            if let Some(serde_json::Value::Object(f)) = o.get_mut("fields") {
                msg = match f.remove("message") {
                    Some(serde_json::Value::String(s)) => Some(s),
                    Some(v) => Some(v.to_string()),
                    None => None,
                };
                if f.is_empty() {
                    o.remove("fields");
                }
            }
        }
        let extra = (!o.is_empty()).then(|| cut(&serde_json::Value::Object(o).to_string()));
        return LogLine { n, ts, level, msg: cut(&msg.unwrap_or_default()), extra };
    }
    let level = raw.split_whitespace().take(4).find_map(norm_level);
    LogLine { n, ts: None, level, msg: cut(raw), extra: None }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogPage {
    pub file: String,
    /// Lines in the whole file.
    pub total: usize,
    pub offset: usize,
    pub lines: Vec<LogLine>,
}

/// Lines `offset..offset+limit` of `text` (`limit` clamped to `1..=MAX_PAGE`). A trailing
/// empty line is not counted.
pub fn page(file: &str, text: &str, offset: usize, limit: usize) -> LogPage {
    let limit = limit.clamp(1, MAX_PAGE);
    let all: Vec<&str> = text.lines().collect();
    let lines = all.iter().enumerate().skip(offset).take(limit).map(|(i, l)| parse_line(i + 1, l)).collect();
    LogPage { file: file.to_string(), total: all.len(), offset, lines }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in entries {
            z.start_file(*name, opts).unwrap();
            z.write_all(data).unwrap();
        }
        z.finish().unwrap().into_inner()
    }

    #[test]
    fn reads_only_viewable_entries() {
        let b = zip(&[
            ("manifest.json", b"{}"),
            ("logs/app.log", b"a\nb\n"),
            ("crash/app-1.json", b"{\"message\":\"boom\"}"),
            ("logs/x.txt", b"no"),
        ]);
        let v = read_viewable(&b).unwrap();
        let names: Vec<_> = v.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["logs/app.log", "crash/app-1.json"]);
    }

    #[test]
    fn rejects_bombs_and_garbage() {
        let big = vec![b'a'; (MAX_UNCOMPRESSED + 10) as usize];
        assert_eq!(read_viewable(&zip(&[("logs/a.log", &big)])), Err(BundleError::TooLarge));
        let many: Vec<(String, Vec<u8>)> = (0..=MAX_ENTRIES).map(|i| (format!("logs/{i}.log"), vec![])).collect();
        let refs: Vec<(&str, &[u8])> = many.iter().map(|(n, d)| (n.as_str(), d.as_slice())).collect();
        assert_eq!(read_viewable(&zip(&refs)), Err(BundleError::TooManyEntries));
        assert!(matches!(read_viewable(b"not a zip"), Err(BundleError::NotAZip(_))));
    }

    #[test]
    fn parses_json_lines() {
        let l =
            parse_line(3, r#"{"timestamp":"2026-12-09T10:00:00Z","level":"WARN","message":"fps low","target":"rec"}"#);
        assert_eq!(l.n, 3);
        assert_eq!(l.ts.as_deref(), Some("2026-12-09T10:00:00Z"));
        assert_eq!(l.level.as_deref(), Some("WARN"));
        assert_eq!(l.msg, "fps low");
        assert_eq!(l.extra.as_deref(), Some(r#"{"target":"rec"}"#));
        let f = parse_line(1, r#"{"level":"error","fields":{"message":"boom"}}"#);
        assert_eq!((f.level.as_deref(), f.msg.as_str(), f.extra), (Some("ERROR"), "boom", None));
    }

    #[test]
    fn parses_plain_lines() {
        let l = parse_line(1, "2026-12-09T10:00:00Z  INFO cliplite: started");
        assert_eq!(l.level.as_deref(), Some("INFO"));
        assert_eq!(l.msg, "2026-12-09T10:00:00Z  INFO cliplite: started");
        assert_eq!(parse_line(1, "[warning] something").level.as_deref(), Some("WARN"));
        assert_eq!(parse_line(1, "nothing here").level, None);
    }

    #[test]
    fn long_lines_are_cut() {
        let l = parse_line(1, &"x".repeat(MAX_LINE_CHARS + 5));
        assert_eq!(l.msg.chars().count(), MAX_LINE_CHARS + 1);
    }

    #[test]
    fn pages_lines() {
        let p = page("logs/a.log", "l1\nl2\nl3\n", 1, 1);
        assert_eq!(p.total, 3);
        assert_eq!(p.lines.len(), 1);
        assert_eq!((p.lines[0].n, p.lines[0].msg.as_str()), (2, "l2"));
        assert_eq!(page("f", "a\nb", 0, 0).lines.len(), 1, "limit clamps up to 1");
        assert!(page("f", "a\nb", 5, 10).lines.is_empty());
    }
}
