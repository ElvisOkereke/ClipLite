//! Regression tests for review fix round 2 (synthetic names only).
use cliplite_diag::*;

// ---- A: surname leak when no separator follows the name --------------------------------------

#[test]
fn leak_name_without_trailing_separator_is_fully_redacted() {
    let cases: Vec<(&str, &str)> = vec![
        ("end of text", r"saved to C:\Users\John Smith"),
        ("json", r#"{"home":"C:\\Users\\John Smith"}"#),
        ("paren", r"(C:\Users\John Smith)"),
        ("bracket", r"[C:\Users\John Smith]"),
        ("single quote", r"'C:\Users\John Smith'"),
        ("comma", r"C:\Users\John Smith, retrying"),
        ("semicolon", r"C:\Users\John Smith; retrying"),
        ("apostrophe-s", r"C:\Users\John Smith's clip.mp4"),
        ("tab", "C:\\Users\\Mary Ann\tfoo"),
        ("newline", "C:\\Users\\John Smith\nnext line"),
        ("colon", r"open C:\Users\John Smith: access denied"),
        ("pipe", r"C:\Users\John Smith|x"),
        ("angle", r"C:\Users\John Smith>x"),
        ("leading space", r"C:\Users\ John Smith\x"),
    ];
    for (what, p) in cases {
        let (out, n) = redact_leaks(p);
        assert_eq!(n, 1, "{what}: {p}");
        for part in ["Smith", "John", "Ann"] {
            assert!(!out.contains(part), "{what}: {p} -> {out}");
        }
    }
    // The tail after the terminator is kept.
    assert_eq!(redact_leaks(r"C:\Users\John Smith, retrying").0, r"C:\Users\<user>, retrying");
    assert_eq!(redact_leaks("C:\\Users\\John Smith\nnext").0, "C:\\Users\\<user>\nnext");
}

// ---- B: version context is a whole keyword right before the number ----------------------------

#[test]
fn leak_version_context_is_strict() {
    assert_eq!(redact_leaks("conversion from 192.168.1.20").0, "conversion from <ip>");
    assert_eq!(redact_leaks("subversion 10.1.2.3").0, "subversion <ip>");
    assert_eq!(redact_leaks("peer v 8.8.8.8").0, "peer v <ip>");
    assert_eq!(redact_leaks("id {1.2.3.4}").0, "id {<ip>}");
    for s in [
        "driver 27.20.100.9",
        "driver=27.20.100.9",
        "v1.0.0.1",
        "version: 1.0.0.1",
        "Version 1.0.0.1",
        r#""driver_version":"27.20.100.9""#,
        r#""version":"1.0.0.1""#,
        "build 12.0.0.1 ok",
    ] {
        assert!(find_leaks(s).is_empty(), "{s}: {:?}", find_leaks(s));
    }
}

// ---- C: JSON redaction only skips specific scalar fields ---------------------------------------

#[test]
fn redact_json_walks_system_and_fingerprint_strings() {
    let mut v = serde_json::json!({
        "app_version": "1.0.0.1", "git_sha": "abc", "install_id": "i", "report_local_id": "r",
        "created_at": "2026-01-01T00:00:00Z",
        "system": {
            "cpu": "Test CPU at C:\\Users\\John Smith\\x",
            "os_build": "10.0.19045.1",
            "gpus": [{"name": "Test GPU", "driver_version": "27.20.100.9"}]
        },
        "fingerprint_inputs": {"error_template": "failed at C:\\Users\\John Smith\\x", "encoder": "h264_amf"},
        "health": [{"t": 1, "note": "from 10.0.0.1"}],
        "clip_timing": null
    });
    let n = redact_leaks_json(&mut v);
    assert_eq!(n, 3, "{v}");
    assert!(!v.to_string().contains("Smith"), "{v}");
    assert_eq!(v["system"]["gpus"][0]["driver_version"], "27.20.100.9");
    assert_eq!(v["system"]["os_build"], "10.0.19045.1");
    assert_eq!(v["app_version"], "1.0.0.1");
    assert_eq!(v["health"][0]["note"], "from <ip>");
}

// ---- D: error_template at end of text ------------------------------------------------------------

#[test]
fn error_template_user_path_at_end_of_text() {
    for m in [
        r"failed at C:\Users\John Smith",
        r"open C:\Users\John Smith: access denied",
        r"open C:\Users\John Smith, retrying",
    ] {
        let t = error_template(m);
        assert!(!t.contains("Smith") && !t.contains("John"), "{m} -> {t}");
    }
    assert_eq!(error_template(r"failed at C:\Users\John Smith"), "failed at <path>");
}

// ---- E: whole-word check only for short ASCII values ---------------------------------------------

#[test]
fn scrub_long_and_non_ascii_values_are_always_redacted() {
    let s = Scrubber::new(KnownSecrets { user_name: "山田太郎".into(), ..Default::default() });
    assert_eq!(s.scrub("こんにちは山田太郎さん"), "こんにちは<user>さん");

    let s = Scrubber::new(KnownSecrets {
        machine_name: "TEST-PC-01".into(),
        user_name: "Jane Q Doe".into(),
        ..Default::default()
    });
    assert_eq!(s.scrub("xTEST-PC-01y"), "x<machine>y");
    assert_eq!(s.scrub("Jane Q Does"), "<user>s");
}

#[test]
fn scrub_rejected_glued_match_still_redacts_shorter_value() {
    let s = Scrubber::new(KnownSecrets {
        user_name: "Bob".into(),
        machine_name: "Bob-PC".into(),
        ..Default::default()
    });
    let out = s.scrub("Bob-PCs and Bob-PC2 and Bob");
    assert!(!out.contains("Bob"), "{out}");
    assert_eq!(s.scrub("Bobby"), "Bobby");

    // Short names keep the whole-word rule.
    let s = Scrubber::new(KnownSecrets {
        user_name: "Al".into(),
        machine_name: "PC".into(),
        ..Default::default()
    });
    let plain = "Allocation failed on PCIe, final result";
    assert_eq!(s.scrub(plain), plain);

    // A short value inside a rejected longer-but-short match: user "Bo", machine "Bo1".
    let s = Scrubber::new(KnownSecrets {
        user_name: "Bo".into(),
        machine_name: "Bo1".into(),
        ..Default::default()
    });
    assert_eq!(s.scrub("Bo1x"), "Bo1x");
    assert_eq!(s.scrub("Bo-1"), "<user>-1");
}

// ---- minor: clip_timing unwrap relative to the running maximum -------------------------------------

#[test]
fn clip_timing_reordered_frame_across_wrap() {
    let wrap = 1i64 << 33;
    let ct = clip_timing(&[wrap - 100, 50, wrap - 50, 200], 60.0);
    assert!(ct.span_s < 1.0, "{}", ct.span_s);
    assert!((ct.span_s - 300.0 / 90_000.0).abs() < 1e-9, "{}", ct.span_s);
}
