//! Regression tests for review fix round 3 (synthetic names only).
use cliplite_diag::*;

// ---- 1: case-folding mismatches fail closed ----------------------------------------------------

fn user(name: &str) -> Scrubber {
    Scrubber::new(KnownSecrets { user_name: name.into(), ..Default::default() })
}

#[test]
fn scrub_greek_final_sigma_in_any_spelling() {
    let s = user("ΟΔΥΣΣΕΥΣ");
    for text in ["οδυσσευς", "οδυσσευσ", "ΟΔΥΣΣΕΥΣ", "Οδυσσευς"] {
        let out = s.scrub(&format!("hello {text} bye"));
        assert_eq!(out, "hello <user> bye", "{text}");
    }
}

#[test]
fn scrub_special_case_folding_never_leaks() {
    assert_eq!(user("Straẞe").scrub("a STRAßE b straße c Straẞe"), "a <user> b <user> c <user>");
    assert_eq!(user("İstanbul").scrub("x İSTANBUL y İstanbul"), "x <user> y <user>");
    // Long s folds to `s` in the regex but not in lowercase: must still be redacted.
    let out = user("Rosa Parker").scrub("who ROſA PARKER");
    assert!(!out.contains("PARKER"), "{out}");
    let out = user("Rosa").scrub("hi ROſA.");
    assert!(!out.contains("RO"), "{out}");
}

// ---- 2: apostrophes inside names -----------------------------------------------------------------

#[test]
fn leak_apostrophe_in_name() {
    for p in [
        r"saved to C:\Users\Conan O'Brien",
        r#"{"home":"C:\\Users\\Conan O'Brien"}"#,
        r"C:\Users\Conan O'Brien, retrying",
    ] {
        let (out, n) = redact_leaks(p);
        assert_eq!(n, 1, "{p}");
        assert!(!out.contains("Brien") && !out.contains("Conan"), "{p} -> {out}");
    }
    assert_eq!(redact_leaks(r"'C:\Users\John Smith'").0, r"'C:\Users\<user>'");
    assert_eq!(redact_leaks(r"C:\Users\John Smith's clip.mp4").0, r"C:\Users\<user>'s clip.mp4");
    assert_eq!(redact_leaks(r"C:\Users\John Smith's").0, r"C:\Users\<user>'s");
}

// ---- 3: health t -----------------------------------------------------------------------------------

#[test]
fn redact_json_walks_string_health_t() {
    let mut v = serde_json::json!({"health": [{"t": 5}, {"t": "C:\\Users\\Bob\\x"}]});
    assert_eq!(redact_leaks_json(&mut v), 1);
    assert_eq!(v["health"][0]["t"], 5);
    assert!(!v.to_string().contains("Bob"), "{v}");
}

// ---- 4: escaped quotes in version context --------------------------------------------------------

#[test]
fn leak_version_in_escaped_json_text() {
    let ok = r#"{\"driver_version\":\"27.20.100.9\"}"#;
    assert!(find_leaks(ok).is_empty(), "{:?}", find_leaks(ok));
    let ip = r#"{\"ip\":\"192.168.1.1\"}"#;
    assert_eq!(find_leaks(ip).len(), 1);
    assert_eq!(redact_leaks(ip).0, r#"{\"ip\":\"<ip>\"}"#);
}
