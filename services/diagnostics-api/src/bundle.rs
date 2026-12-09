//! Server-side second line of defence: scan an uploaded report zip for leaks.
//!
//! - `manifest.json` and every other `.json` entry that parses as JSON go through
//!   `redact_leaks_json` (the plain-text redactor would mistake 4-part driver versions
//!   for IPv4 addresses); every other text entry goes through `redact_leaks`.
//! - Only regular files named like the desktop's layout are kept: `manifest.json`,
//!   `system.json`, `settings.json`, `health.json`, `clip_timing.json`, `logs/*.log`,
//!   `crash/*.json`, where `*` is `[A-Za-z0-9._-]+`. Names are normalised (`\` to `/`); `..`, absolute paths and drive
//!   letters are refused. Directories, symlinks and anything else are dropped.
//! - Entry names are scanned too; duplicate names keep the first entry.
//! - Entries that are not UTF-8 text are dropped: the bundle format has no binary
//!   entries, and an unreadable entry cannot be scanned.
//! - The result is always a rebuilt zip, never the uploaded bytes: leading junk, the
//!   archive comment, entry comments and extra fields are never copied.
//! - Everything dropped or rewritten counts in `redactions` (the report is then flagged
//!   `server_redacted`).
//! - Zip-bomb guard: at most [`MAX_ENTRIES`] entries and [`MAX_UNCOMPRESSED`] bytes.

use std::io::{Cursor, Read, Write};

use cliplite_diag::{redact_leaks, redact_leaks_json};

pub const MAX_ENTRIES: usize = 64;
pub const MAX_UNCOMPRESSED: u64 = 32 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cleaned {
    /// The bundle to store: always rebuilt from the scanned entries.
    pub bytes: Vec<u8>,
    pub redactions: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BundleError {
    NotAZip(String),
    TooLarge,
    TooManyEntries,
}

impl std::fmt::Display for BundleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BundleError::NotAZip(e) => write!(f, "not a readable zip: {e}"),
            BundleError::TooLarge => write!(f, "uncompressed bundle larger than {MAX_UNCOMPRESSED} bytes"),
            BundleError::TooManyEntries => write!(f, "more than {MAX_ENTRIES} entries"),
        }
    }
}

impl std::error::Error for BundleError {}

/// Scans every entry and always returns a rebuilt zip; see the module docs.
pub fn clean(bytes: &[u8]) -> Result<Cleaned, BundleError> {
    let not_zip = |e: zip::result::ZipError| BundleError::NotAZip(e.to_string());
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(not_zip)?;
    if archive.len() > MAX_ENTRIES {
        return Err(BundleError::TooManyEntries);
    }
    // Bytes before the archive and the archive comment are never copied; flag them.
    let mut redactions = usize::from(archive.offset() > 0) + usize::from(!archive.comment().is_empty());
    let mut total: u64 = 0;
    let mut out: Vec<(String, Vec<u8>)> = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        let mut f = archive.by_index(i).map_err(not_zip)?;
        // Entry comments and extra fields are never copied either.
        if !f.comment().is_empty() {
            redactions += 1;
        }
        // Only regular files with an allowlisted, normalised name survive.
        let name = match normalise_name(f.name()) {
            Some(n) if f.is_file() && !f.is_symlink() && is_allowed(&n) => n,
            _ => {
                if !(f.is_dir() && f.size() == 0) {
                    redactions += 1;
                }
                continue;
            }
        };
        // Read at most the remaining budget + 1 byte: the declared size cannot be trusted.
        let mut data = Vec::new();
        let budget = MAX_UNCOMPRESSED - total;
        (&mut f).take(budget + 1).read_to_end(&mut data).map_err(|e| BundleError::NotAZip(e.to_string()))?;
        total += data.len() as u64;
        if total > MAX_UNCOMPRESSED {
            return Err(BundleError::TooLarge);
        }
        let (name, n) = redact_leaks(&name);
        redactions += n;
        if out.iter().any(|(existing, _)| *existing == name) {
            redactions += 1;
            continue;
        }
        let Ok(text) = String::from_utf8(data) else {
            redactions += 1;
            continue;
        };
        let (cleaned, n) = redact_entry(&name, text);
        redactions += n;
        out.push((name, cleaned.into_bytes()));
    }
    Ok(Cleaned { bytes: write_zip(&out).map_err(|e| BundleError::NotAZip(e.to_string()))?, redactions })
}

