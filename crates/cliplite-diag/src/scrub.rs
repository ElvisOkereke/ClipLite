//! Exact-value scrubber. On the PC we know the real user name, home path,
//! machine name and audio device names, so we replace those exact strings
//! (case-insensitively, in every spelling they plausibly take in logs) and then
//! run the generic patterns from [`crate::leak`] as a safety net.

use crate::leak::redact_leaks;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

#[derive(Debug, Clone, Default)]
pub struct KnownSecrets {
    pub user_name: String,
    pub home_dir: String,
    /// 8.3 form of the home directory, e.g. `C:\Users\JANEQD~1`.
    pub home_dir_short: String,
    pub machine_name: String,
    /// Audio devices; replaced with `<mic-N>` / `<speaker-N>` (numbered per kind, from 1).
    pub audio_devices: Vec<AudioDevice>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioKind {
    Mic,
    Speaker,
}

#[derive(Debug, Clone)]
pub struct AudioDevice {
    pub name: String,
    pub kind: AudioKind,
}

pub struct Scrubber {
    /// None when there is nothing known to replace.
    re: Option<Regex>,
    /// Lowercased variant -> (placeholder, is_path). Non-path values only match whole words.
    map: HashMap<String, (String, bool)>,
}

fn pct_encode(s: &str, keep: &dyn Fn(u8) -> bool) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for &b in s.as_bytes() {
        if keep(b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

/// `\uXXXX`-escapes every non-ASCII char, as some JSON writers do.
fn json_ascii(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for u in c.encode_utf16(&mut buf) {
                let _ = write!(out, "\\u{u:04x}");
            }
        }
    }
    out
}

fn is_sep(c: char) -> bool {
    c == '\\' || c == '/'
}

/// Every spelling of `value` worth replacing.
fn variants(value: &str, is_path: bool) -> Vec<String> {
    let value = if is_path { value.trim_end_matches(is_sep) } else { value };
    let mut forms: Vec<String> = vec![value.to_string()];
    if is_path {
        let fwd = value.replace('\\', "/");
        let back = value.replace('/', "\\");
        forms.push(back.replace('\\', "\\\\")); // JSON-escaped
        forms.push(fwd);
        forms.push(back);
    }
    let mut out: Vec<String> = Vec::new();
    for f in forms {
        out.push(pct_encode(&f, &|b| b.is_ascii() && !matches!(b, b' ' | b'%' | b'"' | b'#' | b'<' | b'>')));
        out.push(pct_encode(&f, &unreserved));
        out.push(pct_encode(&f, &|b| unreserved(b) || b == b'/'));
        out.push(f.replace(' ', "+"));
        out.push(json_ascii(&f));
        out.push(f);
    }
    out
}

fn last_component(path: &str) -> &str {
    path.trim_end_matches(is_sep).rsplit(is_sep).next().unwrap_or("")
}

/// Text inside the last parentheses of a device name (`Microphone (Fancy USB Mic)` ->
/// `Fancy USB Mic`), and that text without a leading `2- ` duplicate-device prefix.
/// Windows shows the inner part on its own in some places. Very short text is ignored
/// (it would hit ordinary words).
fn inner_device_names(name: &str) -> Vec<String> {
    let (Some(open), Some(close)) = (name.rfind('('), name.rfind(')')) else {
        return Vec::new();
    };
    if close <= open {
        return Vec::new();
    }
    let inner = name[open + 1..close].trim();
    let digits = inner.len() - inner.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let stripped = match inner[digits..].strip_prefix('-') {
        Some(rest) if digits > 0 => rest.trim(),
        _ => inner,
    };
    [inner, stripped]
        .into_iter()
        .filter(|t| t.chars().count() >= 4)
        .map(str::to_string)
        .collect()
}

impl Scrubber {
    pub fn new(known: KnownSecrets) -> Self {
        // (value, is_path, placeholder), in priority order for equal spellings.
        let mut items: Vec<(String, bool, String)> = Vec::new();
        for home in [&known.home_dir, &known.home_dir_short] {
            items.push((home.clone(), true, "<home>".into()));
        }
        items.push((known.user_name.clone(), false, "<user>".into()));
        // The profile folder name can differ from the account name (and 8.3 names do).
        for home in [&known.home_dir, &known.home_dir_short] {
            items.push((last_component(home).to_string(), false, "<user>".into()));
        }
        items.push((known.machine_name.clone(), false, "<machine>".into()));
        let (mut mics, mut speakers) = (0, 0);
        for dev in &known.audio_devices {
            let placeholder = match dev.kind {
                AudioKind::Mic => {
                    mics += 1;
                    format!("<mic-{mics}>")
                }
                AudioKind::Speaker => {
                    speakers += 1;
                    format!("<speaker-{speakers}>")
                }
            };
            items.push((dev.name.clone(), false, placeholder.clone()));
            for inner in inner_device_names(&dev.name) {
                items.push((inner, false, placeholder.clone()));
            }
        }

        let mut seen: HashSet<String> = HashSet::new();
        let mut entries: Vec<(String, String, bool)> = Vec::new();
        for (value, is_path, placeholder) in items {
            if value.trim().is_empty() {
                continue;
            }
            for v in variants(&value, is_path) {
                if v.trim().is_empty() {
                    continue;
                }
                if seen.insert(v.to_lowercase()) {
                    entries.push((v, placeholder.clone(), is_path));
                }
            }
        }
        // Longest first: the regex alternation is leftmost-first, so a home path
        // wins over the user name it contains.
        entries.sort_by(|a, b| b.0.chars().count().cmp(&a.0.chars().count()));

        if entries.is_empty() {
            return Scrubber { re: None, map: HashMap::new() };
        }
        let pattern = format!(
            "(?i){}",
            entries.iter().map(|(v, _, _)| regex::escape(v)).collect::<Vec<_>>().join("|")
        );
        let re = Regex::new(&pattern).expect("escaped literals form a valid regex");
        let map = entries.into_iter().map(|(v, p, path)| (v.to_lowercase(), (p, path))).collect();
        Scrubber { re: Some(re), map }
    }

    pub fn scrub(&self, s: &str) -> String {
        let replaced = match &self.re {
            Some(re) => re
                .replace_all(s, |c: &regex::Captures<'_>| {
                    let m = c.get(0).unwrap();
                    match self.map.get(&m.as_str().to_lowercase()) {
                        Some((placeholder, is_path)) => {
                            // Names and devices only match as whole words ("Al" is not "Allocation").
                            let glued = !*is_path
                                && (s[..m.start()].chars().next_back().is_some_and(char::is_alphanumeric)
                                    || s[m.end()..].chars().next().is_some_and(char::is_alphanumeric));
                            if glued {
                                m.as_str().to_string()
                            } else {
                                placeholder.clone()
                            }
                        }
                        None => "<redacted>".to_string(),
                    }
                })
                .into_owned(),
            None => s.to_string(),
        };
        redact_leaks(&replaced).0
    }
}
