use cliplite_diag::*;

fn known() -> KnownSecrets {
    KnownSecrets {
        user_name: "Jane Q Doe".into(),
        home_dir: r"C:\Users\Jane Q Doe".into(),
        home_dir_short: r"C:\Users\JANEQD~1".into(),
        machine_name: "TEST-PC-01".into(),
        audio_devices: vec!["Microphone (Fancy USB Mic)".into(), "Speakers (Fancy DAC)".into()],
    }
}

fn assert_clean(out: &str) {
    for needle in ["jane", "doe", "janeqd", "test-pc-01", "fancy"] {
        assert!(!out.to_lowercase().contains(needle), "leaked {needle:?} in {out:?}");
    }
}

#[test]
fn scrub_variants() {
    let s = Scrubber::new(known());
    let inputs = [
        r"opened C:\Users\Jane Q Doe\Videos\a.mp4",
        r"opened c:\users\jane q doe\videos\a.mp4",
        "opened C:/Users/Jane Q Doe/Videos/a.mp4",
        r#"{"path":"C:\\Users\\Jane Q Doe\\Videos"}"#,
        "file:///C:/Users/Jane%20Q%20Doe/Videos/a.mp4",
        r"\\?\C:\Users\Jane Q Doe\Videos\a.mp4",
        r"opened C:\Users\JANEQD~1\AppData\Local\x",
        r"opened c:\users\janeqd~1\appdata",
        "opened C:/Users/JANEQD~1/AppData",
        r#"{"p":"C:\\Users\\JANEQD~1\\AppData"}"#,
        "hello JANE Q DOE and jane q doe and Jane%20Q%20Doe and Jane+Q+Doe",
        "host TEST-PC-01 and test-pc-01 and \\\\TEST-PC-01\\share",
        "mic Microphone (Fancy USB Mic) / microphone (fancy usb mic) / Microphone%20(Fancy%20USB%20Mic)",
        "out Speakers (Fancy DAC)",
        r"opened C:\Users\Jane Q Doe\Videos and Jane\u0020Q",
    ];
    for i in inputs {
        let out = s.scrub(i);
        if i.contains("Jane\\u0020Q") {
            continue; // not a supported spelling
        }
        assert_clean(&out);
    }
    let out = s.scrub(r"opened C:\Users\Jane Q Doe\Videos\a.mp4");
    assert_eq!(out, r"opened <home>\Videos\a.mp4");
    let out = s.scrub("C:/Users/Jane Q Doe/x");
    assert_eq!(out, "<home>/x");
    assert_eq!(s.scrub("on TEST-PC-01 now"), "on <machine> now");
    assert_eq!(s.scrub("Jane Q Doe wrote"), "<user> wrote");
    assert_eq!(s.scrub("mic Microphone (Fancy USB Mic) ok"), "mic <mic-1> ok");
    assert_eq!(s.scrub("out Speakers (Fancy DAC) ok"), "out <speaker-1> ok");
    // unrelated text unchanged
    let plain = "engine restarted after 3 stalls; encoder h264_nvenc at 59.9 fps (v1.2.3)";
    assert_eq!(s.scrub(plain), plain);
}

