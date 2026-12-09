//! Automatic diagnostics in the desktop app: a system probe, the trigger
//! engine fed by recorder health and app events, scrubbed report bundles in
//! `app_dir()/reports/pending/`, and crash / unclean-shutdown detection.
//!
//! Never blocks the caller: the event hooks only update in-memory state under
//! a short lock; reports are built on a background thread.
//! Uploading (consent, queue, client) is a separate layer.
pub mod crash;
pub mod report;
pub mod sysinfo;
pub mod triggers;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use cliplite_diag::{AudioDevice, AudioKind, ClipTiming, HealthSample, KnownSecrets, Trigger, TriggerKind};
use tauri::{AppHandle, Manager};

use crate::recorder::RecorderState;
use crate::settings::{app_dir, Settings};
use triggers::{DiagEvent, TriggerEngine};

/// A gap between health samples longer than this means a new engine run.
const NEW_RUN_GAP_S: u64 = 5;
/// Previous session's log tail attached after an unclean shutdown.
const PREVIOUS_TAIL_BYTES: usize = 256 * 1024;

#[derive(Default)]
pub struct DiagInner {
    engine: TriggerEngine,
    /// Last 300 health samples (1 Hz).
    health: VecDeque<HealthSample>,
    /// Capture source named by the last health sample.
    capture_source: Option<String>,
    epoch: Option<u32>,
    /// Unix s of the current engine run's start (or last restart).
    run_start_t: u64,
    last_health_t: u64,
    /// Timing of the last saved clip.
    clip_timing: Option<ClipTiming>,
}

#[derive(Default)]
pub struct DiagState(pub Mutex<DiagInner>);

/// When this app process started (log collection starts here).
static APP_START: OnceLock<chrono::DateTime<chrono::Utc>> = OnceLock::new();
/// The previous session ended without a clean exit.
static UNCLEAN: AtomicBool = AtomicBool::new(false);
/// The unclean-shutdown marker, held until a clean exit.
static LOCK: Mutex<Option<crash::SessionLock>> = Mutex::new(None);
/// One report build at a time.
static BUILD: Mutex<()> = Mutex::new(());

/// Call first thing at launch (after logging): records the start time,
/// installs the panic hook and creates the unclean-shutdown marker.
pub fn begin_session() {
    let _ = APP_START.set(chrono::Utc::now());
    crash::install_panic_hook();
    let (start, lock) = crash::begin_session(&app_dir());
    UNCLEAN.store(start == crash::SessionStart::Unclean, Ordering::SeqCst);
    if start == crash::SessionStart::OtherInstance {
        log::info!("diagnostics: another instance holds the session marker");
    }
    *LOCK.lock().unwrap_or_else(|e| e.into_inner()) = lock;
}

/// Clean exit: remove the marker.
pub fn end_session() {
    if let Some(lock) = LOCK.lock().unwrap_or_else(|e| e.into_inner()).take() {
        lock.release();
    }
}

/// After startup (encoder known): report an unclean previous shutdown and
/// any crash records not yet reported, as one Crash report. Blocking-free.
pub fn check_previous_crashes(app: &AppHandle) {
    let unclean = UNCLEAN.swap(false, Ordering::SeqCst);
    let records = crash::pending_records(&app_dir());
    if !unclean && records.is_empty() {
        return;
    }
    let first_message = crash::read_records(&records).iter().find_map(|(_, t)| crash::record_message(t));
    let mut detail = Vec::new();
    if unclean {
        detail.push("previous session did not exit cleanly".to_string());
    }
    if !records.is_empty() {
        detail.push(format!("{} crash record(s)", records.len()));
    }
    if let Some(m) = &first_message {
        detail.push(format!("panic: {m}"));
    }
    let detail = detail.join("; ");
    log::warn!("diagnostics: {detail}");
    let fired = fire_event(app, DiagEvent::Crash { detail: detail.clone() });
    if let Some(trigger) = fired {
        spawn_report(app, trigger, Some(detail), unclean);
    }
}

