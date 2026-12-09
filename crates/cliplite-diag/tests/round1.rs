//! Regression tests for review fix round 1 (synthetic names only).
use cliplite_diag::*;

fn known() -> KnownSecrets {
    KnownSecrets {
        user_name: "Jane Q Doe".into(),
        home_dir: r"C:\Users\Jane Q Doe".into(),
        home_dir_short: r"C:\Users\JANEQD~1".into(),
        machine_name: "TEST-PC-01".into(),
        audio_devices: vec![],
    }
}

// ---- 1: spaced unknown names in the generic net -------------------------------------------

#[test]
fn leak_spaced_unknown_name_fully_redacted() {
    for p in [
        r"x C:\Users\John Smith\Videos y",
        "x C:/Users/John Smith/Videos y",
        r"x C:\\Users\\John Smith\\Videos y",
        "x C:%5CUsers%5CJohn Smith%5CVideos y",
        "x C:%5cUsers%5cJohn Smith%5cVideos y",
        "x C%3A%2FUsers%2FJohn Smith%2FVideos y",
        r#"{"p":"C:\\Users\\John Smith\\Videos"}"#,
        r"x \\?\C:\Users\John Smith\Videos y",
    ] {
        let (out, n) = redact_leaks(p);
        assert_eq!(n, 1, "{p}");
        assert!(!out.contains("Smith") && !out.contains("John"), "{p} -> {out}");
        assert!(find_leaks(&out).is_empty(), "{out}");
    }
}

#[test]
fn leak_shared_profiles_and_legacy_paths() {
    assert!(find_leaks(r"C:\Users\All Users\x").is_empty());
    assert!(find_leaks(r"C:\Users\Default User\x").is_empty());
    assert!(find_leaks(r"C:\Users\Default User").is_empty());
    for p in [
        r"\\?\UNC\srv\share\Users\Bob\x",
        r"C:\Documents and Settings\Bob\x",
    ] {
        let (out, n) = redact_leaks(p);
        assert_eq!(n, 1, "{p}");
        assert!(!out.contains("Bob"), "{out}");
    }
}

// ---- 4: URL-encoded separators --------------------------------------------------------------

#[test]
fn leak_url_encoded_separators() {
    for p in [r"C:%5CUsers%5CBob%5Cx", r"C%3A%5CUsers%5CBob", "C%3a%2fUsers%2fBob%2fx"] {
        assert_eq!(find_leaks(p).len(), 1, "{p}");
        assert!(!redact_leaks(p).0.contains("Bob"), "{p}");
    }
}

// ---- 2b: version numbers are not IPs ---------------------------------------------------------

#[test]
fn leak_version_context_is_not_an_ip() {
    for s in [
        "driver 27.20.100.9",
        "ver 1.0.0.1",
        "version 1.0.0.1",
        "Build: 10.0.19045.1",
        "file version 6.1.7601.17514 ok",
        r#""driver_version":"27.20.100.9""#,
        "app v1.0.0.1",
        "id {1.2.3.4}",
    ] {
        assert!(find_leaks(s).is_empty(), "{s}: {:?}", find_leaks(s));
    }
    assert_eq!(redact_leaks("from 192.168.1.20").0, "from <ip>");
    assert_eq!(redact_leaks("connect 10.0.0.1:8080").0, "connect <ip>:8080");
    assert_eq!(redact_leaks("driver ok\nfrom 192.168.1.20").0, "driver ok\nfrom <ip>");
}

// ---- 3: short names must not mangle words ----------------------------------------------------

#[test]
fn scrub_whole_word_for_non_path_values() {
    let s = Scrubber::new(KnownSecrets {
        user_name: "Al".into(),
        machine_name: "PC".into(),
        ..Default::default()
    });
    let plain = "Allocation failed on PCIe, final result";
    assert_eq!(s.scrub(plain), plain);
    assert_eq!(s.scrub("hi Al."), "hi <user>.");
    assert_eq!(s.scrub("on PC now"), "on <machine> now");

    let s = Scrubber::new(known());
    assert_eq!(s.scrub("Jane Q Doe's clip"), "<user>'s clip");
    assert_eq!(s.scrub(r"\\TEST-PC-01\share"), r"\\<machine>\share");
    assert_eq!(s.scrub("TEST-PC-01.local"), "<machine>.local");
    assert_eq!(s.scrub("xTEST-PC-01"), "xTEST-PC-01");
}

// ---- 6: error_template -----------------------------------------------------------------------