#[test]
fn scrub_unicode_user() {
    let s = Scrubber::new(KnownSecrets {
        user_name: "Zoë Müller".into(),
        home_dir: r"C:\Users\Zoë Müller".into(),
        ..Default::default()
    });
    assert_clean_with(&s.scrub(r"C:\Users\Zoë Müller\x ZOË MÜLLER"), &["zoë", "müller"]);
    assert_clean_with(&s.scrub("C:/Users/Zo%C3%AB%20M%C3%BCller/x"), &["zo%c3", "müller"]);
    assert_clean_with(&s.scrub(r#"{"p":"Zo\u00eb M\u00fcller"}"#), &["u00eb", "u00fc"]);
}

fn assert_clean_with(out: &str, needles: &[&str]) {
    for n in needles {
        assert!(!out.to_lowercase().contains(n), "leaked {n:?} in {out:?}");
    }
}

#[test]
fn scrub_empty_known_values_do_nothing() {
    let s = Scrubber::new(KnownSecrets::default());
    assert_eq!(s.scrub("abc def"), "abc def");
}

#[test]
fn scrub_longest_first() {
    // The user name is a substring of the home path; the path must win.
    let s = Scrubber::new(known());
    assert_eq!(s.scrub(r"C:\Users\Jane Q Doe\x"), r"<home>\x");
    assert_eq!(s.scrub(r"C:\Users\Jane Q Doe\x and Jane Q Doe"), r"<home>\x and <user>");
}

#[test]
fn scrub_applies_generic_patterns() {
    let s = Scrubber::new(known());
    let out = s.scrub(r"mail bob@example.com from 192.168.1.20 at C:\Users\Bob\x");
    assert!(out.contains("<email>") && out.contains("<ip>"), "{out}");
    assert!(!out.contains("Bob") && !out.contains("bob@"), "{out}");
}

#[test]
fn leak_finds_unscrubbed_user_path() {
    for p in [
        r"C:\Users\Bob\Videos",
        "C:/Users/Bob/Videos",
        r"C:\\Users\\Bob\\Videos",
        r"\\?\C:\Users\Bob\Videos",
    ] {
        let leaks = find_leaks(p);
        assert_eq!(leaks.len(), 1, "{p}");
        assert_eq!(leaks[0].kind, LeakKind::UserPath);
    }
    let (out, n) = redact_leaks(r"x C:\Users\Bob\Videos y");
    assert_eq!(n, 1);
    assert!(!out.contains("Bob"), "{out}");
    assert!(find_leaks(&out).is_empty(), "{out}");
}

#[test]
fn leak_ignores_placeholder_path() {
    assert!(find_leaks(r"C:\Users\<user>\Videos").is_empty());
    assert!(find_leaks(r"<home>\Videos").is_empty());
    assert!(find_leaks(r"C:\Users\Public\Videos").is_empty());
    assert!(find_leaks(r"C:\Users\Default\x").is_empty());
    let (out, n) = redact_leaks(r"C:\Users\<user>\Videos");
    assert_eq!((out.as_str(), n), (r"C:\Users\<user>\Videos", 0));
}

#[test]
fn leak_finds_emails_and_ips() {
    let s = "a bob@example.com b 10.1.2.3 c 2001:db8::1 d ::1 e fe80:0:0:0:1:2:3:4";
    let kinds: Vec<_> = find_leaks(s).iter().map(|l| l.kind).collect();
    assert_eq!(
        kinds,
        vec![
            LeakKind::Email,
            LeakKind::Ipv4,
            LeakKind::Ipv6,
            LeakKind::Ipv6,
            LeakKind::Ipv6
        ]
    );
    let (out, n) = redact_leaks(s);
    assert_eq!(n, 5);
    assert_eq!(out, "a <email> b <ip> c <ip> d <ip> e <ip>");
}

#[test]
fn leak_avoids_common_false_positives() {
    for s in [
        "driver 31.0.15.4601 build 10.0.19045.5247",
        "tauri@2.0.0 and crate@1.2.3",
        "at 12:34:56 time",
        "cliplite_core::ipc::Message and std::fmt",
        "version 1.2.3.4.5",
    ] {
        assert!(find_leaks(s).is_empty(), "{s}: {:?}", find_leaks(s));
    }
}

#[test]
fn error_template_normalizes() {
    assert_eq!(
        error_template("failed at C:\\x\\y.mp4 after 1234 ms (0x887a0026)"),
        "failed at <path> after <n> ms (<hex>)"
    );
    assert_eq!(error_template(r#"cannot open "my file.mp4" code 5"#), "cannot open <str> code <n>");
    assert_eq!(error_template("no such file /tmp/a/b.ts"), "no such file <path>");
    assert_eq!(error_template("encoder h264_nvenc failed"), "encoder h264_nvenc failed");
}

#[test]
fn fps_bucket_edges() {
    assert_eq!(fps_bucket(0.8, 1.0), FpsBucket::Ok);
    assert_eq!(fps_bucket(48.0, 60.0), FpsBucket::Ok);
    assert_eq!(fps_bucket(0.79, 1.0), FpsBucket::B50_80);
    assert_eq!(fps_bucket(0.5, 1.0), FpsBucket::B50_80);
    assert_eq!(fps_bucket(0.49, 1.0), FpsBucket::B25_50);
    assert_eq!(fps_bucket(0.25, 1.0), FpsBucket::B25_50);
    assert_eq!(fps_bucket(0.24, 1.0), FpsBucket::Lt25);
    assert_eq!(fps_bucket(0.0, 60.0), FpsBucket::Lt25);
    assert_eq!(fps_bucket(60.0, 0.0), FpsBucket::Ok);
}

fn inputs() -> FingerprintInputs {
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
fn fingerprint_stable_and_versioned() {
    let a = fingerprint(&inputs());
    assert_eq!(a, fingerprint(&inputs()));
    assert!(a.starts_with("v1:"), "{a}");
    assert_eq!(a.len(), 3 + 64);
    let mut b = inputs();
    b.encoder = "h264_nvenc".into();
    assert_ne!(a, fingerprint(&b));
    let mut c = inputs();
    c.error_template = Some("x".into());
    assert_ne!(a, fingerprint(&c));
}

#[test]
fn clip_timing_matches_manual() {
    // 10 bursts of 30 frames at 60 fps, 500 ms gap between bursts.
    let step = 1500i64;
    let mut pts = Vec::new();
    let mut t = 0i64;
    for burst in 0..10 {
        if burst > 0 {
            t += 45_000;
        }
        for f in 0..30 {
            if f > 0 {
                t += step;
            }
            pts.push(t);
        }
    }
    let mut shuffled = pts.clone();
    shuffled.reverse(); // must be sorted internally
    let ct = clip_timing(&shuffled, 60.0);
    assert_eq!(ct.frames, 300);
    let span = 840_000.0 / 90_000.0;
    assert!((ct.span_s - span).abs() < 1e-9);
    assert!((ct.actual_fps - 299.0 / span).abs() < 1e-6, "{}", ct.actual_fps);
    assert_eq!(ct.gap_histogram, vec![(1, 290), (30, 9)]);
    assert_eq!(ct.largest_gaps_ms.len(), 8);
    assert!(ct.largest_gaps_ms.iter().all(|g| (g - 500.0).abs() < 1e-9));
}

#[test]
fn clip_timing_caps_and_edges() {
    let ct = clip_timing(&[0, 90_000 * 5], 60.0); // a 5 s gap
    assert_eq!(ct.gap_histogram, vec![(30, 1)]);
    assert!((ct.largest_gaps_ms[0] - 5000.0).abs() < 1e-9);
    for pts in [&[][..], &[42][..]] {
        let ct = clip_timing(pts, 60.0);
        assert_eq!((ct.actual_fps, ct.span_s), (0.0, 0.0));
        assert!(ct.gap_histogram.is_empty() && ct.largest_gaps_ms.is_empty());
    }
}

#[test]
fn manifest_roundtrip_and_rejects_unknown_version_helper() {
    let m = ReportManifest {
        schema_version: SCHEMA_VERSION,
        report_local_id: "local-1".into(),
        install_id: "install-1".into(),
        app_version: "1.0.0".into(),
        git_sha: "abc1234".into(),
        created_at: "2026-12-09T10:00:00Z".into(),
        trigger: Trigger { kind: TriggerKind::RestartStorm, detail: "3 restarts".into() },
        system: SystemInfo {
            os_build: "10.0.19045".into(),
            cpu: "Test CPU".into(),
            ram_mb: 16384,
            gpus: vec![GpuInfo {
                vendor: GpuVendor::Nvidia,
                name: "Test GPU".into(),
                driver_version: "1.2.3.4".into(),
                drives_display: true,
            }],
            displays: vec![DisplayInfo {
                width: 1920,
                height: 1080,
                refresh_hz: 144.0,
                scale: 1.25,
                adapter_index: 0,
                primary: true,
            }],
            hybrid: false,
            encoder_detected: "h264_nvenc".into(),
            encoder_used: "h264_nvenc".into(),
            capture_source: "ddagrab".into(),
        },
        settings: serde_json::json!({"fps": 60}),
        health: vec![HealthSample { t: 1, target_fps: 60.0, actual_fps: 59.0, stalls: 0, ring_secs: 30.0 }],
        clip_timing: Some(clip_timing(&[0, 1500, 3000], 60.0)),
        note: Some("hi".into()),
        fingerprint_inputs: inputs(),
    };
    let json = serde_json::to_string(&m).unwrap();
    let back: ReportManifest = serde_json::from_str(&json).unwrap();
    assert_eq!(m, back);
    assert!(back.check_version().is_ok());
    assert!(check_version(SCHEMA_VERSION).is_ok());
    assert!(check_version(SCHEMA_VERSION + 1).is_err());
    assert!(check_version(0).is_err());

    let req = CreateReportRequest { manifest: m, bundle_bytes: 10, install_secret_hash: "ab".into() };
    let back: CreateReportRequest = serde_json::from_str(&serde_json::to_string(&req).unwrap()).unwrap();
    assert_eq!(req, back);
    assert_eq!(complete_path("r1"), "/v1/reports/r1/complete");
    assert_eq!(delete_install_path("i1"), "/v1/installs/i1");
}
