//! Report bundles: a zip in `app_dir()/reports/pending/` with
//!
//! - `manifest.json` ([`ReportManifest`], redacted with `redact_leaks_json`)
//! - `system.json`, `settings.json`, `health.json` (the same data as the manifest)
//! - `clip_timing.json` when the last saved clip has a timing summary and was
//!   saved within 10 minutes of the trigger (always for a failed save or a
//!   manual report)
//! - `logs/*.log`: app and recorder logs since app start (plus the previous
//!   session's tail after an unclean shutdown), scrubbed, sharing a 3 MB cap
//!   and trimmed from the oldest end
//! - `crash/*.json`: crash records, scrubbed
//!
//! Scrubbing: free text (logs, crash records, trigger detail, note, error
//! message, settings strings) goes through [`Scrubber::scrub`] (exact known
//! values, then generic leak patterns). The manifest JSON then goes through
//! [`redact_leaks_json`], never the plain-text redactor (see the
//! `cliplite-diag` crate rules). The whole zip is kept within 5 MB by
//! trimming the logs further.
use std::collections::VecDeque;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use cliplite_diag::{
    error_template, fps_bucket, redact_leaks_json, ClipTiming, FingerprintInputs, FpsBucket, GpuVendor,
    HealthSample, KnownSecrets, ReportManifest, Scrubber, SystemInfo, Trigger, SCHEMA_VERSION,
};

pub const MAX_BUNDLE_BYTES: u64 = 5 * 1024 * 1024;
pub const MAX_LOG_BYTES: usize = 3 * 1024 * 1024;
/// Health samples kept (1 Hz, 5 min).
pub const HEALTH_RING: usize = 300;
/// Settings keys never put in a report.
pub const SETTINGS_DROPPED: &[&str] = &["mic_device_id", "sys_audio_device_id"];
/// Health samples averaged for the fingerprint's fps bucket.
const FPS_BUCKET_SAMPLES: usize = 30;

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// The whole zip.
    pub bundle: u64,
    /// All `logs/*` entries together (uncompressed).
    pub logs: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { bundle: MAX_BUNDLE_BYTES, logs: MAX_LOG_BYTES }
    }
}

/// Everything a report is built from. Strings are raw (unscrubbed): [`build`]
/// scrubs them.
pub struct ReportCtx {
    /// Where the zip goes (`app_dir()/reports/pending`).
    pub out_dir: PathBuf,
    pub app_version: String,
    pub git_sha: String,
    pub system: SystemInfo,
    pub settings: serde_json::Value,
    pub health: Vec<HealthSample>,
    pub clip_timing: Option<ClipTiming>,
    pub note: Option<String>,
    pub known: KnownSecrets,
    /// (file name under `logs/`, text).
    pub logs: Vec<(String, String)>,
    /// (file name under `crash/`, text).
    pub crash_records: Vec<(String, String)>,
    /// The failure message behind the trigger (fingerprint error template).
    pub error_message: Option<String>,
    pub limits: Limits,
    /// Privacy-policy version the consent was given under (`None` = none).
    pub consent_version: Option<u32>,
}