#[test]
fn error_template_guid_units_hex_paths() {
    assert_eq!(error_template("id 123e4567-e89b-12d3-a456-426614174000 bad"), "id <guid> bad");
    assert_eq!(error_template("took 1.5s at 60fps then 20ms"), "took <n> at <n> then <n>");
    assert_eq!(error_template("used 2 GB and 512mb"), "used <n> GB and <n>");
    assert_eq!(error_template("encoder h264_nvenc x264 failed"), "encoder h264_nvenc x264 failed");
    assert_eq!(error_template("handle deadbeef12 lost"), "handle <hex> lost");
    assert_eq!(error_template("word deadbeef ok"), "word deadbeef ok");
    assert_eq!(error_template("after 12345678 ms"), "after <n> ms");
    assert_eq!(error_template(r"open <home>\Videos\a.mp4 failed"), "open <path> failed");
    assert_eq!(error_template(r"open C:\Users\<user>\a.mp4 failed"), "open <path> failed");
    assert_eq!(error_template(r"open \\?\C:\x\y.ts failed"), "open <path> failed");
    assert_eq!(error_template(r"open \\srv\share\a.ts failed"), "open <path> failed");
    let t = error_template(r"failed at C:\Users\John Smith\Videos\a b.mp4");
    assert!(!t.contains("Smith") && !t.contains("a b.mp4"), "{t}");
    assert_eq!(t, "failed at <path>");
    assert_eq!(error_template(r"C:\x\y.mp4 failed with code 5."), "<path> failed with code <n>.");
}

// ---- 7: fingerprint stability ----------------------------------------------------------------

fn fp_inputs() -> FingerprintInputs {
    FingerprintInputs {
        trigger: TriggerKind::LowFps,
        fps_bucket: FpsBucket::B25_50,
        gpu_vendor: GpuVendor::Amd,
        hybrid: true,
        encoder: "h264_amf".into(),
        capture_source: "ddagrab".into(),
        error_template: None,
    }
}

#[test]
fn fingerprint_golden_and_normalized() {
    // sha256 of the canonical JSON
    // {"capture_source":"ddagrab","encoder":"h264_amf","error_template":null,"fps_bucket":"25_50","gpu_vendor":"amd","hybrid":true,"trigger":"low_fps"}
    assert_eq!(
        fingerprint(&fp_inputs()),
        "v1:961cc10d59fc438f6ef4aeb285e146d411656d6d2aee6a684ca93233b3e8b0c7"
    );
    let mut b = fp_inputs();
    b.encoder = "  H264_AMF ".into();
    b.capture_source = "DDAgrab".into();
    b.error_template = Some(String::new());
    assert_eq!(fingerprint(&b), fingerprint(&fp_inputs()));
    b.error_template = Some("x".into());
    assert_ne!(fingerprint(&b), fingerprint(&fp_inputs()));
}

#[test]
fn fps_bucket_non_finite_is_ok() {
    assert_eq!(fps_bucket(f64::NAN, 60.0), FpsBucket::Ok);
    assert_eq!(fps_bucket(30.0, f64::NAN), FpsBucket::Ok);
    assert_eq!(fps_bucket(f64::INFINITY, 60.0), FpsBucket::Ok);
    assert_eq!(fps_bucket(30.0, f64::INFINITY), FpsBucket::Ok);
}

// ---- 8: timing wraparound and duplicates -----------------------------------------------------

#[test]
fn clip_timing_unwraps_33_bit_pts() {
    let wrap = 1i64 << 33;
    let pts = [wrap - 3000, wrap - 1500, 0, 1500, 3000];
    let ct = clip_timing(&pts, 60.0);
    assert!((ct.span_s - 6000.0 / 90_000.0).abs() < 1e-9, "{}", ct.span_s);
    assert!((ct.actual_fps - 60.0).abs() < 1e-6, "{}", ct.actual_fps);
    assert_eq!(ct.gap_histogram, vec![(1, 4)]);
}

#[test]
fn clip_timing_duplicates_use_bucket_zero_and_unique_fps() {
    let ct = clip_timing(&[0, 0, 1500, 1500, 3000], 60.0);
    assert_eq!(ct.frames, 5);
    assert_eq!(ct.gap_histogram, vec![(0, 2), (1, 2)]);
    assert!((ct.actual_fps - 60.0).abs() < 1e-6, "{}", ct.actual_fps);
}

#[test]
fn clip_timing_extreme_values_do_not_overflow() {
    let ct = clip_timing(&[i64::MIN, i64::MAX], 60.0);
    assert_eq!(ct.frames, 2);
    assert!(ct.span_s.is_finite());
}

// ---- 2a: JSON-aware redaction ----------------------------------------------------------------