/// The engine (re)started from the app: fps/stall checks get their grace period.
pub fn on_engine_started(app: &AppHandle) {
    let state = app.state::<DiagState>();
    let mut d = state.0.lock().unwrap();
    d.run_start_t = crash::unix_now();
    d.epoch = None;
}

/// A health sample from the recorder (1 Hz, recorder reader thread).
pub fn on_health(app: &AppHandle, sample: HealthSample, capture_source: String, epoch: u32) {
    let capturing = {
        let state = app.state::<RecorderState>();
        let rec = state.0.lock().unwrap();
        is_capturing(rec.buffer_on, rec.recording_path.is_some())
    };
    let fired = {
        let state = app.state::<DiagState>();
        let mut d = state.0.lock().unwrap();
        let t = sample.t;
        if d.epoch != Some(epoch) || t > d.last_health_t + NEW_RUN_GAP_S {
            d.run_start_t = t.saturating_sub(1);
        }
        d.epoch = Some(epoch);
        d.last_health_t = t;
        let since = t.saturating_sub(d.run_start_t) as f64;
        let fired = d.engine.on_health(&sample, &capture_source, capturing, since);
        if d.health.len() >= report::HEALTH_RING {
            d.health.pop_front();
        }
        d.health.push_back(sample);
        d.capture_source = Some(capture_source);
        fired
    };
    if let Some(trigger) = fired {
        log::warn!("diagnostics: trigger {:?}: {}", trigger.kind, trigger.detail);
        spawn_report(app, trigger, None, false);
    }
}

/// fps/stall checks run while the engine captures: for the buffer or a recording.
pub fn is_capturing(buffer_on: bool, recording: bool) -> bool {
    buffer_on || recording
}

/// The timing summary of a saved clip (kept for the next report).
pub fn on_clip_timing(app: &AppHandle, timing: Option<ClipTiming>) {
    if let Some(t) = timing {
        app.state::<DiagState>().0.lock().unwrap().clip_timing = Some(t);
    }
}

/// An app event (restart, failure, crash); builds a report if it triggers.
pub fn on_event(app: &AppHandle, ev: DiagEvent) {
    let error = match &ev {
        DiagEvent::SaveFailed { msg } | DiagEvent::ActionFailed { msg, .. } => Some(msg.clone()),
        DiagEvent::Crash { detail } => Some(detail.clone()),
        DiagEvent::RestartObserved => None,
    };
    if let Some(trigger) = fire_event(app, ev) {
        log::warn!("diagnostics: trigger {:?}", trigger.kind);
        spawn_report(app, trigger, error, false);
    }
}

fn fire_event(app: &AppHandle, ev: DiagEvent) -> Option<Trigger> {
    let now = crash::unix_now();
    let state = app.state::<DiagState>();
    let mut d = state.0.lock().unwrap();
    if ev == DiagEvent::RestartObserved {
        // fps/stall checks restart their 15 s grace period.
        d.run_start_t = now;
    }
    d.engine.on_event(ev, now)
}

/// Build a report for `trigger` on a background thread (errors are logged).
fn spawn_report(app: &AppHandle, trigger: Trigger, error: Option<String>, previous_tail: bool) {
    let app = app.clone();
    let spawned = std::thread::Builder::new().name("diag-report".into()).spawn(move || {
        let _one_at_a_time = BUILD.lock().unwrap_or_else(|e| e.into_inner());
        let kind = trigger.kind;
        let records = if kind == TriggerKind::Crash { crash::pending_records(&app_dir()) } else { Vec::new() };
        let ctx = gather(&app, error, &records, previous_tail);
        match report::build(trigger, &ctx) {
            Ok(path) => {
                crash::mark_reported(&app_dir(), &records);
                log::info!("diagnostics: {kind:?} report written to {}", path.display());
            }
            Err(e) => log::warn!("diagnostics: {kind:?} report not built: {e:#}"),
        }
    });
    if let Err(e) = spawned {
        log::warn!("diagnostics: report thread not started: {e}");
    }
}