/// Build the bundle for `trigger`; returns the zip's path.
pub fn build(trigger: Trigger, ctx: &ReportCtx) -> anyhow::Result<PathBuf> {
    let scrubber = Scrubber::new(ctx.known.clone());
    let local_id = cliplite_core::telemetry::new_cid();

    // Scrubbed free text. Raw logs are cut to twice the budget first, so a huge
    // log never goes through the scrubber whole.
    let logs: Vec<(String, String)> = ctx
        .logs
        .iter()
        .map(|(name, text)| (name.clone(), scrubber.scrub(&trim_oldest(text, ctx.limits.logs.saturating_mul(2)))))
        .collect();
    let crash: Vec<(String, String)> = ctx
        .crash_records
        .iter()
        .map(|(name, text)| (scrubber.scrub(name), scrubber.scrub(&trim_oldest(text, 256 * 1024))))
        .collect();
    let error = ctx.error_message.as_deref().map(|m| scrubber.scrub(m));
    let mut settings = ctx.settings.clone();
    if let Some(m) = settings.as_object_mut() {
        // Endpoint ids are stable per-device identifiers: not needed, not sent.
        for k in SETTINGS_DROPPED {
            m.remove(*k);
        }
    }
    scrub_json_strings(&mut settings, &scrubber);

    let fingerprint_inputs = FingerprintInputs {
        trigger: trigger.kind,
        fps_bucket: health_fps_bucket(&ctx.health),
        gpu_vendor: encoding_gpu_vendor(&ctx.system),
        hybrid: ctx.system.hybrid,
        encoder: ctx.system.encoder_used.clone(),
        capture_source: ctx.system.capture_source.clone(),
        error_template: error.as_deref().map(error_template),
    };
    let health: Vec<HealthSample> =
        ctx.health.iter().skip(ctx.health.len().saturating_sub(HEALTH_RING)).cloned().collect();
    let manifest = ReportManifest {
        schema_version: SCHEMA_VERSION,
        report_local_id: local_id.clone(),
        // Never in the zip: the upload request names the install (it may rotate).
        install_id: String::new(),
        app_version: ctx.app_version.clone(),
        git_sha: ctx.git_sha.clone(),
        created_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        trigger: Trigger { kind: trigger.kind, detail: scrubber.scrub(&trigger.detail) },
        system: ctx.system.clone(),
        settings,
        health,
        clip_timing: ctx.clip_timing.clone(),
        note: ctx.note.as_deref().map(|n| scrubber.scrub(n)),
        fingerprint_inputs,
        consent_version: ctx.consent_version,
    };
    let mut manifest = serde_json::to_value(&manifest)?;
    redact_leaks_json(&mut manifest);

    let mut fixed: Vec<(String, Vec<u8>)> = vec![
        ("manifest.json".into(), serde_json::to_vec_pretty(&manifest)?),
        ("system.json".into(), serde_json::to_vec_pretty(&manifest["system"])?),
        ("settings.json".into(), serde_json::to_vec_pretty(&manifest["settings"])?),
        ("health.json".into(), serde_json::to_vec_pretty(&manifest["health"])?),
    ];
    if !manifest["clip_timing"].is_null() {
        fixed.push(("clip_timing.json".into(), serde_json::to_vec_pretty(&manifest["clip_timing"])?));
    }
    for (name, text) in &crash {
        fixed.push((format!("crash/{}", safe_name(name)), text.as_bytes().to_vec()));
    }

    // Logs share the log budget; shrink it until the zip fits.
    let mut budget = ctx.limits.logs;
    let bytes = loop {
        let lens: Vec<usize> = logs.iter().map(|(_, t)| t.len()).collect();
        let shares = share_budget(&lens, budget);
        let mut entries = fixed.clone();
        for ((name, text), share) in logs.iter().zip(shares) {
            entries.push((format!("logs/{}", safe_name(name)), trim_oldest(text, share).into_bytes()));
        }
        let bytes = zip_entries(&entries)?;
        let size = bytes.len() as u64;
        if size <= ctx.limits.bundle {
            break bytes;
        }
        if budget == 0 {
            bail!("report is {size} bytes without logs, over the {} byte cap", ctx.limits.bundle);
        }
        // Shrink proportionally to the overshoot (at least by a quarter).
        let ratio = (ctx.limits.bundle as f64 / size as f64).min(0.75);
        budget = (budget as f64 * ratio) as usize;
        if budget < 1024 {
            budget = 0;
        }
    };

    std::fs::create_dir_all(&ctx.out_dir).with_context(|| format!("create {}", ctx.out_dir.display()))?;
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let path = ctx.out_dir.join(format!("report-{unix}-{local_id}.zip"));
    let tmp = path.with_extension("zip.tmp");
    std::fs::write(&tmp, &bytes).with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, &path).with_context(|| format!("rename to {}", path.display()))?;
    Ok(path)
}

/// Scrub every string in a JSON value (keys untouched).
fn scrub_json_strings(v: &mut serde_json::Value, scrubber: &Scrubber) {
    use serde_json::Value;
    match v {
        Value::String(s) => *s = scrubber.scrub(s),
        Value::Array(a) => a.iter_mut().for_each(|x| scrub_json_strings(x, scrubber)),
        Value::Object(m) => m.values_mut().for_each(|x| scrub_json_strings(x, scrubber)),
        _ => {}
    }
}

