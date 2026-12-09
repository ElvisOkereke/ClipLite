use crate::schema::{GpuVendor, TriggerKind};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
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

/// Normalises an error message so that equal failures group together:
/// quoted strings, paths, hex and numbers become `<str>`, `<path>`, `<hex>`, `<n>`.
pub fn error_template(msg: &str) -> String {
    static STR_DQ: OnceLock<Regex> = OnceLock::new();
    static STR_SQ: OnceLock<Regex> = OnceLock::new();
    static PATH_WIN: OnceLock<Regex> = OnceLock::new();
    static PATH_UNIX: OnceLock<Regex> = OnceLock::new();
    static HEX: OnceLock<Regex> = OnceLock::new();
    static NUM: OnceLock<Regex> = OnceLock::new();

    let s = re(&STR_DQ, r#""[^"]*"|`[^`]*`"#).replace_all(msg, "<str>");
    // A single quote only opens a string after whitespace or punctuation (not in "can't").
    let s = re(&STR_SQ, r"(^|[\s(\[=:,])'[^']*'").replace_all(&s, "${1}<str>");
    let s = re(
        &PATH_WIN,
        r#"(?:\\\\\?\\)?[A-Za-z]:[\\/][^\s"'<>|*?]*[^\s"'<>|*?.,;:)\]]|\\\\[A-Za-z0-9_.$-]+\\[^\s"'<>|*?]*[^\s"'<>|*?.,;:)\]]"#,
    )
    .replace_all(&s, "<path>");
    let s = re(&PATH_UNIX, r"(^|[\s(=:,])/[\w.\-]+(?:/[\w.\-]+)+").replace_all(&s, "${1}<path>");
    let s = re(&HEX, r"\b0[xX][0-9a-fA-F]+\b").replace_all(&s, "<hex>");
    let s = re(&NUM, r"\b\d+(?:\.\d+)*\b").replace_all(&s, "<n>");
    s.into_owned()
}

/// Buckets the actual/target fps ratio: ok (>= 0.8), 50-80, 25-50, <25.
pub fn fps_bucket(actual: f64, target: f64) -> FpsBucket {
    if !(target > 0.0) {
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

/// `"v<FINGERPRINT_VERSION>:" + hex(sha256(canonical json of the inputs))`.
/// Field order is the struct's declaration order, so the JSON is canonical.
pub fn fingerprint(i: &FingerprintInputs) -> String {
    let json = serde_json::to_vec(i).expect("fingerprint inputs serialize");
    format!("v{}:{}", FINGERPRINT_VERSION, hex::encode(Sha256::digest(&json)))
}
