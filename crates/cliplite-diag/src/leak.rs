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
const SHARED_PROFILES: &[&str] = &["public", "default", "all", "defaultuser0"];

fn user_path_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        // Also covers `\\?\C:\Users\x`, `C:/Users/x` and JSON-escaped `C:\\Users\\x`.
        Regex::new(r#"(?i)(?P<pre>[A-Za-z]:[\\/]+Users[\\/]+)(?P<name>[^\\/<>\s"]+)"#).unwrap()
    })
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

    for c in user_path_re().captures_iter(s) {
        let name = &c["name"];
        if SHARED_PROFILES.contains(&name.to_ascii_lowercase().as_str()) {
            continue;
        }
        let whole = c.get(0).unwrap();
        hits.push(Hit {
            leak: Leak { kind: LeakKind::UserPath, span: whole.range() },
            replacement: format!("{}<user>", &c["pre"]),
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
        if after_dotted || before_dotted {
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
