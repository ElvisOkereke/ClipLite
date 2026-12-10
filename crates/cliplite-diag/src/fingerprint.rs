use crate::schema::{GpuVendor, TriggerKind};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::OnceLock;

pub const FINGERPRINT_VERSION: u32 = 1;

#[allow(non_camel_case_types)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FpsBucket {
    #[serde(rename = "ok")]
    Ok,
    #[serde(rename = "50_80")]
    B50_80,
    #[serde(rename = "25_50")]
    B25_50,
    #[serde(rename = "lt25")]
    Lt25,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FingerprintInputs {
    pub trigger: TriggerKind,
    pub fps_bucket: FpsBucket,
    pub gpu_vendor: GpuVendor,
    pub hybrid: bool,
    pub encoder: String,
    pub capture_source: String,
    pub error_template: Option<String>,
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}

fn is_sep(c: char) -> bool {
    c == '\\' || c == '/'
}

fn path_stop(c: char) -> bool {
    matches!(c, '"' | '|' | '*' | '?' | '\r' | '\n')
}

/// End of the whitespace-free word starting at byte `i`. `<user>`-style placeholders are
/// part of the word; any other `<` or `>` ends it.
fn word_end(s: &str, i: usize) -> usize {
    let mut j = i;
    while let Some(c) = s[j..].chars().next() {
        if c.is_whitespace() || path_stop(c) || c == '>' {
            break;
        }
        if c == '<' {
            match s[j..].find('>') {
                Some(k) if (2..=13).contains(&k)
                    && s[j + 1..j + k].chars().all(|c| c.is_ascii_alphanumeric() || c == '-') =>
                {
                    j += k + 1;
                    continue;
                }
                _ => break,
            }
        }
        j += c.len_utf8();
    }
    j
}

/// Skips spaces/tabs at `i`; returns the offset of the next word start (== `i` if none).
fn skip_blanks(s: &str, i: usize) -> usize {
    i + (s[i..].len() - s[i..].trim_start_matches([' ', '\t']).len())
}

/// A word that ends in a short file extension (`b.mp4`, `clip.ts)`).
fn has_extension(w: &str) -> bool {
    let w = w.trim_end_matches(['.', ',', ';', ':', ')', ']']);
    match w.rfind('.') {
        Some(i) if i > 0 => {
            let ext = &w[i + 1..];
            (1..=5).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric())
        }
        _ => false,
    }
}

/// End of the path that starts at `start` and whose start token ends at `tok_end`.
/// A path may run through spaces (profile and file names have them) when the next word
/// still contains a separator, or when the last component has no extension yet and a
/// file-name-with-extension follows within four words.
fn path_end(s: &str, start: usize, tok_end: usize) -> usize {
    let mut end = word_end(s, tok_end);
    loop {
        let ws_end = skip_blanks(s, end);
        if ws_end == end {
            break;
        }
        let w1_end = word_end(s, ws_end);
        if w1_end == ws_end {
            break;
        }
        if s[ws_end..w1_end].contains(is_sep) {
            end = w1_end;
            continue;
        }
        let last_comp = s[start..end].rsplit(is_sep).next().unwrap_or("");
        if !last_comp.contains('.') {
            let (mut cs, mut ce) = (ws_end, w1_end);
            let mut found = None;
            for _ in 0..4 {
                let w = &s[cs..ce];
                if has_extension(w) {
                    found = Some(ce);
                    break;
                }
                if w.contains(is_sep) {
                    break;
                }
                let ns = skip_blanks(s, ce);
                let ne = word_end(s, ns);
                if ns == ce || ne == ns {
                    break;
                }
                cs = ns;
                ce = ne;
            }
            if let Some(e) = found {
                end = e;
                continue;
            }
        }
        break;
    }
    while end > tok_end && s[..end].ends_with(['.', ',', ';', ':', ')', ']']) {
        end -= 1;
    }
    end
}

fn replace_paths(s: &str) -> String {
    static START: OnceLock<Regex> = OnceLock::new();
    // Drive (optionally `\\?\`-prefixed), UNC / `\\?\` device, or a scrubbed `<home>` / `<user>`.
    let start_re = re(
        &START,
        r"(?:\\\\\?\\)?[A-Za-z]:[\\/]|\\\\[A-Za-z0-9_.$?-]+[\\/]|<(?:home|user)>[\\/]",
    );
    let mut out = String::with_capacity(s.len());
    let mut pos = 0;
    while let Some(m) = start_re.find_at(s, pos) {
        let end = path_end(s, m.start(), m.end());
        out.push_str(&s[pos..m.start()]);
        out.push_str("<path>");
        pos = end.max(m.end());
    }
    out.push_str(&s[pos..]);
    out
}

