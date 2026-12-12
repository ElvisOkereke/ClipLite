use super::*;
use cliplite_diag::{AudioDevice, AudioKind, DisplayInfo, GpuInfo, GpuVendor, HealthSample, SystemInfo, TriggerKind};
use std::io::Read;

fn tmp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("cliplite report {tag} {}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn known() -> KnownSecrets {
    KnownSecrets {
        user_name: "Jane Q Doe".into(),
        home_dir: r"C:\Users\Jane Q Doe".into(),
        home_dir_short: r"C:\Users\JANEQD~1".into(),
        machine_name: "TEST-PC-01".into(),
        audio_devices: vec![
            AudioDevice { name: "Microphone (Fancy USB Mic)".into(), kind: AudioKind::Mic },
            AudioDevice { name: "Speakers (Studio Monitor 7)".into(), kind: AudioKind::Speaker },
        ],
    }
}

fn system() -> SystemInfo {
    SystemInfo {
        os_build: "10.0.19045".into(),
        cpu: "Synthetic CPU 9000".into(),
        ram_mb: 32768,
        gpus: vec![GpuInfo {
            vendor: GpuVendor::Intel,
            name: "Intel(R) UHD Graphics".into(),
            driver_version: "27.20.100.9".into(),
            drives_display: true,
        }],
        displays: vec![DisplayInfo { width: 2560, height: 1440, refresh_hz: 144.0, scale: 1.25, adapter_index: 0, primary: true }],
        hybrid: false,
        encoder_detected: "h264_qsv".into(),
        encoder_used: "h264_qsv".into(),
        capture_source: "ddagrab".into(),
    }
}

fn health(n: u64) -> Vec<HealthSample> {
    (0..n)
        .map(|i| HealthSample { t: 1_700_000_000 + i, target_fps: 60.0, actual_fps: 30.0, stalls: 0, ring_secs: 60.0 })
        .collect()
}

fn ctx(out_dir: PathBuf, logs: Vec<(String, String)>) -> ReportCtx {
    ReportCtx {
        out_dir,
        app_version: "1.0.0".into(),
        git_sha: "unknown".into(),
        system: system(),
        settings: serde_json::json!({}),
        health: health(300),
        clip_timing: None,
        note: None,
        known: known(),
        logs,
        crash_records: Vec::new(),
        error_message: None,
        limits: Limits::default(),
        consent_version: None,
    }
}

fn unzip(path: &Path) -> Vec<(String, String)> {
    let mut z = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    (0..z.len())
        .map(|i| {
            let mut f = z.by_index(i).unwrap();
            let mut s = String::new();
            f.read_to_string(&mut s).unwrap();
            (f.name().to_string(), s)
        })
        .collect()
}

/// Every spelling of the fixture secrets that must never appear in a bundle.
const SECRETS: &[&str] = &[
    "jane q doe", "jane%20q%20doe", "jane\\u0020q", "janeqd~1", "test-pc-01", "fancy usb mic",
    "studio monitor 7", "jane@example.com", "192.168.1.20",
];

