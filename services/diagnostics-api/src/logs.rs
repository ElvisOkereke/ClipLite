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
pub const MAX_PAGE: usize = 20_000;
pub const DEFAULT_PAGE: usize = MAX_PAGE;
/// Upper bound on the serialized size of a page's lines (bytes, JSON-escaped); a page
/// stops early (`truncated`) rather than exceed it.
pub const PAGE_BYTE_BUDGET: usize = 1_500_000;
/// Longest message returned per line (characters); longer ones are cut.
pub const MAX_LINE_CHARS: usize = 8 * 1024;
/// Lines longer than this (bytes) are not parsed as JSON, only cut as text.
pub const MAX_JSON_LINE_BYTES: usize = 64 * 1024;
/// Serialized bytes of a line besides its strings (keys, `n`, punctuation), rounded up.
const LINE_OVERHEAD: usize = 80;

/// Entries the viewer shows: `logs/*.log` and `crash/*.json`.
pub fn is_viewable(name: &str) -> bool {
    (name.starts_with("logs/") && name.ends_with(".log")) || (name.starts_with("crash/") && name.ends_with(".json"))
}

/// The viewable entries of a bundle, with the text of one of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Viewable {
    /// Every viewable entry, in archive order.
    pub files: Vec<String>,
    /// `(name, text)` of the requested entry (`None` asks for the first one); `None` when
    /// it is not a viewable entry or is not UTF-8.
    pub chosen: Option<(String, String)>,
}