#[test]
fn redact_json_walks_free_text_and_skips_versioned_fields() {
    let mut v = serde_json::json!({
        "system": {"gpus": [{"driver_version": "27.20.100.9", "name": "x"}], "os_build": "10.0.19045.1"},
        "app_version": "1.0.0.1", "git_sha": "a", "install_id": "i", "report_local_id": "r",
        "created_at": "c",
        "fingerprint_inputs": {"encoder": "from 10.0.0.1"}, "health": [], "clip_timing": null,
        "note": "mail bob@example.com",
        "trigger": {"kind": "manual", "detail": "from 192.168.1.20 at C:\\Users\\Bob\\x"},
        "settings": {"p": "C:\\Users\\John Smith\\Videos", "driver_version": "27.20.100.9", "list": ["10.0.0.1"]}
    });
    let n = redact_leaks_json(&mut v);
    assert_eq!(n, 5, "{v}");
    assert_eq!(v["system"]["gpus"][0]["driver_version"], "27.20.100.9");
    assert_eq!(v["system"]["os_build"], "10.0.19045.1");
    assert_eq!(v["app_version"], "1.0.0.1");
    assert_eq!(v["fingerprint_inputs"]["encoder"], "from 10.0.0.1");
    assert_eq!(v["note"], "mail <email>");
    assert_eq!(v["settings"]["driver_version"], "27.20.100.9");
    assert_eq!(v["settings"]["list"][0], "<ip>");
    assert!(!v.to_string().contains("Bob") && !v.to_string().contains("Smith"), "{v}");

    let mut only = serde_json::json!({"driver_version": "27.20.100.9"});
    assert_eq!(redact_leaks_json(&mut only), 0);
    assert_eq!(only["driver_version"], "27.20.100.9");
}

// ---- 5: audio devices ------------------------------------------------------------------------

fn dev(name: &str, kind: AudioKind) -> AudioDevice {
    AudioDevice { name: name.into(), kind }
}

#[test]
fn scrub_audio_inner_names_and_kinds() {
    let s = Scrubber::new(KnownSecrets {
        audio_devices: vec![
            dev("Microphone (Fancy USB Mic)", AudioKind::Mic),
            dev("Headset Microphone (Other Mic)", AudioKind::Mic),
            dev("Speakers (Fancy DAC)", AudioKind::Speaker),
        ],
        ..Default::default()
    });
    assert_eq!(s.scrub("Microphone (Fancy USB Mic)"), "<mic-1>");
    assert_eq!(s.scrub("Microphone (2- Fancy USB Mic)"), "Microphone (2- <mic-1>)");
    assert_eq!(s.scrub("device Fancy USB Mic ok"), "device <mic-1> ok");
    assert_eq!(s.scrub("Headset Microphone (Other Mic)"), "<mic-2>");
    assert_eq!(s.scrub("Speakers (Fancy DAC)"), "<speaker-1>");
    // kind comes from the caller, not from keywords in the name
    let s = Scrubber::new(KnownSecrets {
        audio_devices: vec![dev("Speaker Thing (ABC Output)", AudioKind::Mic)],
        ..Default::default()
    });
    assert_eq!(s.scrub("Speaker Thing (ABC Output)"), "<mic-1>");
}

#[test]
fn scrub_audio_numbered_inner_text() {
    let s = Scrubber::new(KnownSecrets {
        audio_devices: vec![dev("Microphone (2- Fancy USB Mic)", AudioKind::Mic)],
        ..Default::default()
    });
    assert_eq!(s.scrub("Microphone (2- Fancy USB Mic)"), "<mic-1>");
    assert_eq!(s.scrub("Microphone (Fancy USB Mic)"), "Microphone (<mic-1>)");
    assert_eq!(s.scrub("x Fancy USB Mic y"), "x <mic-1> y");
}

// ---- 9: API contract -------------------------------------------------------------------------

#[test]
fn api_contract_additions() {
    assert_eq!(AUTH_HEADER, "Authorization");
    assert_eq!(BEARER_PREFIX, "Bearer ");
    assert_eq!(bearer("sekret"), "Bearer sekret");

    let e = ApiError { code: "rate_limited".into(), message: "slow down".into(), retry_after_s: Some(30) };
    let back: ApiError = serde_json::from_str(&serde_json::to_string(&e).unwrap()).unwrap();
    assert_eq!(e, back);
    let e = ApiError { code: "bad".into(), message: "m".into(), retry_after_s: None };
    assert!(!serde_json::to_string(&e).unwrap().contains("retry_after_s"));
    let parsed: ApiError = serde_json::from_str(r#"{"code":"c","message":"m"}"#).unwrap();
    assert_eq!(parsed.retry_after_s, None);

    let seen = SeenAgainRequest {
        install_id: "i".into(),
        fingerprint: "v1:ab".into(),
        app_version: "1.0.0".into(),
        count: 2,
    };
    assert_eq!(seen, serde_json::from_str(&serde_json::to_string(&seen).unwrap()).unwrap());

    let mut headers = std::collections::BTreeMap::new();
    headers.insert("content-length".to_string(), "10".to_string());
    let r = CreateReportResponse {
        report_id: "r".into(),
        upload_url: "https://x".into(),
        expires_in_s: 600,
        upload_headers: headers,
    };
    assert_eq!(r, serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap());
    let old: CreateReportResponse =
        serde_json::from_str(r#"{"report_id":"r","upload_url":"u","expires_in_s":1}"#).unwrap();
    assert!(old.upload_headers.is_empty());
}
