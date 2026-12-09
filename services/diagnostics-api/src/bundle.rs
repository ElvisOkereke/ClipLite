//! Server-side second line of defence: scan an uploaded report zip for leaks.
//!
//! - `manifest.json` and every other `.json` entry that parses as JSON go through
//!   `redact_leaks_json` (the plain-text redactor would mistake 4-part driver versions
//!   for IPv4 addresses); every other text entry goes through `redact_leaks`.
//! - Entry names are scanned too.
//! - Entries that are not UTF-8 text are dropped (and count as a redaction): the
//!   bundle format has no binary entries, and an unreadable entry cannot be scanned.
//! - Zip-bomb guard: at most [`MAX_ENTRIES`] entries and [`MAX_UNCOMPRESSED`] bytes.

use std::io::{Cursor, Read, Write};

use cliplite_diag::{redact_leaks, redact_leaks_json};

pub const MAX_ENTRIES: usize = 64;
pub const MAX_UNCOMPRESSED: u64 = 32 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cleaned {
    /// The bundle to store: the original bytes when nothing was found, else a rebuilt zip.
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

/// Scans every entry; see the module docs.
pub fn clean(bytes: &[u8]) -> Result<Cleaned, BundleError> {
    let not_zip = |e: zip::result::ZipError| BundleError::NotAZip(e.to_string());
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(not_zip)?;
    if archive.len() > MAX_ENTRIES {
        return Err(BundleError::TooManyEntries);
    }
    let mut redactions = 0;
    let mut total: u64 = 0;
    let mut out: Vec<(String, Vec<u8>)> = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        let mut f = archive.by_index(i).map_err(not_zip)?;
        if f.is_dir() {
            continue;
        }
        // Read at most the remaining budget + 1 byte: the declared size cannot be trusted.
        let mut data = Vec::new();
        let budget = MAX_UNCOMPRESSED - total;
        (&mut f).take(budget + 1).read_to_end(&mut data).map_err(|e| BundleError::NotAZip(e.to_string()))?;
        total += data.len() as u64;
        if total > MAX_UNCOMPRESSED {
            return Err(BundleError::TooLarge);
        }
        let (name, n) = redact_leaks(f.name());
        redactions += n;
        let Ok(text) = String::from_utf8(data) else {
            redactions += 1;
            continue;
        };
        let (cleaned, n) = redact_entry(&name, text);
        redactions += n;
        out.push((name, cleaned.into_bytes()));
    }
    if redactions == 0 {
        return Ok(Cleaned { bytes: bytes.to_vec(), redactions });
    }
    Ok(Cleaned { bytes: write_zip(&out).map_err(|e| BundleError::NotAZip(e.to_string()))?, redactions })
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

    #[test]
    fn clean_bundle_is_kept_byte_for_byte() {
        let z = zip(&[("manifest.json", MANIFEST.as_bytes()), ("logs/app.log", b"INFO at <home>\\Videos\n")]);
        let c = clean(&z).unwrap();
        assert_eq!(c.redactions, 0);
        assert_eq!(c.bytes, z);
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
    fn leaky_entry_names_are_redacted() {
        let z = zip(&[("logs/jane@example.com.log", b"fine\n")]);
        let c = clean(&z).unwrap();
        assert_eq!(c.redactions, 1);
        assert!(!unzip(&c.bytes)[0].0.contains("jane@example.com"));
    }

    #[test]
    fn binary_entries_are_dropped() {
        let z = zip(&[("manifest.json", MANIFEST.as_bytes()), ("blob.bin", &[0xff, 0xfe, 0x00, 0x80])]);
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