/// `\` becomes `/`; rejects absolute paths, drive letters, empty, `.` and `..` components
/// and control characters.
fn normalise_name(raw: &str) -> Option<String> {
    let name = raw.replace('\\', "/");
    if name.starts_with('/') || name.contains(':') || name.chars().any(char::is_control) {
        return None;
    }
    if name.split('/').any(|c| c.is_empty() || c == "." || c == "..") {
        return None;
    }
    Some(name)
}

/// The bundle layout the desktop app writes.
fn is_allowed(name: &str) -> bool {
    const FIXED: [&str; 5] = ["manifest.json", "system.json", "settings.json", "health.json", "clip_timing.json"];
    if FIXED.contains(&name) {
        return true;
    }
    let in_dir = |dir: &str, ext: &str| {
        name.strip_prefix(dir).and_then(|rest| rest.strip_suffix(ext)).is_some_and(|stem| {
            // Plain ASCII only: no bidi controls, zero-width or look-alike characters.
            !stem.is_empty() && stem.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
    };
    in_dir("logs/", ".log") || in_dir("crash/", ".json")
}

fn redact_entry(name: &str, text: String) -> (String, usize) {
    if name.to_ascii_lowercase().ends_with(".json") {
        if let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&text) {
            let n = redact_leaks_json(&mut v);
            if n == 0 {
                return (text, 0);
            }
            let s = serde_json::to_string_pretty(&v).expect("re-serialize parsed JSON");
            return (s, n);
        }
    }
    let (s, n) = redact_leaks(&text);
    if n == 0 {
        (text, 0)
    } else {
        (s, n)
    }
}

fn write_zip(entries: &[(String, Vec<u8>)]) -> zip::result::ZipResult<Vec<u8>> {
    let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in entries {
        z.start_file(name.as_str(), opts)?;
        z.write_all(data)?;
    }
    Ok(z.finish()?.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in entries {
            z.start_file(*name, opts).unwrap();
            z.write_all(data).unwrap();
        }
        z.finish().unwrap().into_inner()
    }

    fn unzip(bytes: &[u8]) -> Vec<(String, String)> {
        let mut a = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        (0..a.len())
            .map(|i| {
                let mut f = a.by_index(i).unwrap();
                let mut s = String::new();
                f.read_to_string(&mut s).unwrap();
                (f.name().to_string(), s)
            })
            .collect()
    }

    const MANIFEST: &str =
        r#"{"schema_version":1,"install_id":"","system":{"gpus":[{"driver_version":"31.0.15.3742"}]},"note":"ok"}"#;

    fn zip_stored(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for (name, data) in entries {
            z.start_file(*name, opts).unwrap();
            z.write_all(data).unwrap();
        }
        z.finish().unwrap().into_inner()
    }

    fn names(bytes: &[u8]) -> Vec<String> {
        unzip(bytes).into_iter().map(|(n, _)| n).collect()
    }

    const LOG: &[u8] = br"INFO at <home>\Videos";

    #[test]
    fn clean_allowlisted_bundle_round_trips_content_but_is_rebuilt() {
        let entries: Vec<(&str, &[u8])> = vec![
            ("manifest.json", MANIFEST.as_bytes()),
            ("system.json", b"{}"),
            ("settings.json", b"{}"),
            ("health.json", b"[]"),
            ("clip_timing.json", b"null"),
            ("logs/app.log", LOG),
            ("crash/1700000000.json", b"{}"),
        ];
        let z = zip_stored(&entries);
        let c = clean(&z).unwrap();
        assert_eq!(c.redactions, 0);
        assert_ne!(c.bytes, z, "never stored byte-for-byte");
        let out = unzip(&c.bytes);
        let want: Vec<(String, String)> =
            entries.iter().map(|(n, d)| (n.to_string(), String::from_utf8(d.to_vec()).unwrap())).collect();
        assert_eq!(out, want);
    }

    #[test]
    fn log_and_crash_stems_are_plain_ascii() {
        for bad in [
            "logs/app\u{202e}gol.log",
            "logs/a\u{200b}pp.log",
            "logs/\u{e9}t\u{e9}.log",
            "logs/a b.log",
            "crash/x\u{2066}y.json",
            "crash/a;b.json",
        ] {
            let z = zip(&[("manifest.json", MANIFEST.as_bytes()), (bad, b"hello")]);
            let c = clean(&z).unwrap();
            assert_eq!(c.redactions, 1, "{bad:?}");
            assert_eq!(names(&c.bytes), vec!["manifest.json"], "{bad:?}");
        }
        for good in ["logs/previous_session.log", "logs/recorder-2026.12.09.log", "crash/1700000000_panic.json"] {
            let z = zip(&[(good, b"{}")]);
            assert_eq!(names(&clean(&z).unwrap().bytes), vec![good]);
        }
    }

    #[test]
    fn non_allowlisted_files_are_dropped_and_flagged() {
        for bad in ["evil.exe.json", "notes.txt", "logs/app.txt", "logs/sub/app.log", "crash/x.log", "other/a.json"] {
            let z = zip(&[("manifest.json", MANIFEST.as_bytes()), (bad, b"hello")]);
            let c = clean(&z).unwrap();
            assert_eq!(c.redactions, 1, "{bad}");
            assert_eq!(names(&c.bytes), vec!["manifest.json"], "{bad}");
        }
    }

    #[test]
    fn traversal_and_absolute_names_are_dropped() {
        for bad in ["../manifest.json", "logs/../manifest.json", "/logs/app.log", "C:/logs/app.log", "logs/./app.log"] {
            let z = zip(&[(bad, b"x")]);
            let c = clean(&z).unwrap();
            assert_eq!(c.redactions, 1, "{bad}");
            assert!(names(&c.bytes).is_empty(), "{bad}");
        }
    }

    #[test]
    fn backslashes_are_normalised() {
        let z = zip(&[(r"logs\app.log", LOG)]);
        let c = clean(&z).unwrap();
        assert_eq!(names(&c.bytes), vec!["logs/app.log"]);
    }

    #[test]
    fn directory_entry_carrying_data_is_dropped() {
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default();
        z.start_file("manifest.json", opts).unwrap();
        z.write_all(MANIFEST.as_bytes()).unwrap();
        z.start_file("logs/", opts).unwrap();
        z.write_all(br"C:\Users\Jane Q Doe\secret").unwrap();
        let z = z.finish().unwrap().into_inner();
        let c = clean(&z).unwrap();
        assert!(c.redactions >= 1);
        assert_eq!(names(&c.bytes), vec!["manifest.json"]);
        assert!(!String::from_utf8_lossy(&c.bytes).contains("Jane"));
    }

    #[test]
    fn symlinks_are_dropped() {
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default();
        z.add_symlink("logs/app.log", "/etc/passwd", opts).unwrap();
        let z = z.finish().unwrap().into_inner();
        let c = clean(&z).unwrap();
        assert_eq!(c.redactions, 1);
        assert!(names(&c.bytes).is_empty());
    }

    #[test]
    fn archive_comment_is_dropped() {
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        z.set_comment("owner: jane@example.com");
        z.start_file("manifest.json", zip::write::SimpleFileOptions::default()).unwrap();
        z.write_all(MANIFEST.as_bytes()).unwrap();
        let z = z.finish().unwrap().into_inner();
        let c = clean(&z).unwrap();
        assert_eq!(c.redactions, 1);
        assert!(!String::from_utf8_lossy(&c.bytes).contains("jane@example.com"));
        let a = zip::ZipArchive::new(Cursor::new(c.bytes)).unwrap();
        assert!(a.comment().is_empty());
    }

    #[test]
    fn leading_junk_bytes_are_dropped() {
        let mut z = br"JUNK: C:\Users\Jane Q Doe".to_vec();
        z.extend(zip(&[("manifest.json", MANIFEST.as_bytes())]));
        let c = clean(&z).unwrap();
        assert_eq!(c.redactions, 1);
        assert!(!String::from_utf8_lossy(&c.bytes).contains("Jane"));
        assert_eq!(names(&c.bytes), vec!["manifest.json"]);
    }

    #[test]
    fn duplicate_names_keep_the_first() {
        let z = zip(&[("logs/app.log", b"one"), (r"logs\app.log", b"two")]);
        let c = clean(&z).unwrap();
        assert_eq!(c.redactions, 1);
        assert_eq!(unzip(&c.bytes), vec![("logs/app.log".to_string(), "one".to_string())]);
    }

    #[test]
    fn leaks_in_logs_are_redacted() {
        let z = zip(&[
            ("manifest.json", MANIFEST.as_bytes()),
            ("logs/app.log", b"saved C:\\Users\\Jane Q Doe\\Videos\\a.mp4 for jane@example.com\n"),
        ]);
        let c = clean(&z).unwrap();
        assert!(c.redactions >= 2);
        let out = unzip(&c.bytes);
        assert_eq!(out.len(), 2);
        let log = &out.iter().find(|(n, _)| n == "logs/app.log").unwrap().1;
        assert!(!log.contains("Jane Q Doe") && !log.contains("jane@example.com"), "{log}");
    }

    #[test]
    fn json_entries_use_the_json_redactor() {
        let manifest = r#"{"system":{"gpus":[{"driver_version":"31.0.15.3742"}]},"note":"C:\\Users\\Jane Q Doe\\x"}"#;
        let system = r#"{"gpus":[{"driver_version":"27.20.100.9"}]}"#;
        let z = zip(&[("manifest.json", manifest.as_bytes()), ("system.json", system.as_bytes())]);
        let c = clean(&z).unwrap();
        assert_eq!(c.redactions, 1);
        let out = unzip(&c.bytes);
        let m: serde_json::Value = serde_json::from_str(&out[0].1).unwrap();
        assert_eq!(m["system"]["gpus"][0]["driver_version"], "31.0.15.3742");
        assert!(!out[0].1.contains("Jane Q Doe"));
        assert!(out[1].1.contains("27.20.100.9"));
    }

    #[test]
    fn leaky_entry_names_are_dropped() {
        // `@` is outside the stem charset, so an email in a name never survives.
        let z = zip(&[("logs/jane@example.com.log", b"fine\n")]);
        let c = clean(&z).unwrap();
        assert_eq!(c.redactions, 1);
        assert!(names(&c.bytes).is_empty());
        assert!(!String::from_utf8_lossy(&c.bytes).contains("jane@example.com"));
    }

    #[test]
    fn binary_entries_are_dropped() {
        let z = zip(&[("manifest.json", MANIFEST.as_bytes()), ("logs/blob.log", &[0xff, 0xfe, 0x00, 0x80])]);
        let c = clean(&z).unwrap();
        assert_eq!(c.redactions, 1);
        let out = unzip(&c.bytes);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, "manifest.json");
    }

    #[test]
    fn not_a_zip_is_an_error() {
        assert!(matches!(clean(b"definitely not a zip"), Err(BundleError::NotAZip(_))));
    }

    #[test]
    fn zip_bombs_are_refused() {
        let big = vec![b'a'; (MAX_UNCOMPRESSED + 1) as usize];
        assert_eq!(clean(&zip(&[("logs/big.log", &big)])), Err(BundleError::TooLarge));
        let names: Vec<String> = (0..=MAX_ENTRIES).map(|i| format!("logs/{i}.log")).collect();
        let entries: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b"x"[..])).collect();
        assert_eq!(clean(&zip(&entries)), Err(BundleError::TooManyEntries));
    }
}