/// Where pending reports go.
pub fn pending_dir() -> PathBuf {
    app_dir().join("reports").join("pending")
}

/// The report context from current app state.
fn gather(app: &AppHandle, error: Option<String>, records: &[PathBuf], previous_tail: bool) -> report::ReportCtx {
    let settings = crate::commands::settings_of(app);
    let detected = app.state::<crate::EncoderCache>().0.lock().unwrap().clone();
    let used = crate::capture_config::resolve_encoder(&detected, &settings.hw_encoder);
    let (health, clip_timing, source) = {
        let state = app.state::<DiagState>();
        let d = state.0.lock().unwrap();
        (d.health.iter().cloned().collect::<Vec<_>>(), d.clip_timing.clone(), d.capture_source.clone())
    };
    let source = source.unwrap_or_else(|| {
        let s = crate::capture_config::capture_source(std::env::var("CLIPLITE_CAPTURE_SOURCE").ok().as_deref());
        serde_json::to_value(s).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default()
    });
    let system = sysinfo::probe(&detected, &used, &source);

    let logs_dir = app_dir().join("logs");
    let since = APP_START.get().copied().unwrap_or_else(chrono::Utc::now);
    let raw_cap = report::MAX_LOG_BYTES * 2;
    let mut logs = vec![
        ("app.log".to_string(), report::logs_since(&logs_dir, "app", since, raw_cap)),
        ("recorder.log".to_string(), report::logs_since(&logs_dir, "recorder", since, raw_cap)),
    ];
    if previous_tail {
        logs.push(("previous_session.log".into(), report::logs_before(&logs_dir, "app", since, PREVIOUS_TAIL_BYTES)));
    }

    report::ReportCtx {
        out_dir: pending_dir(),
        install_id: String::new(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        git_sha: option_env!("CLIPLITE_GIT_SHA").unwrap_or("unknown").to_string(),
        system,
        settings: serde_json::to_value(&settings).unwrap_or_default(),
        health,
        clip_timing,
        note: None,
        known: known_secrets(&settings),
        logs,
        crash_records: crash::read_records(records),
        error_message: error,
        limits: report::Limits::default(),
    }
}

/// Every audio device name seen this session (a device that disconnected
/// since is still scrubbed).
static SEEN_DEVICES: Mutex<Vec<AudioDevice>> = Mutex::new(Vec::new());

/// Add `new` devices to `seen` (case-insensitive by name; empty names skipped).
pub fn merge_devices(seen: &mut Vec<AudioDevice>, new: impl IntoIterator<Item = AudioDevice>) {
    for d in new {
        if !d.name.trim().is_empty() && !seen.iter().any(|s| s.name.eq_ignore_ascii_case(&d.name)) {
            seen.push(d);
        }
    }
}

/// Map `cliplite_core` devices (`kind` "input"/"output") to scrubber devices.
pub fn scrub_devices(devices: &[cliplite_core::audio::AudioDevice]) -> Vec<AudioDevice> {
    devices
        .iter()
        .map(|d| AudioDevice {
            name: d.name.clone(),
            kind: if d.kind == "output" { AudioKind::Speaker } else { AudioKind::Mic },
        })
        .collect()
}

/// Remember the devices the UI just listed (called from the audio commands).
pub fn remember_devices(devices: &[cliplite_core::audio::AudioDevice]) {
    merge_devices(&mut SEEN_DEVICES.lock().unwrap_or_else(|e| e.into_inner()), scrub_devices(devices));
}

/// The scrubber's known values from raw inputs (pure).
/// `devices`: every device name to scrub (all states, seen this session, Settings).
pub fn build_known_secrets(user: &str, home: &str, home_short: &str, machine: &str, devices: Vec<AudioDevice>) -> KnownSecrets {
    let mut audio = Vec::new();
    merge_devices(&mut audio, devices);
    KnownSecrets {
        user_name: user.to_string(),
        home_dir: home.to_string(),
        home_dir_short: if home_short.eq_ignore_ascii_case(home) { String::new() } else { home_short.to_string() },
        machine_name: machine.to_string(),
        audio_devices: audio,
    }
}

/// The exact values to scrub: Windows user, home (long and 8.3), machine
/// name, and audio device names: every endpoint in any state (active,
/// unplugged, disabled), every name seen this session, and those in Settings.
pub fn known_secrets(settings: &Settings) -> KnownSecrets {
    let env = |k: &str| std::env::var(k).unwrap_or_default();
    let home = env("USERPROFILE");
    let home_short = if home.is_empty() { String::new() } else { sysinfo::short_path(&home) };
    let all = scrub_devices(&cliplite_core::audio::list_all_devices());
    let devices = {
        let mut seen = SEEN_DEVICES.lock().unwrap_or_else(|e| e.into_inner());
        merge_devices(&mut seen, all);
        let mut v = seen.clone();
        if let Some(n) = &settings.mic_device {
            merge_devices(&mut v, [AudioDevice { name: n.clone(), kind: AudioKind::Mic }]);
        }
        if let Some(n) = &settings.sys_audio_device {
            merge_devices(&mut v, [AudioDevice { name: n.clone(), kind: AudioKind::Speaker }]);
        }
        v
    };
    build_known_secrets(&env("USERNAME"), &home, &home_short, &env("COMPUTERNAME"), devices)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_only_still_checked() {
        assert!(is_capturing(false, true), "a recording with the buffer off still captures");
        assert!(is_capturing(true, false));
        assert!(!is_capturing(false, false));
        let mut e = TriggerEngine::default();
        let capturing = is_capturing(false, true);
        let fired: Vec<_> = (0..40u64)
            .filter_map(|i| {
                let s = HealthSample { t: 1_700_000_000 + i, target_fps: 60.0, actual_fps: 20.0, stalls: 0, ring_secs: 0.0 };
                e.on_health(&s, "ddagrab", capturing, 100.0)
            })
            .collect();
        assert_eq!(fired.len(), 1);
    }

    #[test]
    fn known_secrets_include_inactive_and_seen_devices() {
        let core = |name: &str, kind: &str| cliplite_core::audio::AudioDevice {
            id: String::new(),
            name: name.into(),
            kind: kind.into(),
        };
        // Earlier this session the UI listed a headset that has since disconnected.
        let mut seen = Vec::new();
        merge_devices(&mut seen, scrub_devices(&[core("Headset (Jane's AirPods)", "output")]));
        // Now: one active mic and one unplugged speaker (all-state enumeration).
        merge_devices(&mut seen, scrub_devices(&[
            core("Microphone (Fancy USB Mic)", "input"),
            core("Speakers (Unplugged Dock)", "output"),
            core("headset (jane's airpods)", "output"),
        ]));
        let k = build_known_secrets("Jane Q Doe", r"C:\Users\Jane Q Doe", r"C:\Users\JANEQD~1", "TEST-PC-01", seen);
        let names: Vec<&str> = k.audio_devices.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["Headset (Jane's AirPods)", "Microphone (Fancy USB Mic)", "Speakers (Unplugged Dock)"]);
        assert_eq!(k.audio_devices[1].kind, AudioKind::Mic);
        assert_eq!(k.audio_devices[2].kind, AudioKind::Speaker);
        let s = cliplite_diag::Scrubber::new(k);
        let out = s.scrub("lost Headset (Jane's AirPods) and Speakers (Unplugged Dock)");
        assert!(!out.contains("AirPods") && !out.contains("Unplugged Dock"), "{out}");
        // A short path equal to the long one is not a separate value.
        assert_eq!(build_known_secrets("u", r"C:\H", r"c:\h", "m", vec![]).home_dir_short, "");
    }
}
