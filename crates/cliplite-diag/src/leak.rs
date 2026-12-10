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

/// True when `rest` (the text after an apostrophe) is a possessive `s` ("Smith's clip").
fn possessive_s(rest: &str) -> bool {
    let mut it = rest.chars();
    matches!(it.next(), Some('s' | 'S')) && !it.next().is_some_and(char::is_alphabetic)
}

/// End (byte offset) of the profile-folder name starting at `start`; `start` if there is none.
///
/// If a separator follows within [`MAX_NAME_CHARS`] chars the name runs up to it, spaces
/// included ("John Smith"). Otherwise it runs up to the first line break, quote, closing
/// bracket, `,` `;` tab or `<>|:*?` (capped at [`MAX_NAME_CHARS`]) with trailing spaces
/// trimmed. An apostrophe ends the name only as a possessive (`'s` + non-letter) or, when
/// the path was opened by a single quote (`quoted`), as the closing quote; otherwise it is
/// part of the name ("O'Brien"). Over-redacting trailing words is deliberate: a leaked surname is worse.
fn name_end(s: &str, start: usize, quoted: bool) -> usize {
    for (n, (off, c)) in s[start..].char_indices().enumerate() {
        let i = start + off;
        if sep_at(s, i) > 0 {
            if off > 0 {
                return i;
            }
            break;
        }
        if name_forbidden(c) || n >= MAX_NAME_CHARS {
            break;
        }
    }
    let mut end = start;
    for (n, (off, c)) in s[start..].char_indices().enumerate() {
        let i = start + off;
        if n >= MAX_NAME_CHARS
            || name_forbidden(c)
            || matches!(c, ')' | ']' | ',' | ';' | '\t')
            || (c == '\'' && (quoted || possessive_s(&s[i + 1..])))
            || sep_at(s, i) > 0
        {
            break;
        }
        end = i + c.len_utf8();
    }
    let trimmed = s[start..end].trim_end_matches(' ').len();
    if s[start..start + trimmed].trim().is_empty() {
        start
    } else {
        start + trimmed
    }
}

fn version_keyword_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r#"(?i)(?:\b(?:version|ver|driver|build)\b|_version)(?:\\?")?\s*[:=]?\s*(?:\\?")?$"#).unwrap()
    })
}

/// True when the text just before an IPv4-looking match marks it as a version number:
/// a whole keyword (`version`, `ver`, `driver`, `build`, or a `..._version` key) directly
/// before it with only spaces, `:`, `=` or quotes between, or a `v` glued to the number.
fn version_context(s: &str, start: usize) -> bool {
    let line_start = s[..start].rfind('\n').map_or(0, |i| i + 1);
    let before = &s[line_start..start];
    if let Some(rest) = before.strip_suffix(['v', 'V']) {
        if !rest.chars().next_back().is_some_and(char::is_alphanumeric) {
            return true;
        }
    }
    version_keyword_re().is_match(before)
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
        let end = name_end(s, pre.end(), s[..pre.start()].ends_with('\''));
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

/// Scalar fields we generate ourselves (versions, ids, timestamps) that must survive
/// [`redact_leaks_json`] untouched. Only the string value of the exact key is skipped, and
/// only where we put it, so planting a path anywhere else is still redacted.
const JSON_SKIP_ANYWHERE: &[&str] = &["driver_version", "os_build"];
const JSON_SKIP_TOP_LEVEL: &[&str] = &[
    "app_version",
    "git_sha",
    "install_id",
    "report_local_id",
    "created_at",
    "fingerprint",
    "fingerprint_hash",
];

/// Redacts leaks inside every string of a JSON document, in place; returns the number of
/// replacements. Keys are never rewritten. Every string is walked (`system`,
/// `fingerprint_inputs`, `trigger.detail`, `note`, `settings`, `health` ...) except the
/// scalar fields above; numbers (such as `health[*].t`) are never touched, but a *string* in
/// any of those places is walked.
///
/// `manifest.json` must go through this function, never through [`redact_leaks`]: the plain
/// text redactor cannot tell a 4-part driver version from an IPv4 address in free-form text.
pub fn redact_leaks_json(value: &mut serde_json::Value) -> usize {
    use serde_json::Value;
    // The root object's keys have depth 0.
    fn walk(v: &mut Value, depth: usize) -> usize {
        match v {
            Value::String(s) => {
                let (out, n) = redact_leaks(s);
                if n > 0 {
                    *s = out;
                }
                n
            }
            Value::Array(a) => a.iter_mut().map(|x| walk(x, depth + 1)).sum(),
            Value::Object(m) => {
                let mut total = 0;
                for (k, x) in m.iter_mut() {
                    let is_str = x.is_string();
                    let skip = is_str
                        && (JSON_SKIP_ANYWHERE.contains(&k.as_str())
                            || (depth == 0 && JSON_SKIP_TOP_LEVEL.contains(&k.as_str())));
                    if !skip {
                        total += walk(x, depth + 1);
                    }
                }
                total
            }
            _ => 0,
        }
    }
    walk(value, 0)
}