/// Lists the viewable entries and reads only the chosen one, within the ingestion limits.
pub fn read_viewable(bytes: &[u8], want: Option<&str>) -> Result<Viewable, BundleError> {
    let not_zip = |e: zip::result::ZipError| BundleError::NotAZip(e.to_string());
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(not_zip)?;
    if archive.len() > MAX_ENTRIES {
        return Err(BundleError::TooManyEntries);
    }
    let mut files = Vec::new();
    let mut chosen = None;
    for i in 0..archive.len() {
        let mut f = archive.by_index(i).map_err(not_zip)?;
        let name = f.name().to_string();
        if !f.is_file() || !is_viewable(&name) {
            continue;
        }
        let wanted = chosen.is_none() && want.is_none_or(|w| w == name);
        if wanted {
            let mut data = Vec::new();
            (&mut f)
                .take(MAX_UNCOMPRESSED + 1)
                .read_to_end(&mut data)
                .map_err(|e| BundleError::NotAZip(e.to_string()))?;
            if data.len() as u64 > MAX_UNCOMPRESSED {
                return Err(BundleError::TooLarge);
            }
            chosen = String::from_utf8(data).ok().map(|t| (name.clone(), t));
        }
        files.push(name);
    }
    Ok(Viewable { files, chosen })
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

/// At most [`MAX_LINE_CHARS`] characters, plus `…` when cut; stops scanning early.
fn cut(s: &str) -> String {
    match s.char_indices().nth(MAX_LINE_CHARS) {
        None => s.to_string(),
        Some((at, _)) => {
            let mut t = s[..at].to_string();
            t.push('…');
            t
        }
    }
}

/// One line of a log file.
pub fn parse_line(n: usize, raw: &str) -> LogLine {
    if raw.len() <= MAX_JSON_LINE_BYTES {
        if let Ok(serde_json::Value::Object(o)) = serde_json::from_str::<serde_json::Value>(raw) {
            return json_line(n, o);
        }
    }
    let level = raw.split_whitespace().take(4).find_map(norm_level);
    LogLine { n, ts: None, level, msg: cut(raw), extra: None }
}

fn json_line(n: usize, mut o: serde_json::Map<String, serde_json::Value>) -> LogLine {
    let take_str = |o: &mut serde_json::Map<String, serde_json::Value>, k: &str| match o.remove(k) {
        Some(serde_json::Value::String(s)) => Some(s),
        Some(other) => Some(other.to_string()),
        None => None,
    };
    let ts = take_str(&mut o, "timestamp").or_else(|| take_str(&mut o, "ts")).map(|t| cut(&t));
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
    LogLine { n, ts, level, msg: cut(&msg.unwrap_or_default()), extra }
}

/// An upper bound on the bytes `s` takes as a JSON string (quotes included): control
/// characters count as a six-byte `\uXXXX` escape.
pub fn json_len(s: &str) -> usize {
    2 + s
        .chars()
        .map(|c| match c {
            '"' | '\\' => 2,
            c if (c as u32) < 0x20 => 6,
            c => c.len_utf8(),
        })
        .sum::<usize>()
}

fn line_cost(l: &LogLine) -> usize {
    LINE_OVERHEAD
        + json_len(&l.msg)
        + l.ts.as_deref().map_or(0, json_len)
        + l.level.as_deref().map_or(0, json_len)
        + l.extra.as_deref().map_or(0, json_len)
}

/// Lines in `text`, the same count as `text.lines()`, without allocating.
pub fn count_lines(text: &str) -> usize {
    let newlines = text.bytes().filter(|&b| b == b'\n').count();
    newlines + usize::from(!text.is_empty() && !text.ends_with('\n'))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogPage {
    /// Every viewable entry of the bundle.
    pub files: Vec<String>,
    pub file: Option<String>,
    /// Lines in the whole file.
    pub total: usize,
    pub offset: usize,
    /// Where the next page starts; `None` at the end of the file.
    pub next_offset: Option<usize>,
    /// The page stopped early to stay within [`PAGE_BYTE_BUDGET`].
    pub truncated: bool,
    pub lines: Vec<LogLine>,
}

impl LogPage {
    pub fn empty(files: Vec<String>) -> Self {
        LogPage { files, file: None, total: 0, offset: 0, next_offset: None, truncated: false, lines: Vec::new() }
    }
}

/// Up to `limit` lines (clamped to `1..=MAX_PAGE`) from `offset`, stopping before the
/// page's lines would exceed [`PAGE_BYTE_BUDGET`] (one line always fits: lines are cut to
/// [`MAX_LINE_CHARS`]). Never holds more than one page of parsed lines.
pub fn page(files: Vec<String>, file: &str, text: &str, offset: usize, limit: usize) -> LogPage {
    let limit = limit.clamp(1, MAX_PAGE);
    let total = count_lines(text);
    let mut lines = Vec::new();
    let mut used = 0usize;
    let mut truncated = false;
    for (i, raw) in text.lines().enumerate().skip(offset).take(limit) {
        let line = parse_line(i + 1, raw);
        let cost = line_cost(&line);
        if !lines.is_empty() && used + cost > PAGE_BYTE_BUDGET {
            truncated = true;
            break;
        }
        used += cost;
        lines.push(line);
    }
    let end = offset.saturating_add(lines.len());
    let next_offset = (end < total).then_some(end);
    LogPage { files, file: Some(file.to_string()), total, offset, next_offset, truncated, lines }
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

    fn bundle() -> Vec<u8> {
        zip(&[
            ("manifest.json", b"{}"),
            ("logs/app.log", b"a\nb\n"),
            ("crash/app-1.json", b"{\"message\":\"boom\"}"),
            ("logs/x.txt", b"no"),
        ])
    }

    #[test]
    fn lists_viewable_entries_and_reads_only_the_chosen_one() {
        let v = read_viewable(&bundle(), None).unwrap();
        assert_eq!(v.files, ["logs/app.log", "crash/app-1.json"]);
        assert_eq!(v.chosen, Some(("logs/app.log".to_string(), "a\nb\n".to_string())));
        let v = read_viewable(&bundle(), Some("crash/app-1.json")).unwrap();
        assert_eq!(v.chosen.unwrap().0, "crash/app-1.json");
        let v = read_viewable(&bundle(), Some("manifest.json")).unwrap();
        assert_eq!(v.chosen, None, "only viewable entries can be chosen");
        assert_eq!(read_viewable(&zip(&[("manifest.json", b"{}")]), None).unwrap().chosen, None);
    }

    #[test]
    fn rejects_bombs_and_garbage() {
        let big = vec![b'a'; (MAX_UNCOMPRESSED + 10) as usize];
        assert_eq!(read_viewable(&zip(&[("logs/a.log", &big)]), None), Err(BundleError::TooLarge));
        let many: Vec<(String, Vec<u8>)> = (0..=MAX_ENTRIES).map(|i| (format!("logs/{i}.log"), vec![])).collect();
        let refs: Vec<(&str, &[u8])> = many.iter().map(|(n, d)| (n.as_str(), d.as_slice())).collect();
        assert_eq!(read_viewable(&zip(&refs), None), Err(BundleError::TooManyEntries));
        assert!(matches!(read_viewable(b"not a zip", None), Err(BundleError::NotAZip(_))));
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
        // A huge JSON line is not parsed as JSON (no multi-megabyte DOM); it is cut as text.
        let huge = format!(r#"{{"message":"{}"}}"#, "y".repeat(4 * 1024 * 1024));
        let l = parse_line(1, &huge);
        assert_eq!(l.msg.chars().count(), MAX_LINE_CHARS + 1);
    }

    #[test]
    fn counts_lines_like_str_lines() {
        for t in ["", "a", "a\n", "a\nb", "a\nb\n", "\n\n\n", "a\r\nb\r\n", "\n"] {
            assert_eq!(count_lines(t), t.lines().count(), "{t:?}");
        }
    }

    fn files() -> Vec<String> {
        vec!["logs/a.log".to_string()]
    }

    #[test]
    fn pages_lines() {
        let p = page(files(), "logs/a.log", "l1\nl2\nl3\n", 1, 1);
        assert_eq!(p.total, 3);
        assert_eq!(p.lines.len(), 1);
        assert_eq!((p.lines[0].n, p.lines[0].msg.as_str()), (2, "l2"));
        assert_eq!(p.next_offset, Some(2));
        assert!(!p.truncated);
        let last = page(files(), "f", "l1\nl2\nl3\n", 2, 10);
        assert_eq!(last.next_offset, None);
        assert_eq!(page(files(), "f", "a\nb", 0, 0).lines.len(), 1, "limit clamps up to 1");
        assert!(page(files(), "f", "a\nb", 5, 10).lines.is_empty());
    }

    fn json_size(p: &LogPage) -> usize {
        serde_json::to_vec(p).unwrap().len()
    }

    #[test]
    fn newline_bomb_page_is_bounded() {
        // 4 million empty lines (compresses to a few KB).
        let text = "\n".repeat(4_000_000);
        let p = page(files(), "logs/a.log", &text, 0, usize::MAX);
        assert_eq!(p.total, 4_000_000);
        assert!(p.lines.len() <= MAX_PAGE);
        assert!(json_size(&p) <= PAGE_BYTE_BUDGET + 4096, "{} bytes", json_size(&p));
        assert_eq!(p.next_offset, Some(p.lines.len()));
        let tail = page(files(), "logs/a.log", &text, 3_999_999, usize::MAX);
        assert_eq!((tail.lines.len(), tail.lines[0].n, tail.next_offset), (1, 4_000_000, None));
    }

    #[test]
    fn control_char_lines_are_bounded() {
        // Every character escapes to six bytes (\u0001) in JSON.
        let line = "\u{1}".repeat(MAX_LINE_CHARS);
        let text = vec![line.as_str(); 2000].join("\n");
        let p = page(files(), "logs/a.log", &text, 0, usize::MAX);
        assert!(p.truncated, "stopped by the byte budget");
        assert!(!p.lines.is_empty() && p.lines.len() < 2000);
        assert!(json_size(&p) <= PAGE_BYTE_BUDGET + 4096, "{} bytes", json_size(&p));
        assert_eq!(p.next_offset, Some(p.lines.len()));
        // The same for JSON lines whose extra fields are full of escapes.
        let j = format!(r#"{{"message":"{0}","other":"{0}"}}"#, r"\u0001".repeat(MAX_LINE_CHARS));
        let text = vec![j.as_str(); 500].join("\n");
        let p = page(files(), "logs/a.log", &text, 0, usize::MAX);
        assert!(json_size(&p) <= PAGE_BYTE_BUDGET + 4096, "{} bytes", json_size(&p));
    }

    #[test]
    fn json_len_is_an_upper_bound() {
        for s in ["", "plain", "quote \" and \\ slash", "\u{1}\u{1f}\n\t", "日本語 🎮", "\u{7f}"] {
            assert!(json_len(s) >= serde_json::to_string(s).unwrap().len(), "{s:?}");
        }
    }
}