#[test]
fn report_scrubs_everything() {
    let dir = tmp_dir("scrub");
    let app_log = [
        r#"{"timestamp":"2026-12-09T10:00:00Z","level":"INFO","message":"settings loaded from C:\\Users\\Jane Q Doe\\.cliplite\\settings.json"}"#,
        r#"{"timestamp":"2026-12-09T10:00:01Z","level":"INFO","message":"output C:/Users/Jane Q Doe/Videos/ClipLite"}"#,
        r#"{"timestamp":"2026-12-09T10:00:02Z","level":"INFO","message":"url file:///C:/Users/Jane%20Q%20Doe/Videos/a.mp4"}"#,
        r#"{"timestamp":"2026-12-09T10:00:03Z","level":"WARN","message":"short path C:\\Users\\JANEQD~1\\AppData\\Local\\Temp"}"#,
        r#"{"timestamp":"2026-12-09T10:00:04Z","level":"INFO","message":"mic Microphone (Fancy USB Mic) on TEST-PC-01, user jane q doe"}"#,
        r#"{"timestamp":"2026-12-09T10:00:05Z","level":"INFO","message":"speaker Speakers (Studio Monitor 7); contact jane@example.com from 192.168.1.20"}"#,
        r#"{"timestamp":"2026-12-09T10:00:06Z","level":"INFO","message":"other user path C:\\Users\\SomeoneElse\\x"}"#,
    ]
    .join("\n");
    let recorder_log = r#"{"timestamp":"2026-12-09T10:00:07Z","message":"ffmpeg -i \\\\?\\C:\\Users\\Jane Q Doe\\clip.ts on TEST-PC-01"}"#;
    let previous = "{\"timestamp\":\"2026-12-09T09:00:00Z\",\"message\":\"last words of TEST-PC-01 in C:\\\\Users\\\\Jane Q Doe\"}\n";
    // Non-ASCII and over the log cap: trimmed from the oldest end, secrets in what is kept still scrubbed.
    let mut wide = String::new();
    for i in 0..4000 {
        wide.push_str(&format!("{{\"message\":\"録画 {i} 🎮 ジェーン C:\\\\Users\\\\Jane Q Doe\\\\動画 on TEST-PC-01 ✓\"}}\n"));
    }
    assert!(wide.len() > 200_000);
    let mut c = ctx(dir.clone(), vec![
        ("app.log".into(), app_log),
        ("recorder.log".into(), recorder_log.into()),
        ("previous_session.log".into(), previous.into()),
        ("wide.log".into(), wide),
    ]);
    c.limits = Limits { bundle: MAX_BUNDLE_BYTES, logs: 200_000 };
    c.clip_timing = Some(cliplite_diag::ClipTiming {
        nominal_fps: 60.0, actual_fps: 59.5, frames: 3570, span_s: 60.0,
        gap_histogram: vec![(1, 3560), (2, 9)], largest_gaps_ms: vec![33.4],
    });
    c.settings = serde_json::json!({
        "output_dir": r"C:\Users\Jane Q Doe\Videos\ClipLite",
        "replay_output_dir": "C:/Users/JANEQD~1/Clips",
        "mic_device": "Microphone (Fancy USB Mic)",
        "sys_audio_device": "Speakers (Studio Monitor 7)",
        "default_fps": 60,
        "mic_device_id": "{0.0.1.00000000}.{11111111-2222-3333-4444-555555555555}",
        "sys_audio_device_id": "{0.0.0.00000000}.{66666666-7777-8888-9999-000000000000}",
    });
    c.note = Some("my PC TEST-PC-01 stutters, mail jane@example.com".into());
    c.crash_records = vec![
        (
            "recorder-1700000000.json".into(),
            r#"{"message":"boom","backtrace":"at C:\\Users\\Jane Q Doe\\.cargo\\registry\\x.rs"}"#.into(),
        ),
        ("app-TEST-PC-01-Jane Q Doe.json".into(), r#"{"message":"named after the machine"}"#.into()),
    ];
    c.error_message = Some(r"save failed: C:\Users\Jane Q Doe\Videos\replay_1.mp4 (os error 112)".into());
    let trigger = Trigger { kind: TriggerKind::SaveFailed, detail: c.error_message.clone().unwrap() };

    let path = build(trigger, &c).unwrap();
    assert!(path.starts_with(&dir), "zip lands in out_dir");
    let entries = unzip(&path);
    let names: Vec<&str> = entries.iter().map(|(n, _)| n.as_str()).collect();
    for want in ["manifest.json", "system.json", "settings.json", "health.json", "logs/app.log", "logs/recorder.log",
                 "logs/previous_session.log", "logs/wide.log", "clip_timing.json", "crash/recorder-1700000000.json"] {
        assert!(names.contains(&want), "missing {want} in {names:?}");
    }
    assert_eq!(names.iter().filter(|n| n.starts_with("crash/")).count(), 2);
    for name in &names {
        let lower = name.to_lowercase();
        for s in SECRETS {
            assert!(!lower.contains(s), "{s:?} leaked in entry name {name}");
        }
        assert!(!name.contains(['<', '>']), "entry names stay filesystem-safe: {name}");
    }
    let wide = &entries.iter().find(|(n, _)| n == "logs/wide.log").unwrap().1;
    assert!(wide.contains("録画 3999 🎮"), "newest non-ASCII line kept");
    assert!(!wide.contains("録画 0 🎮"), "oldest trimmed");
    let logs_total: usize = entries.iter().filter(|(n, _)| n.starts_with("logs/")).map(|(_, b)| b.len()).sum();
    assert!(logs_total <= 200_000, "{logs_total}");
    let settings_json = &entries.iter().find(|(n, _)| n == "settings.json").unwrap().1;
    assert!(!settings_json.contains("device_id") && !settings_json.contains("55555555"), "endpoint ids dropped");
    for (name, body) in &entries {
        let lower = body.to_lowercase();
        for s in SECRETS {
            assert!(!lower.contains(s), "{s:?} leaked in {name}:\n{body}");
        }
        assert!(cliplite_diag::find_leaks(body).is_empty() || name == "manifest.json",
                "generic leak left in {name}: {:?}", cliplite_diag::find_leaks(body));
    }
    let manifest: cliplite_diag::ReportManifest =
        serde_json::from_str(&entries.iter().find(|(n, _)| n == "manifest.json").unwrap().1).unwrap();
    // Driver versions survive (JSON-aware redaction, not the text redactor).
    assert_eq!(manifest.system.gpus[0].driver_version, "27.20.100.9");
    assert_eq!(manifest.settings["default_fps"], 60);
    assert!(manifest.settings["output_dir"].as_str().unwrap().contains("<home>"));
    assert_eq!(manifest.settings["mic_device"], "<mic-1>");
    assert_eq!(manifest.health.len(), 300);
    assert_eq!(manifest.install_id, "", "the install id travels in the upload request, never in the zip");
    assert!(manifest.settings.get("mic_device_id").is_none());
    assert_eq!(manifest.clip_timing.as_ref().map(|t| t.frames), Some(3570));
    // Fingerprint inputs filled in.
    let fi = &manifest.fingerprint_inputs;
    assert_eq!(fi.trigger, TriggerKind::SaveFailed);
    assert_eq!(fi.gpu_vendor, GpuVendor::Intel);
    assert_eq!(fi.encoder, "h264_qsv");
    assert_eq!(fi.capture_source, "ddagrab");
    assert_eq!(fi.fps_bucket, cliplite_diag::FpsBucket::B50_80, "30 of 60 is the 50-80% bucket");
    let tpl = fi.error_template.as_deref().unwrap();
    assert!(tpl.starts_with("save failed: <path>"), "{tpl}");
    assert!(!tpl.to_lowercase().contains("jane"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Deterministic, poorly compressible text: `n_lines` numbered lines.
fn noisy_log(n_lines: usize, tag: &str) -> String {
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut out = String::new();
    for i in 0..n_lines {
        let mut junk = String::with_capacity(96);
        for _ in 0..12 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            junk.push_str(&format!("{x:016x}")[..8]);
        }
        out.push_str(&format!("{tag} line {i:07} {junk}\n"));
    }
    out
}

#[test]
fn report_respects_size_caps() {
    // ~11 MB of logs each: the logs are trimmed to 3 MB together, oldest first.
    let dir = tmp_dir("caps");
    let n = 100_000;
    let c = ctx(dir.clone(), vec![
        ("app.log".into(), noisy_log(n, "app")),
        ("recorder.log".into(), noisy_log(n, "rec")),
    ]);
    let path = build(Trigger { kind: TriggerKind::LowFps, detail: "fps 30 of 60".into() }, &c).unwrap();
    assert!(std::fs::metadata(&path).unwrap().len() <= MAX_BUNDLE_BYTES);
    let entries = unzip(&path);
    let logs: Vec<&(String, String)> = entries.iter().filter(|(n, _)| n.starts_with("logs/")).collect();
    let total: usize = logs.iter().map(|(_, b)| b.len()).sum();
    assert!(total <= MAX_LOG_BYTES, "logs {total} > cap");
    assert!(total > MAX_LOG_BYTES / 2, "logs trimmed far below the cap: {total}");
    for (name, body) in &logs {
        let tag = if name.ends_with("app.log") { "app" } else { "rec" };
        assert!(body.contains(&format!("{tag} line {:07} ", n - 1)), "{name} keeps the newest line");
        assert!(!body.contains(&format!("{tag} line {:07} ", 0)), "{name} drops the oldest line");
        // Trimming cuts at line boundaries: every kept line is whole.
        assert!(body.lines().skip(1).all(|l| l.starts_with(tag)), "{name} has a partial line");
    }

    // A tighter bundle cap trims the logs further.
    let dir2 = tmp_dir("caps2");
    let mut c2 = ctx(dir2.clone(), vec![("app.log".into(), noisy_log(n, "app"))]);
    c2.limits = Limits { bundle: 400_000, logs: MAX_LOG_BYTES };
    let path = build(Trigger { kind: TriggerKind::LowFps, detail: String::new() }, &c2).unwrap();
    assert!(std::fs::metadata(&path).unwrap().len() <= 400_000);
    let entries = unzip(&path);
    let app = &entries.iter().find(|(n, _)| n == "logs/app.log").unwrap().1;
    assert!(app.contains(&format!("app line {:07} ", n - 1)));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}

#[test]
fn trim_oldest_keeps_whole_newest_lines() {
    let s = "aaaa\nbbbb\ncccc\n";
    let t = trim_oldest(s, 40);
    assert_eq!(t, s, "fits: unchanged");
    let t = trim_oldest(s, 10);
    assert!(t.len() <= 10, "{t:?}");
    assert!(t.ends_with("cccc\n"));
    assert_eq!(trim_oldest(s, 0), "");
}

#[test]
fn share_budget_water_fills() {
    assert_eq!(share_budget(&[10, 100], 1000), vec![10, 100]);
    assert_eq!(share_budget(&[10, 100], 60), vec![10, 50]);
    assert_eq!(share_budget(&[100, 100], 60), vec![30, 30]);
}

#[test]
fn logs_since_and_before_split_on_app_start() {
    let dir = tmp_dir("logs");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("app.2026-12-08.jsonl"),
        "{\"timestamp\":\"2026-12-08T23:59:00.000001Z\",\"message\":\"old day\"}\n").unwrap();
    std::fs::write(dir.join("app.2026-12-09.jsonl"), [
        "{\"timestamp\":\"2026-12-09T09:59:59.999Z\",\"message\":\"previous session\"}",
        "continuation of previous",
        "{\"timestamp\":\"2026-12-09T10:00:00.5Z\",\"message\":\"this session\"}",
        "continuation of this",
    ].join("\n")).unwrap();
    std::fs::write(dir.join("recorder.2026-12-09.jsonl"), "x").unwrap();
    let start = chrono::DateTime::parse_from_rfc3339("2026-12-09T10:00:00Z").unwrap().with_timezone(&chrono::Utc);
    let now = logs_since(&dir, "app", start, 1 << 20);
    assert_eq!(now, "{\"timestamp\":\"2026-12-09T10:00:00.5Z\",\"message\":\"this session\"}\ncontinuation of this\n");
    let before = logs_before(&dir, "app", start, 1 << 20);
    assert!(before.contains("old day") && before.contains("previous session") && before.contains("continuation of previous"));
    assert!(!before.contains("this session"));
    // Only the newest bytes are kept.
    let tail = logs_before(&dir, "app", start, 100);
    assert!(tail.len() <= 100 && tail.ends_with("continuation of previous\n"), "{tail:?}");
    let _ = std::fs::remove_dir_all(&dir);
}


#[test]
fn trim_oldest_multibyte_over_cap() {
    // The cut point lands inside multi-byte chars for most caps.
    let s: String = (0..200).map(|i| format!("行{i}🎮ジェーン✓\n")).collect();
    for max in 1..s.len() {
        let t = trim_oldest(&s, max);
        assert!(t.len() <= max, "max {max}: {}", t.len());
        // What is kept (after the marker line, if any) is a whole-line suffix.
        let body = if t.starts_with("[...") { &t[t.find('\n').unwrap() + 1..] } else { t.as_str() };
        assert!(s.ends_with(body), "max {max}");
        assert!(body.is_empty() || body.starts_with('行'), "max {max}: partial line");
    }
    let t = trim_oldest(&s, 100);
    assert!(t.ends_with("行199🎮ジェーン✓\n"), "{t:?}");
}

#[test]
fn logs_survive_invalid_utf8() {
    let dir = tmp_dir("utf8");
    std::fs::create_dir_all(&dir).unwrap();
    let mut bytes = b"{\"timestamp\":\"2026-12-09T10:00:01Z\",\"message\":\"before\"}\n".to_vec();
    bytes.extend_from_slice(b"{\"timestamp\":\"2026-12-09T10:00:02Z\",\"message\":\"torn \xff\xfe\"}\n");
    bytes.extend_from_slice(b"{\"timestamp\":\"2026-12-09T10:00:03Z\",\"message\":\"after\"}\n");
    std::fs::write(dir.join("app.2026-12-09.jsonl"), bytes).unwrap();
    let start = chrono::DateTime::parse_from_rfc3339("2026-12-09T10:00:00Z").unwrap().with_timezone(&chrono::Utc);
    let out = logs_since(&dir, "app", start, 1 << 20);
    assert!(out.contains("before") && out.contains("torn") && out.contains("after"), "{out:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn manifest_carries_consent_version() {
    let dir = tmp_dir("consent version");
    let mut c = ctx(dir.clone(), vec![]);
    c.consent_version = Some(2);
    let trigger = Trigger { kind: TriggerKind::SaveFailed, detail: "x".into() };
    let path = build(trigger, &c).unwrap();
    let entries = unzip(&path);
    let m: serde_json::Value = serde_json::from_str(&entries.iter().find(|(n, _)| n == "manifest.json").unwrap().1).unwrap();
    assert_eq!(m["consent_version"], 2);
    let _ = std::fs::remove_dir_all(&dir);
}