/// A zip entry name that is a plain, Windows-valid file name (no separators,
/// parent references or reserved characters such as the placeholders' `<>`).
fn safe_name(name: &str) -> String {
    name.chars()
        .map(|c| if matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*') || c.is_control() { '_' } else { c })
        .collect::<String>()
        .replace("..", "_")
}

fn zip_entries(entries: &[(String, Vec<u8>)]) -> anyhow::Result<Vec<u8>> {
    use zip::write::SimpleFileOptions;
    let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in entries {
        z.start_file(name.as_str(), opts)?;
        z.write_all(data)?;
    }
    Ok(z.finish()?.into_inner())
}

/// fps bucket of the last 30 s of health (Ok when there is none).
fn health_fps_bucket(health: &[HealthSample]) -> FpsBucket {
    let recent: Vec<&HealthSample> =
        health.iter().rev().filter(|s| s.target_fps > 0.0).take(FPS_BUCKET_SAMPLES).collect();
    if recent.is_empty() {
        return FpsBucket::Ok;
    }
    let n = recent.len() as f64;
    let actual = recent.iter().map(|s| s.actual_fps).sum::<f64>() / n;
    let target = recent.iter().map(|s| s.target_fps).sum::<f64>() / n;
    fps_bucket(actual, target)
}

/// The GPU that encodes (hardware encoder), else the one driving the primary display.
fn encoding_gpu_vendor(s: &SystemInfo) -> GpuVendor {
    if let Some(i) = super::sysinfo::encoder_adapter(&s.gpus, &s.encoder_used) {
        return s.gpus[i].vendor;
    }
    s.displays
        .iter()
        .find(|d| d.primary)
        .and_then(|d| s.gpus.get(d.adapter_index))
        .or_else(|| s.gpus.first())
        .map_or(GpuVendor::Other, |g| g.vendor)
}

/// Marker line put where old log lines were trimmed.
fn trim_marker(bytes: usize) -> String {
    format!("[... {bytes} bytes of older log trimmed ...]\n")
}

/// Keep the newest whole lines of `s` within `max` bytes (a marker line
/// replaces what was cut, when it fits).
pub fn trim_oldest(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let marker = trim_marker(s.len());
    let keep = if marker.len() < max { max - marker.len() } else { max };
    // First line start at or after s.len() - keep. Searched in bytes: `from`
    // may fall inside a multi-byte char; a byte after '\n' is always a char boundary.
    let bytes = s.as_bytes();
    let from = s.len() - keep;
    let start = if from == 0 || bytes[from - 1] == b'\n' {
        from
    } else {
        match bytes[from..].iter().position(|&b| b == b'\n') {
            Some(i) => from + i + 1,
            None => s.len(),
        }
    };
    let tail = &s[start..];
    let marker = trim_marker(start);
    if marker.len() + tail.len() <= max {
        format!("{marker}{tail}")
    } else {
        tail.to_string()
    }
}

/// Split `budget` over items of `lens` bytes: small ones get all they need,
/// the rest share what is left equally.
pub fn share_budget(lens: &[usize], budget: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..lens.len()).collect();
    order.sort_by_key(|&i| lens[i]);
    let mut out = vec![0; lens.len()];
    let mut left = budget;
    for (k, &i) in order.iter().enumerate() {
        let share = left / (lens.len() - k);
        out[i] = lens[i].min(share);
        left -= out[i];
    }
    out
}

// ── Log collection ──────────────────────────────────────────────────────────

/// The `timestamp` of a tracing JSON line.
fn line_time(line: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    const KEY: &str = "\"timestamp\":\"";
    let i = line.find(KEY)? + KEY.len();
    let end = line[i..].find('"')? + i;
    chrono::DateTime::parse_from_rfc3339(&line[i..end]).ok().map(|t| t.with_timezone(&chrono::Utc))
}

/// Log files `dir/<stem>.YYYY-MM-DD.jsonl` dated `from_date` or later, oldest first.
fn log_files(dir: &Path, stem: &str, from_date: chrono::NaiveDate) -> Vec<PathBuf> {
    let prefix = format!("{stem}.");
    let mut files: Vec<(chrono::NaiveDate, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let date = name.strip_prefix(&prefix)?.strip_suffix(".jsonl")?;
            let date = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
            (date >= from_date).then(|| (date, e.path()))
        })
        .collect();
    files.sort();
    files.into_iter().map(|(_, p)| p).collect()
}

/// Lines of `stem` logs in `dir` selected by `keep(line time)`, keeping only
/// the newest `max_bytes`. Lines without a timestamp follow the previous line.
fn collect_lines(
    dir: &Path,
    stem: &str,
    from_date: chrono::NaiveDate,
    max_bytes: usize,
    keep: impl Fn(chrono::DateTime<chrono::Utc>) -> bool,
) -> String {
    let mut lines: VecDeque<String> = VecDeque::new();
    let mut bytes = 0usize;
    let mut keeping = false;
    for path in log_files(dir, stem, from_date) {
        let Ok(f) = std::fs::File::open(&path) else { continue };
        let mut reader = std::io::BufReader::new(f);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) => break,
                Ok(_) => {}
                // A read error ends this file; what was read so far is kept.
                Err(_) => break,
            }
            // Invalid UTF-8 (a torn write) becomes U+FFFD instead of ending the file.
            let line = String::from_utf8_lossy(&buf).trim_end_matches(['\n', '\r']).to_string();
            if let Some(t) = line_time(&line) {
                keeping = keep(t);
            }
            if !keeping {
                continue;
            }
            bytes += line.len() + 1;
            lines.push_back(line);
            while bytes > max_bytes {
                match lines.pop_front() {
                    Some(l) => bytes -= l.len() + 1,
                    None => break,
                }
            }
        }
    }
    let mut out = String::with_capacity(bytes);
    for l in lines {
        out.push_str(&l);
        out.push('\n');
    }
    out
}

/// `stem` logs (`app`, `recorder`) written since `since`, newest `max_bytes`.
pub fn logs_since(dir: &Path, stem: &str, since: chrono::DateTime<chrono::Utc>, max_bytes: usize) -> String {
    collect_lines(dir, stem, since.date_naive(), max_bytes, |t| t >= since)
}

/// The last `max_bytes` of `stem` logs written before `before` (the previous
/// session, after an unclean shutdown).
pub fn logs_before(dir: &Path, stem: &str, before: chrono::DateTime<chrono::Utc>, max_bytes: usize) -> String {
    let from = before.date_naive() - chrono::Days::new(7);
    collect_lines(dir, stem, from, max_bytes, |t| t < before)
}

#[cfg(test)]
#[path = "report_tests.rs"]
mod tests;