/// Normalises an error message so that equal failures group together: GUIDs, quoted
/// strings, paths, hex and numbers (with optional unit) become `<guid>`, `<str>`, `<path>`,
/// `<hex>`, `<n>`.
pub fn error_template(msg: &str) -> String {
    static GUID: OnceLock<Regex> = OnceLock::new();
    static STR_DQ: OnceLock<Regex> = OnceLock::new();
    static STR_SQ: OnceLock<Regex> = OnceLock::new();
    static PATH_UNIX: OnceLock<Regex> = OnceLock::new();
    static HEX0X: OnceLock<Regex> = OnceLock::new();
    static HEX: OnceLock<Regex> = OnceLock::new();
    static NUM: OnceLock<Regex> = OnceLock::new();

    // Leak-redact first: user paths (spaces, end of text) and IPs/emails never reach a template.
    let msg = crate::leak::redact_leaks(msg).0;
    let s = re(
        &GUID,
        r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b",
    )
    .replace_all(&msg, "<guid>");
    let s = re(&STR_DQ, r#""[^"]*"|`[^`]*`"#).replace_all(&s, "<str>");
    // A single quote only opens a string after whitespace or punctuation (not in "can't").
    let s = re(&STR_SQ, r"(^|[\s(\[=:,])'[^']*'").replace_all(&s, "${1}<str>");
    let s = replace_paths(&s);
    let s = re(&PATH_UNIX, r"(^|[\s(=:,])/[\w.\-]+(?:/[\w.\-]+)+").replace_all(&s, "${1}<path>");
    let s = re(&HEX0X, r"\b0[xX][0-9a-fA-F]+\b").replace_all(&s, "<hex>");
    let s = re(&HEX, r"\b[0-9a-fA-F]{8,}\b").replace_all(&s, |c: &regex::Captures<'_>| {
        let t = &c[0];
        if t.bytes().any(|b| b.is_ascii_digit()) && t.bytes().any(|b| b.is_ascii_alphabetic()) {
            "<hex>".to_string()
        } else {
            t.to_string()
        }
    });
    // Numbers, optionally glued to a unit; not part of a word or a longer dotted number.
    let s = re(&NUM, r"(?i)(^|[^\w.])\d+(?:\.\d+)*(?:ms|us|ns|fps|hz|[kmg]b|s)?\b")
        .replace_all(&s, "${1}<n>");
    s.into_owned()
}

/// Buckets the actual/target fps ratio: ok (>= 0.8), 50-80, 25-50, <25.
/// Non-finite input (or a non-positive target) is `Ok`: no evidence of a problem.
pub fn fps_bucket(actual: f64, target: f64) -> FpsBucket {
    if !actual.is_finite() || !target.is_finite() || target <= 0.0 {
        return FpsBucket::Ok;
    }
    const EPS: f64 = 1e-9;
    let r = actual / target;
    if r >= 0.8 - EPS {
        FpsBucket::Ok
    } else if r >= 0.5 - EPS {
        FpsBucket::B50_80
    } else if r >= 0.25 - EPS {
        FpsBucket::B25_50
    } else {
        FpsBucket::Lt25
    }
}

fn trigger_str(t: TriggerKind) -> &'static str {
    match t {
        TriggerKind::LowFps => "low_fps",
        TriggerKind::Stalls => "stalls",
        TriggerKind::RestartStorm => "restart_storm",
        TriggerKind::Crash => "crash",
        TriggerKind::SaveFailed => "save_failed",
        TriggerKind::RepeatedFailure => "repeated_failure",
        TriggerKind::Manual => "manual",
    }
}

fn bucket_str(b: FpsBucket) -> &'static str {
    match b {
        FpsBucket::Ok => "ok",
        FpsBucket::B50_80 => "50_80",
        FpsBucket::B25_50 => "25_50",
        FpsBucket::Lt25 => "lt25",
    }
}

fn vendor_str(v: GpuVendor) -> &'static str {
    match v {
        GpuVendor::Nvidia => "nvidia",
        GpuVendor::Amd => "amd",
        GpuVendor::Intel => "intel",
        GpuVendor::Other => "other",
    }
}

/// `"v<FINGERPRINT_VERSION>:" + hex(sha256(canonical json))`.
///
/// The canonical JSON is built here with fixed key names in sorted order and fixed enum
/// spellings, independent of serde derives and field order. `encoder` and `capture_source`
/// are trimmed and lowercased; an empty or blank `error_template` equals `None`.
/// Changing any of this changes every fingerprint: bump `FINGERPRINT_VERSION`.
pub fn fingerprint(i: &FingerprintInputs) -> String {
    let norm = |s: &str| s.trim().to_lowercase();
    let template = i.error_template.as_deref().map(str::trim).filter(|t| !t.is_empty());
    let mut m: BTreeMap<&str, Value> = BTreeMap::new();
    m.insert("capture_source", json!(norm(&i.capture_source)));
    m.insert("encoder", json!(norm(&i.encoder)));
    m.insert("error_template", json!(template));
    m.insert("fps_bucket", json!(bucket_str(i.fps_bucket)));
    m.insert("gpu_vendor", json!(vendor_str(i.gpu_vendor)));
    m.insert("hybrid", json!(i.hybrid));
    m.insert("trigger", json!(trigger_str(i.trigger)));
    let canonical = serde_json::to_string(&m).expect("canonical fingerprint json");
    format!("v{}:{}", FINGERPRINT_VERSION, hex::encode(Sha256::digest(canonical.as_bytes())))
}
