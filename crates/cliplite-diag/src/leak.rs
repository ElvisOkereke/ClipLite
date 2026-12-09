//! Generic leak patterns, used both by the client scrubber (after exact-value
//! replacement) and by the server's second-line-of-defence scan.
//!
//! Placeholders (`<user>`, `<home>`, ...) are never reported: the user-path
//! pattern requires at least one character that is not `<` or `>` after
//! `Users\`, so `C:\Users\<user>` cannot match (the Rust `regex` crate has no
//! look-around, hence no `(?!<user>)`).

use regex::Regex;
use std::net::Ipv6Addr;
use std::ops::Range;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeakKind {
    UserPath,
    Email,
    Ipv4,
    Ipv6,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leak {
    pub kind: LeakKind,
    pub span: Range<usize>,
}

/// Profile folders that are not a person's name.
const SHARED_PROFILES: &[&str] =
    &["public", "default", "all", "defaultuser0", "all users", "default user"];

/// Longest profile-folder name (in chars) that may run through spaces up to a separator.
const MAX_NAME_CHARS: usize = 64;

/// Matches the part of a user path *before* the profile folder name:
/// `C:\Users\`, `C:/Users/`, `C:\\Users\\` (JSON), `C%3A%5CUsers%5C`, `\\?\C:\Users\`,
/// `\\?\UNC\srv\share\Users\` and the legacy `C:\Documents and Settings\`.
/// The name itself is measured in code ([`name_end`]) because it may contain spaces and the
/// `regex` crate has no look-ahead.
fn user_prefix_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(
            r#"(?i)(?:[A-Za-z](?::|%3A)|\\\\\?\\UNC\\[^\\/\s"<>]+\\[^\\/\s"<>]+)(?:[\\/]|%5C|%2F)+(?:Users|Documents and Settings)(?:[\\/]|%5C|%2F)+"#,
        )
        .unwrap()
    })
}

/// Length in bytes of a path separator at byte `i` (`\`, `/`, `%5C`, `%2F`), or 0.
fn sep_at(s: &str, i: usize) -> usize {
    let b = s.as_bytes();
    match b[i] {
        b'\\' | b'/' => 1,
        b'%' if i + 2 < b.len() => {
            let t = [b[i + 1].to_ascii_uppercase(), b[i + 2].to_ascii_uppercase()];
            if t == *b"5C" || t == *b"2F" {
                3
            } else {
                0
            }
        }
        _ => 0,
    }
}

fn name_forbidden(c: char) -> bool {
    matches!(c, '\r' | '\n' | '"' | '<' | '>' | ':' | '*' | '?' | '|')
}

/// End (byte offset) of the profile-folder name starting at `start`; `start` if there is none.
/// If a separator follows within [`MAX_NAME_CHARS`] chars the name runs up to it, spaces
/// included ("John Smith"); otherwise it stops at whitespace.
fn name_end(s: &str, start: usize) -> usize {
    for (n, (off, c)) in s[start..].char_indices().enumerate() {
        let i = start + off;
        if sep_at(s, i) > 0 {
            if off > 0 && !s[start..].starts_with(char::is_whitespace) {
                return i;
            }
            break;
        }
        if name_forbidden(c) || n >= MAX_NAME_CHARS {
            break;
        }
    }
    let mut end = start;
    for (off, c) in s[start..].char_indices() {
        let i = start + off;
        if c.is_whitespace() || name_forbidden(c) || sep_at(s, i) > 0 {
            break;
        }
        end = i + c.len_utf8();
    }
    end
}

/// True when the text just before an IPv4-looking match says it is a version number.
fn version_context(s: &str, start: usize) -> bool {
    let line_start = s[..start].rfind('\n').map_or(0, |i| i + 1);
    let from = s[..start]
        .char_indices()
        .rev()
        .nth(23)
        .map_or(0, |(i, _)| i)
        .max(line_start);
    let window = s[from..start].to_ascii_lowercase();
    window.contains("version")
        || window
            .split(|c: char| !c.is_ascii_alphabetic())
            .any(|t| matches!(t, "ver" | "driver" | "build" | "v"))
}

fn email_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"[A-Za-z0-9._%+\-]+@[A-Za-z0-9\-]+(?:\.[A-Za-z0-9\-]+)*\.[A-Za-z]{2,}").unwrap()
    })
}

fn ipv4_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(
            r"\b(?:(?:25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])\.){3}(?:25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])\b",
        )
        .unwrap()
    })
}

struct Hit {
    leak: Leak,
    replacement: String,
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn scan(s: &str) -> Vec<Hit> {
    let mut hits: Vec<Hit> = Vec::new();

    for pre in user_prefix_re().find_iter(s) {
        let end = name_end(s, pre.end());
        let name = s[pre.end()..end].trim().to_ascii_lowercase();
        if name.is_empty() || SHARED_PROFILES.contains(&name.as_str()) {
            continue;
        }
        hits.push(Hit {
            leak: Leak { kind: LeakKind::UserPath, span: pre.start()..end },
            replacement: format!("{}<user>", pre.as_str()),
        });
    }

    for m in email_re().find_iter(s) {
        hits.push(Hit {
            leak: Leak { kind: LeakKind::Email, span: m.range() },
            replacement: "<email>".into(),
        });
    }

    let bytes = s.as_bytes();
    for m in ipv4_re().find_iter(s) {
        // Part of a longer dotted number (version string)? Not an address.
        let (a, b) = (m.start(), m.end());
        let after_dotted = b + 1 < bytes.len() && bytes[b] == b'.' && bytes[b + 1].is_ascii_digit();
        let before_dotted = a >= 2 && bytes[a - 1] == b'.' && bytes[a - 2].is_ascii_digit();
        if after_dotted || before_dotted || version_context(s, a) {
            continue;
        }
        // `{1.2.3.4}` is a version-like token, not an address.
        if s[..a].trim_end_matches(' ').ends_with('{') && s[b..].trim_start_matches(' ').starts_with('}') {
            continue;
        }
        hits.push(Hit {
            leak: Leak { kind: LeakKind::Ipv4, span: m.range() },
            replacement: "<ip>".into(),
        });
    }

    // IPv6: take maximal runs of [0-9A-Fa-f:.] that are not glued to word
    // characters, and validate them with the std parser.
    let is_run = |b: u8| b.is_ascii_hexdigit() || b == b':' || b == b'.';
    let mut i = 0;
    while i < bytes.len() {
        if !is_run(bytes[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && is_run(bytes[i]) {
            i += 1;
        }
        let end = i;
        if start > 0 && is_word(bytes[start - 1]) {
            continue;
        }
        if end < bytes.len() && is_word(bytes[end]) {
            continue;
        }
        let run = &s[start..end];
        let candidates = [run, run.trim_end_matches('.'), run.trim_end_matches('.').trim_end_matches(':')];
        for cand in candidates {
            if cand.matches(':').count() >= 2
                && cand.bytes().any(|b| b.is_ascii_hexdigit())
                && cand.parse::<Ipv6Addr>().is_ok()
            {
                hits.push(Hit {
                    leak: Leak { kind: LeakKind::Ipv6, span: start..start + cand.len() },
                    replacement: "<ip>".into(),
                });
                break;
            }
        }
    }

    // Order by position and drop overlaps (e.g. an IPv4 inside an IPv6).
    hits.sort_by(|x, y| {
        x.leak.span.start.cmp(&y.leak.span.start).then(y.leak.span.end.cmp(&x.leak.span.end))
    });
    let mut out: Vec<Hit> = Vec::with_capacity(hits.len());
    for h in hits {
        if let Some(last) = out.last() {
            if h.leak.span.start < last.leak.span.end {
                continue;
            }
        }
        out.push(h);
    }
    out
}

/// Finds personal data that no placeholder covers, in position order.
pub fn find_leaks(s: &str) -> Vec<Leak> {
    scan(s).into_iter().map(|h| h.leak).collect()
}

/// Replaces every leak with a placeholder; returns the new text and the number of replacements.
pub fn redact_leaks(s: &str) -> (String, usize) {
    let hits = scan(s);
    if hits.is_empty() {
        return (s.to_string(), 0);
    }
    let mut out = String::with_capacity(s.len());
    let mut pos = 0;
    for h in &hits {
        out.push_str(&s[pos..h.leak.span.start]);
        out.push_str(&h.replacement);
        pos = h.leak.span.end;
    }
    out.push_str(&s[pos..]);
    (out, hits.len())
}

/// Top-level manifest keys that are structured data we generate ourselves (versions,
/// hashes, ids, numbers); never rewritten by [`redact_leaks_json`].
const JSON_SKIP_TOP_LEVEL: &[&str] = &[
    "system",
    "app_version",
    "git_sha",
    "fingerprint_inputs",
    "health",
    "clip_timing",
    "install_id",
    "report_local_id",
    "created_at",
];

/// Keys skipped at any depth: dotted versions that look like IPv4 addresses.
const JSON_SKIP_ANYWHERE: &[&str] = &["driver_version", "os_build"];

/// Redacts leaks inside every string of a JSON document, in place; returns the number of
/// replacements. Keys are never rewritten. Skips `driver_version` / `os_build` anywhere and
/// the structured top-level manifest keys listed in `JSON_SKIP_TOP_LEVEL`. Walks `note`,
/// `trigger.detail` and `settings`.
///
/// `manifest.json` must go through this function, never through [`redact_leaks`]: the plain
/// text redactor cannot tell a 4-part driver version from an IPv4 address in free-form text.
pub fn redact_leaks_json(value: &mut serde_json::Value) -> usize {
    fn walk(v: &mut serde_json::Value, top: bool) -> usize {
        match v {
            serde_json::Value::String(s) => {
                let (out, n) = redact_leaks(s);
                if n > 0 {
                    *s = out;
                }
                n
            }
            serde_json::Value::Array(a) => a.iter_mut().map(|x| walk(x, false)).sum(),
            serde_json::Value::Object(m) => m
                .iter_mut()
                .filter(|(k, _)| {
                    !JSON_SKIP_ANYWHERE.contains(&k.as_str())
                        && !(top && JSON_SKIP_TOP_LEVEL.contains(&k.as_str()))
                })
                .map(|(_, x)| walk(x, false))
                .sum(),
            _ => 0,
        }
    }
    walk(value, true)
}
