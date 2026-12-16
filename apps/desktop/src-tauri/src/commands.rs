/// Tauri command handlers — pure Rust, no Python, no external scripts.
use std::path::PathBuf;
use std::process::Command as Process;
use std::sync::Arc;
use std::time::Duration;
use cliplite_core::ffmpeg::{build_export_command, ExportFormat};
use cliplite_core::ipc::{Command, Event};
use cliplite_core::telemetry::{new_cid, Stage};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::diagnostics::{self, triggers::DiagEvent};
use crate::{
    audio, capture_config, clip_files, ffmpeg,
    overlay::{self, Notice},
    library::{self, ClipMeta},
    recorder::{EngineClient, RecorderInner, RecorderState, RecordingStatus},
    settings::{Settings, SettingsState, SETTINGS_VERSION},
    tray,
    EncoderCache,
};

// ── Shared types ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Region {
    pub x:       i32,
    pub y:       i32,
    pub width:   i32,
    pub height:  i32,
    pub monitor: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioConfig {
    /// Legacy dshow name — kept for compatibility, not used for capture.
    pub mic_device:    Option<String>,
    /// WASAPI endpoint ID for system audio loopback.
    pub sys_device_id: Option<String>,
    /// WASAPI endpoint ID for microphone — captured in Rust, no dshow.
    pub mic_device_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncConfig {
    pub fps:         u32,
    pub quality_crf: Option<u32>,
    pub format:      Option<String>,
    pub hw_encoder:  Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorInfo {
    pub index:        u32,
    pub name:         String,
    pub x:            i32,
    pub y:            i32,
    pub width:        u32,
    pub height:       u32,
    pub is_primary:   bool,
    pub refresh_rate: f64,
}

/// Log `command.received` for a Tauri command and return its correlation id
/// (the caller's, e.g. from a hotkey press, or a fresh one).
pub(crate) fn received(name: &str, cid: Option<String>) -> String {
    let cid = cid.filter(|c| !c.is_empty()).unwrap_or_else(new_cid);
    tracing::info!(stage = Stage::CommandReceived.as_str(), cid = %cid, name, "command received");
    cid
}

/// Delete `cliplite_replay_*.mkv` files the pre-WS2 replay buffer left in
/// `dir` (`app_dir()/temp`). Folders (e.g. the engine's `engine/`) are kept.
pub fn remove_legacy_replay_files(dir: &std::path::Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with("cliplite_replay_") && name.ends_with(".mkv")
        })
        .filter(|e| std::fs::remove_file(e.path()).is_ok())
        .count()
}

/// Fill audio devices missing from Settings with the UI's current selection
/// (e.g. the auto-selected first mic, which the UI does not persist), so the
/// Settings-built engine args capture what the UI shows. True if changed.
fn adopt_ui_audio(s: &mut Settings, ui: &AudioConfig) -> bool {
    let mut changed = false;
    if s.sys_audio_device_id.is_none() && ui.sys_device_id.is_some() {
        s.sys_audio_device_id = ui.sys_device_id.clone();
        changed = true;
    }
    if s.mic_device_id.is_none() && ui.mic_device_id.is_some() {
        s.mic_device_id = ui.mic_device_id.clone();
        s.mic_device = ui.mic_device.clone();
        changed = true;
    }
    changed
}

// ── FFmpeg ────────────────────────────────────────────────────────────────────

#[tauri::command]
pub fn find_ffmpeg() -> Result<String, String> {
    ffmpeg::find_ffmpeg()
        .map(|p| p.to_string_lossy().to_string())
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn detect_hw_encoder() -> String {
    ffmpeg::detect_hw_encoder()
}

// ── Find recorder binary ──────────────────────────────────────────────────────

fn find_recorder() -> Result<PathBuf, String> {
    let dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_default();

    #[cfg(windows)] let name = "cliplite-recorder.exe";
    #[cfg(not(windows))] let name = "cliplite-recorder";

    let p = dir.join(name);
    if p.exists() {
        Ok(p)
    } else {
        Err(format!(
            "{name} not found next to cliplite.exe.\nBoth files must be in the same directory.\nExpected: {}",
            p.display()
        ))
    }
}

// ── Capture engine plumbing ───────────────────────────────────────────────────
//
// One recorder process runs one capture engine; the replay buffer and
// recordings are both views of it. Requests run on the blocking pool and the
// RecorderState lock is never held across one.

const STATUS_TIMEOUT: Duration = Duration::from_secs(2);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(10);
const START_ENGINE_TIMEOUT: Duration = Duration::from_secs(20);
/// Stopping a recording remuxes all of it (stream copy).
const STOP_RECORDING_TIMEOUT: Duration = Duration::from_secs(300);
/// Saving remuxes the snapshot; on top of the clip length.
const SAVE_EXTRA: Duration = Duration::from_secs(30);

const BUFFER_INACTIVE: &str = "Replay buffer not active — start it first";

/// The recorder died: forget its state (the next command respawns it).
/// Returns whether a recording or the buffer was active; the caller then runs
/// `announce_exit` after releasing the recorder lock.
fn reset_after_exit(app: &AppHandle, rec: &mut RecorderInner) -> bool {
    let was_active = rec.recording_path.is_some() || rec.buffer_on;
    rec.client = None;
    rec.buffer_on = false;
    rec.recording_path = None;
    rec.recording_app = None;
    rec.last_status = RecordingStatus::default();
    tray::set_recording_state(app, false);
    tray::set_replay_state(app, None);
    was_active
}

/// Tell the overlay the recorder died: clear the REC chip and, if something
/// was running, say so. Call with no recorder lock held.
fn announce_exit(app: &AppHandle, was_active: bool) {
    overlay::update_recording(app, |c| {
        c.stop();
        true
    });
    if was_active {
        overlay::notify(app, Notice::Error { message: RECORDER_DIED.into() });
    }
}

/// Shown (and already announced as a pop-up) when the recorder died mid-use.
const RECORDER_DIED: &str = "Recorder stopped unexpectedly";

/// The running recorder, if any (never spawns). The bool is true when this
/// call found it dead while something was active and announced that (so the
/// caller must not raise a second, misleading error for the same action).
fn live_client_checked(app: &AppHandle) -> (Option<Arc<EngineClient>>, bool) {
    let state = app.state::<RecorderState>();
    let mut rec = state.0.lock().unwrap();
    let Some(client) = rec.client.clone() else { return (None, false) };
    if client.is_alive() {
        return (Some(client), false);
    }
    log::warn!("[recorder] pid={} exited unexpectedly", client.pid());
    let was_active = reset_after_exit(app, &mut rec);
    drop(rec);
    announce_exit(app, was_active);
    recorder_crashed(app);
    (None, was_active)
}

fn live_client(app: &AppHandle) -> Option<Arc<EngineClient>> {
    live_client_checked(app).0
}

/// Like `live_client`, but the error to return when there is none: the
/// recorder-died message if it just died mid-use, else `otherwise`.
fn live_client_or(app: &AppHandle, otherwise: &str) -> Result<Arc<EngineClient>, String> {
    match live_client_checked(app) {
        (Some(c), _) => Ok(c),
        (None, true) => Err(RECORDER_DIED.into()),
        (None, false) => Err(otherwise.into()),
    }
}

/// The running recorder, spawning (or respawning) the process if needed.
fn ensure_client(app: &AppHandle) -> Result<Arc<EngineClient>, String> {
    let state = app.state::<RecorderState>();
    let mut rec = state.0.lock().unwrap();
    let mut exited = None;
    if let Some(c) = &rec.client {
        if c.is_alive() {
            return Ok(c.clone());
        }
        log::warn!("[recorder] pid={} exited unexpectedly; respawning", c.pid());
        exited = Some(reset_after_exit(app, &mut rec));
    }
    // Spawn under the lock (two callers must not both spawn), announce after it.
    let spawned = (|| {
        let exe = find_recorder()?;
        let handle = app.clone();
        let client = EngineClient::spawn(&exe, move |ev| on_unsolicited(&handle, ev))
            .map_err(|e| format!("Failed to spawn recorder: {e:#}"))?;
        let client = Arc::new(client);
        rec.client = Some(client.clone());
        Ok::<_, String>(client)
    })();
    drop(rec);
    if let Some(was_active) = exited {
        announce_exit(app, was_active);
        recorder_crashed(app);
    }
    spawned
}

/// Events no request is waiting for.
fn on_unsolicited(app: &AppHandle, ev: Event) {
    match ev {
        Event::EngineRestarted { reason, restarts } => {
            diagnostics::on_event(app, DiagEvent::RestartObserved);
            let notify = app.state::<RecorderState>().0.lock().unwrap().restarts.on_restart(std::time::Instant::now());
            tracing::warn!(%reason, restarts, notify, "capture engine restarted");
            if notify {
                overlay::notify(app, Notice::CaptureRestarted);
            }
            app.emit("engine-restarted", serde_json::json!({ "reason": reason, "restarts": restarts, "notify": notify })).ok();
        }
        // StopEngine finalized a live recording.
        Event::RecordingStopped { path } => {
            log::info!("[recorder] recording finalized by engine stop: {path}");
            recording_finished(app, Some(&path));
        }
        // A save that outlived its request's timeout.
        // No request captured an app: the foreground app now is the best guess.
        Event::ReplaySaved { path, duration_s, clip_timing } => {
            diagnostics::on_clip_timing(app, clip_timing);
            replay_saved(app, &path, crate::source_app::current(app), duration_s)
        }
        // Automatic diagnostics (trigger engine); not logged (1 Hz).
        Event::Health { sample, capture_source, epoch } => {
            diagnostics::on_health(app, sample, capture_source, epoch)
        }
        Event::Error { message } => log::warn!("[recorder] unsolicited error: {message}"),
        other => log::debug!("[recorder] unsolicited event ignored: {other:?}"),
    }
}

/// Run one request on the blocking pool.
async fn request(client: &Arc<EngineClient>, cmd: Command, cid: &str, timeout: Duration) -> Result<Event, String> {
    let (client, cid) = (client.clone(), cid.to_string());
    tauri::async_runtime::spawn_blocking(move || client.request(cmd, &cid, timeout))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))
}

/// A request whose `Error` response becomes `Err(message)`.
async fn request_ok(client: &Arc<EngineClient>, cmd: Command, cid: &str, timeout: Duration) -> Result<Event, String> {
    match request(client, cmd, cid, timeout).await? {
        Event::Error { message } => Err(message),
        ev => Ok(ev),
    }
}

pub(crate) fn settings_of(app: &AppHandle) -> Settings {
    app.state::<SettingsState>().0.lock().unwrap().clone()
}

/// `StartEngine` with args and ring limits from Settings (Rust owns capture config).
fn engine_start_command(app: &AppHandle) -> Result<Command, String> {
    let settings = settings_of(app);
    let cached = app.state::<EncoderCache>().0.lock().unwrap().clone();
    let encoder = capture_config::resolve_encoder(&cached, &settings.hw_encoder);
    let ffmpeg = ffmpeg::find_ffmpeg().map_err(|e| e.to_string())?;
    let source = capture_config::capture_source(std::env::var("CLIPLITE_CAPTURE_SOURCE").ok().as_deref());
    let args = capture_config::engine_args(&settings, &get_monitors(), &ffmpeg, &encoder, source);
    let (max_secs, max_mb) = capture_config::ring_limits(&settings);
    log::info!("[recorder] engine: source={source:?} encoder={encoder} monitor={} ring={max_secs}s/{max_mb}MB",
               args.region.monitor);
    Ok(Command::StartEngine { args, max_secs, max_mb })
}

/// Start the engine if it isn't running; if it is and `refresh_limits`, apply
/// the current ring limits instead.
async fn ensure_engine(app: &AppHandle, client: &Arc<EngineClient>, cid: &str, refresh_limits: bool) -> Result<(), String> {
    let running = matches!(request_ok(client, Command::Status, cid, STATUS_TIMEOUT).await?,
                           Event::Status { engine_running: true, .. });
    if running {
        if refresh_limits {
            let (max_secs, max_mb) = capture_config::ring_limits(&settings_of(app));
            request_ok(client, Command::SetLimits { max_secs, max_mb }, cid, CONTROL_TIMEOUT).await?;
        }
        return Ok(());
    }
    match request_ok(client, engine_start_command(app)?, cid, START_ENGINE_TIMEOUT).await {
        Ok(Event::EngineStarted) => {
            diagnostics::on_engine_started(app);
            Ok(())
        }
        // A concurrent command (e.g. hotkey + click) started it first.
        Err(e) if e == "engine already running" => Ok(()),
        Ok(other) => Err(format!("unexpected reply to start_engine: {other:?}")),
        Err(e) => Err(e),
    }
}

/// Stop the engine when neither the buffer nor a recording needs it.
async fn stop_engine_if_idle(app: &AppHandle, client: &Arc<EngineClient>, cid: &str) {
    let idle = {
        let state = app.state::<RecorderState>();
        let rec = state.0.lock().unwrap();
        !rec.buffer_on && rec.recording_path.is_none()
    };
    if idle {
        match request_ok(client, Command::StopEngine, cid, CONTROL_TIMEOUT).await {
            Ok(_) => {}
            Err(e) if e == "engine not running" => {}
            Err(e) => log::warn!("[recorder] stop idle engine: {e}"),
        }
    }
}

/// Turn the replay buffer on (engine started from Settings, or its limits
/// refreshed). Shared by `start_replay` and the launch path (incl. test mode).
pub(crate) async fn start_buffer(app: &AppHandle, cid: &str) -> Result<u32, String> {
    let secs = settings_of(app).replay_buffer_duration_secs;
    if secs == 0 {
        return Err("Replay buffer duration is Off in Settings".into());
    }
    let client = ensure_client(app)?;
    ensure_engine(app, &client, cid, true).await?;
    app.state::<RecorderState>().0.lock().unwrap().buffer_on = true;
    tray::set_replay_state(app, Some(secs));
    Ok(secs)
}

/// `start_buffer` for the user-triggered paths (UI, hotkey, tray): pops up
/// "buffer on", or the error. The launch path stays quiet.
async fn start_buffer_notified(app: &AppHandle, cid: &str) -> Result<u32, String> {
    match start_buffer(app, cid).await {
        Ok(secs) => {
            overlay::notify(app, Notice::BufferOn { secs });
            Ok(secs)
        }
        Err(message) => {
            overlay::notify(app, Notice::Error { message: message.clone() });
            report_failure(app, "start_buffer", &message);
            Err(message)
        }
    }
}

/// At launch, after encoder detection: clear legacy buffer files and start
/// the buffer when Settings has it on (this is also how test mode starts it).
pub fn start_buffer_at_launch(app: &AppHandle) {
    let n = remove_legacy_replay_files(&crate::settings::app_dir().join("temp"));
    if n > 0 {
        log::info!("[launch] removed {n} legacy replay buffer file(s)");
    }
    let prefix = if crate::test_mode::active() { "[test-mode] " } else { "" };
    if settings_of(app).replay_buffer_duration_secs == 0 {
        log::info!("{prefix}replay buffer off in Settings; not starting the engine");
        tray::set_replay_state(app, None);
        return;
    }
    let cid = received("start_buffer_at_launch", None);
    match tauri::async_runtime::block_on(start_buffer(app, &cid)) {
        Ok(secs) => log::info!("{prefix}replay buffer on at launch ({secs} s)"),
        Err(e) => {
            log::error!("{prefix}replay buffer failed to start at launch: {e}");
            report_failure(app, "start_buffer", &e);
            tray::set_replay_state(app, None);
        }
    }
}

/// Apply changed ring limits to a running buffer (Settings saved).
fn apply_ring_limits(app: &AppHandle, settings: &Settings) {
    let secs = settings.replay_buffer_duration_secs;
    let buffer_on = app.state::<RecorderState>().0.lock().unwrap().buffer_on;
    if !buffer_on || secs == 0 {
        return;
    }
    let Some(client) = live_client(app) else { return };
    let (max_secs, max_mb) = capture_config::ring_limits(settings);
    let app = app.clone();
    std::thread::spawn(move || {
        match client.request(Command::SetLimits { max_secs, max_mb }, &new_cid(), CONTROL_TIMEOUT) {
            Ok(Event::Status { .. }) => tray::set_replay_state(&app, Some(secs)),
            other => log::warn!("[recorder] set_limits after settings change: {other:?}"),
        }
    });
}

/// Add a finished clip (`kind` = `"recording"` or `"replay"`) to the library
/// and make its thumbnail, off the calling thread. `done_event`, if any, is
/// emitted with the path once the row (and its thumbnail) exist, so the
/// library can refresh.
fn add_clip_in_background(
    handle: &AppHandle, path: &str, kind: &'static str, source: Option<String>,
    done_event: Option<&'static str>, thumbnail_notice: bool,
) {
    if path.is_empty() || !std::path::Path::new(path).exists() {
        return;
    }
    let p = path.to_string();
    let handle = handle.clone();
    std::thread::spawn(move || {
        if let Ok(meta) = probe_file(&p) {
            if let Ok(clip) = library::add_clip_to_db(&p, &meta, kind, source.as_deref(), None) {
                let thumb = attach_thumbnail(&p, clip.id);
                if let (true, Some(thumbnail)) = (thumbnail_notice, thumb) {
                    overlay::notify(&handle, Notice::ThumbnailReady { id: p.clone(), thumbnail });
                }
                if let Some(ev) = done_event {
                    handle.emit(ev, &p).ok();
                }
            }
        }
    });
}

/// Generate the thumbnail of a clip row and store its path; returns it.
fn attach_thumbnail(filepath: &str, clip_id: i64) -> Option<String> {
    let ffmpeg = ffmpeg::find_ffmpeg().ok()?;
    let thumb = generate_thumb(&ffmpeg, filepath, clip_id).ok()?;
    let conn = library::open().ok()?;
    library::update_thumbnail(&conn, clip_id, &thumb).ok()?;
    Some(thumb)
}

/// The recording ended (stopped, finalized by the engine, or failed).
fn recording_finished(app: &AppHandle, path: Option<&str>) {
    let source = {
        let state = app.state::<RecorderState>();
        let mut rec = state.0.lock().unwrap();
        rec.recording_path = None;
        rec.recording_app.take()
    };
    tray::set_recording_state(app, false);
    overlay::update_recording(app, |c| {
        c.stop();
        true
    });
    if let Some(p) = path {
        let filename = std::path::Path::new(p).file_name().unwrap_or_default().to_string_lossy().to_string();
        overlay::notify(app, Notice::RecordingStopped { filename });
        add_clip_in_background(app, p, "recording", source, Some("recording-finished"), false);
    }
}

/// The display string of the chord bound to `action` (e.g. "Ctrl + Alt + F12");
/// `None` if unbound or unparsable.
fn hotkey_display(s: &Settings, action: &str) -> Option<String> {
    let one = std::collections::HashMap::from([(action.to_string(), s.hotkeys.get(action)?.clone())]);
    describe_bindings(&one).remove(action).filter(|d| d.valid).map(|d| d.display)
}

/// `source`: the app captured when the save was requested. `secs`: the clip
/// length. The single funnel for a saved replay (reply or late event), so the
/// pop-up is raised exactly once.
fn replay_saved(app: &AppHandle, path: &str, source: Option<String>, secs: Option<f64>) {
    overlay::notify(app, Notice::ClipSaved {
        id: path.to_string(),
        secs,
        app: source.clone(),
        shortcut: hotkey_display(&settings_of(app), "replay_save"),
        thumbnail: None,
    });
    add_clip_in_background(app, path, "replay", source, Some("library-changed"), true);
    let filename = std::path::Path::new(path)
        .file_name().unwrap_or_default()
        .to_string_lossy().to_string();
    app.emit("replay-saved", path).ok();
    use tauri_plugin_notification::NotificationExt;
    let _ = app.notification().builder().title("Replay saved").body(&filename).show();
}

fn remember_status(app: &AppHandle, ev: &Event) -> Option<RecordingStatus> {
    let state = app.state::<RecorderState>();
    let mut rec = state.0.lock().unwrap();
    let s = RecordingStatus::from_event(ev, rec.buffer_on, rec.recording_path.clone())?;
    rec.last_status = s.clone();
    Some(s)
}

/// Persist UI-selected audio devices that Settings lacks (see `adopt_ui_audio`).
fn adopt_ui_selection(app: &AppHandle, audio: &AudioConfig) {
    let state = app.state::<SettingsState>();
    let mut s = state.0.lock().unwrap();
    if adopt_ui_audio(&mut s, audio) {
        if let Err(e) = s.save() {
            log::warn!("Failed to persist UI audio selection: {e}");
        }
    }
}

// ── Recording ─────────────────────────────────────────────────────────────────
//
// `region`/`enc_cfg` from the UI are accepted for call compatibility but the
// engine is configured from Settings (Rust owns capture config); recordings
// are always MP4.

#[tauri::command]
pub async fn start_recording(
    app:       AppHandle,
    region:    Region,
    audio_cfg: AudioConfig,
    enc_cfg:   EncConfig,
    cid:       Option<String>,
) -> Result<String, String> {
    let cid = received("start_recording", cid);
    let _ = (&region, &enc_cfg);
    adopt_ui_selection(&app, &audio_cfg);
    start_recording_core(&app, &cid).await
}

/// Start a recording (engine configured from Settings). Shared by the
/// `start_recording` command and the hotkey dispatcher.
pub(crate) async fn start_recording_core(app: &AppHandle, cid: &str) -> Result<String, String> {
    let res = start_recording_inner(app, cid).await;
    if let Err(message) = &res {
        overlay::notify(app, Notice::Error { message: message.clone() });
        report_failure(app, "start_recording", message);
    }
    res
}

async fn start_recording_inner(app: &AppHandle, cid: &str) -> Result<String, String> {
    let source = crate::source_app::current(app);
    let output = settings_of(app).build_output_path(".mp4", source.as_deref()).to_string_lossy().into_owned();

    let client = ensure_client(app)?;
    ensure_engine(app, &client, cid, false).await?;
    let res = request_ok(&client, Command::StartRecording { output_path: output }, cid, CONTROL_TIMEOUT).await;
    match res {
        Ok(Event::RecordingStarted { path }) => {
            {
                let state = app.state::<RecorderState>();
                let mut rec = state.0.lock().unwrap();
                rec.recording_path = Some(path.clone());
                rec.recording_app = source.clone();
            }
            tray::set_recording_state(app, true);
            overlay::notify(app, Notice::RecordingStarted { app: source });
            overlay::update_recording(app, |c| {
                c.start(overlay::now_ms());
                true
            });
            Ok(path)
        }
        other => {
            stop_engine_if_idle(app, &client, cid).await;
            Err(match other {
                Err(e) => e,
                Ok(ev) => format!("unexpected reply to start_recording: {ev:?}"),
            })
        }
    }
}

#[tauri::command]
pub async fn stop_recording(app: AppHandle, cid: Option<String>) -> Result<String, String> {
    let cid = received("stop_recording", cid);
    stop_recording_core(&app, &cid).await
}

/// Stop the recording. Shared by `stop_recording` and the hotkey dispatcher.
pub(crate) async fn stop_recording_core(app: &AppHandle, cid: &str) -> Result<String, String> {
    notify_err(app, "stop_recording", stop_recording_inner(app, cid).await)
}

/// Raise an `Error` notice if `res` (of `action`) failed and tell diagnostics;
/// pass `res` through.
fn notify_err<T>(app: &AppHandle, action: &str, res: Result<T, String>) -> Result<T, String> {
    if let Err(message) = &res {
        // Already announced by `announce_exit`.
        if message != RECORDER_DIED {
            overlay::notify(app, Notice::Error { message: message.clone() });
        }
        report_failure(app, action, message);
    }
    res
}

/// Failures that only reflect the current state (nothing to save, not
/// recording, ...) or are reported elsewhere (the recorder died: a crash).
pub(crate) fn is_benign_failure(message: &str) -> bool {
    const BENIGN: &[&str] = &[
        BUFFER_INACTIVE,
        RECORDER_DIED,
        crate::recorder::NOTHING_NEW,
        "replay buffer is empty",
        "Replay buffer duration is Off in Settings",
        "Not recording",
        "already recording",
        "engine already running",
        "engine not running",
        "save duration must be at least 1 second",
    ];
    // The recorder died mid-request: the Crash trigger reports it.
    const BENIGN_PREFIXES: &[&str] = &[
        "recorder process exited before answering",
        "recorder process is not running",
    ];
    let m = message.trim();
    BENIGN.iter().any(|b| b.eq_ignore_ascii_case(m))
        || BENIGN_PREFIXES.iter().any(|p| m.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p)))
}

/// Tell diagnostics an action failed: a save failure is its own trigger,
/// others count towards "3 failures of the same action".
fn report_failure(app: &AppHandle, action: &str, message: &str) {
    if is_benign_failure(message) {
        return;
    }
    let msg = message.to_string();
    let ev = if action == "save_replay" {
        DiagEvent::SaveFailed { msg }
    } else {
        DiagEvent::ActionFailed { action: action.to_string(), msg }
    };
    diagnostics::on_event(app, ev);
}

/// The recorder process died unexpectedly: a crash for diagnostics.
fn recorder_crashed(app: &AppHandle) {
    diagnostics::on_event(app, DiagEvent::Crash { detail: RECORDER_DIED.to_string() });
}

async fn stop_recording_inner(app: &AppHandle, cid: &str) -> Result<String, String> {
    let Some(client) = live_client(app) else {
        recording_finished(app, None);
        return Ok(String::new());
    };
    let out = match request(&client, Command::StopRecording, cid, STOP_RECORDING_TIMEOUT).await? {
        Event::RecordingStopped { path } => {
            recording_finished(app, Some(&path));
            Ok(path)
        }
        // e.g. "not recording", or a failed remux ("…; segments kept at <path>")
        Event::Error { message } => {
            recording_finished(app, None);
            Err(message)
        }
        other => Err(format!("unexpected reply to stop_recording: {other:?}")),
    };
    stop_engine_if_idle(app, &client, cid).await;
    out
}

async fn pause_or_resume(app: &AppHandle, cmd: Command, cid: &str) -> Result<(), String> {
    let action = if matches!(cmd, Command::Pause) { "pause" } else { "resume" };
    notify_err(app, action, pause_or_resume_inner(app, cmd, cid).await)
}

async fn pause_or_resume_inner(app: &AppHandle, cmd: Command, cid: &str) -> Result<(), String> {
    let client = live_client_or(app, "Not recording")?;
    let pausing = matches!(cmd, Command::Pause);
    let ev = request_ok(&client, cmd, cid, CONTROL_TIMEOUT).await?;
    remember_status(app, &ev);
    // Notice only if the pause state really changed.
    let changed = overlay::update_recording(app, |c| {
        let now = overlay::now_ms();
        if pausing { c.pause(now) } else { c.resume(now) }
    });
    if changed {
        overlay::notify(app, if pausing { Notice::RecordingPaused } else { Notice::RecordingResumed });
    }
    Ok(())
}

#[tauri::command]
pub async fn pause_recording(app: AppHandle, cid: Option<String>) -> Result<(), String> {
    let cid = received("pause_recording", cid);
    pause_or_resume(&app, Command::Pause, &cid).await
}

#[tauri::command]
pub async fn resume_recording(app: AppHandle, cid: Option<String>) -> Result<(), String> {
    let cid = received("resume_recording", cid);
    pause_or_resume(&app, Command::Resume, &cid).await
}

/// Pause a running recording, or resume a paused one, based on the engine's
/// current status (hotkey `pause`).
pub(crate) async fn toggle_pause(app: &AppHandle, cid: &str) -> Result<(), String> {
    notify_err(app, "toggle_pause", toggle_pause_inner(app, cid).await)
}

async fn toggle_pause_inner(app: &AppHandle, cid: &str) -> Result<(), String> {
    let client = live_client_or(app, "Not recording")?;
    let ev = request_ok(&client, Command::Status, cid, STATUS_TIMEOUT).await?;
    let paused = match &ev {
        Event::Status { recording: true, paused, .. } => *paused,
        Event::Status { .. } => return Err("Not recording".into()),
        other => return Err(format!("unexpected reply to status: {other:?}")),
    };
    remember_status(app, &ev);
    let cmd = if paused { Command::Resume } else { Command::Pause };
    pause_or_resume_inner(app, cmd, cid).await
}

/// Engine status; short timeout, falling back to the last known status.
#[tauri::command]
pub async fn get_recording_status(app: AppHandle) -> Result<RecordingStatus, String> {
    let Some(client) = live_client(&app) else { return Ok(RecordingStatus::default()) };
    match request(&client, Command::Status, &new_cid(), STATUS_TIMEOUT).await {
        Ok(ev) => {
            if let Some(s) = remember_status(&app, &ev) {
                return Ok(s);
            }
            log::warn!("[recorder] unexpected reply to status: {ev:?}");
        }
        Err(e) => log::debug!("[recorder] status: {e}; serving last known"),
    }
    Ok(app.state::<RecorderState>().0.lock().unwrap().last_status.clone())
}

// ── Replay buffer ─────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn start_replay(
    app:       AppHandle,
    region:    Region,
    audio_cfg: AudioConfig,
    enc_cfg:   EncConfig,
    cid:       Option<String>,
) -> Result<String, String> {
    let cid = received("start_replay", cid);
    let _ = (&region, &enc_cfg);
    adopt_ui_selection(&app, &audio_cfg);
    start_buffer_notified(&app, &cid).await?;
    Ok("replay_started".into())
}

/// What `apply_capture_settings` does for the current buffer/recording state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApplyAction { Restart, Defer, Nothing }

pub(crate) fn apply_decision(buffer_on: bool, recording: bool) -> ApplyAction {
    if recording { ApplyAction::Defer }
    else if buffer_on { ApplyAction::Restart }
    else { ApplyAction::Nothing }
}

/// Re-apply capture settings (monitor, audio, fps, quality) to the engine:
/// restart it from fresh Settings when only the buffer is running; during a
/// recording the change applies afterwards.
#[tauri::command]
pub async fn apply_capture_settings(app: AppHandle) -> Result<(), String> {
    let (buffer_on, recording) = {
        let state = app.state::<RecorderState>();
        let rec = state.0.lock().unwrap();
        (rec.buffer_on, rec.recording_path.is_some())
    };
    if apply_decision(buffer_on, recording) != ApplyAction::Restart {
        return Ok(());
    }
    let cid = received("apply_capture_settings", None);
    let client = ensure_client(&app)?;
    match request_ok(&client, Command::StopEngine, &cid, CONTROL_TIMEOUT).await {
        Ok(_) => {}
        Err(e) if e == "engine not running" => {}
        Err(e) => return Err(e),
    }
    ensure_engine(&app, &client, &cid, true).await
}

/// Stop the buffer. While recording, the engine keeps running for the
/// recording and the buffer is only marked off (saves are refused).
#[tauri::command]
pub async fn stop_replay(app: AppHandle, cid: Option<String>) -> Result<(), String> {
    let cid = received("stop_replay", cid);
    stop_replay_core(&app, &cid).await
}

/// Stop the buffer. Shared by `stop_replay` and the hotkey dispatcher.
pub(crate) async fn stop_replay_core(app: &AppHandle, cid: &str) -> Result<(), String> {
    let (was_on, recording) = {
        let state = app.state::<RecorderState>();
        let mut rec = state.0.lock().unwrap();
        let was_on = std::mem::replace(&mut rec.buffer_on, false);
        (was_on, rec.recording_path.is_some())
    };
    tray::set_replay_state(app, None);
    if was_on {
        overlay::notify(app, Notice::BufferOff);
    }
    if recording {
        return Ok(());
    }
    let Some(client) = live_client(app) else { return Ok(()) };
    match request_ok(&client, Command::StopEngine, cid, CONTROL_TIMEOUT).await {
        Ok(_) => Ok(()),
        Err(e) if e == "engine not running" => Ok(()),
        Err(e) => notify_err(app, "stop_replay", Err(e)),
    }
}

#[tauri::command]
pub async fn save_replay(app: AppHandle, secs: u32, cid: Option<String>) -> Result<String, String> {
    let cid = received("save_replay", cid);
    save_replay_core(&app, secs, &cid).await
}

/// Turn the replay buffer off if it is on, else on (hotkey `replay_toggle`).
pub(crate) async fn replay_toggle(app: &AppHandle, cid: &str) -> Result<(), String> {
    let on = app.state::<RecorderState>().0.lock().unwrap().buffer_on;
    if on {
        stop_replay_core(app, cid).await
    } else {
        start_buffer_notified(app, cid).await.map(drop)
    }
}

/// Save the last `secs` of the buffer. Shared by `save_replay` and the hotkey
/// dispatcher (which passes Settings' buffer length, as the UI does).
pub(crate) async fn save_replay_core(app: &AppHandle, secs: u32, cid: &str) -> Result<String, String> {
    notify_err(app, "save_replay", save_replay_inner(app, secs, cid).await)
}

async fn save_replay_inner(app: &AppHandle, secs: u32, cid: &str) -> Result<String, String> {
    let buffer_on = app.state::<RecorderState>().0.lock().unwrap().buffer_on;
    if !buffer_on {
        return Err(BUFFER_INACTIVE.into());
    }
    let client = live_client_or(app, BUFFER_INACTIVE)?;
    let settings = settings_of(app);
    let source = crate::source_app::current(app);
    let output = settings.build_replay_output_path(".mp4", source.as_deref()).to_string_lossy().into_owned();
    let clear = settings.replay_clear_after_save;
    let timeout = Duration::from_secs(u64::from(secs)) + SAVE_EXTRA;
    let reply = request_ok(&client, Command::SaveReplay { secs, output_path: output, clear }, cid, timeout).await;
    match reply.map_err(crate::recorder::friendly_save_error)? {
        Event::ReplaySaved { path, duration_s, clip_timing } => {
            diagnostics::on_clip_timing(app, clip_timing);
            replay_saved(app, &path, source, duration_s);
            Ok(path)
        }
        other => Err(format!("unexpected reply to save_replay: {other:?}")),
    }
}

// ── Audio ─────────────────────────────────────────────────────────────────────

#[tauri::command]
pub fn list_audio_devices() -> Vec<audio::AudioDevice> {
    let devices = audio::list_input_devices();
    diagnostics::remember_devices(&devices);
    devices
}

#[tauri::command]
pub fn list_system_audio_devices() -> Vec<audio::AudioDevice> {
    let devices = audio::list_output_devices();
    diagnostics::remember_devices(&devices);
    devices
}

// ── Monitors ──────────────────────────────────────────────────────────────────

#[tauri::command]
pub fn get_monitors() -> Vec<MonitorInfo> {
    #[cfg(windows)] return enumerate_monitors_windows();
    #[cfg(not(windows))] return vec![MonitorInfo {
        index:0, name:"Display 1".into(), x:0, y:0, width:1920, height:1080,
        is_primary:true, refresh_rate:60.0,
    }];
}

#[cfg(windows)]
fn enumerate_monitors_windows() -> Vec<MonitorInfo> {
    use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, MONITORINFOEXW, HDC, HMONITOR};
    use windows::Win32::Foundation::{BOOL, LPARAM, RECT};

    struct Context { monitors: Vec<MonitorInfo> }

    unsafe extern "system" fn callback(hmon: HMONITOR, _hdc: HDC, _rect: *mut RECT, data: LPARAM) -> BOOL {
        let ctx = &mut *(data.0 as *mut Context);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(hmon, &mut info.monitorInfo as *mut _ as *mut _).as_bool() {
            return BOOL(1);
        }
        let r = info.monitorInfo.rcMonitor;
        let is_primary = (info.monitorInfo.dwFlags & 1) != 0;
        let name_end = info.szDevice.iter().position(|&c| c == 0).unwrap_or(info.szDevice.len());
        let name = String::from_utf16_lossy(&info.szDevice[..name_end]);

        let mut dm = windows::Win32::Graphics::Gdi::DEVMODEW::default();
        dm.dmSize = std::mem::size_of::<windows::Win32::Graphics::Gdi::DEVMODEW>() as u16;
        let dev_name: Vec<u16> = info.szDevice.iter().cloned().collect();
        let refresh = if windows::Win32::Graphics::Gdi::EnumDisplaySettingsW(
            windows::core::PCWSTR(dev_name.as_ptr()),
            windows::Win32::Graphics::Gdi::ENUM_CURRENT_SETTINGS,
            &mut dm,
        ).as_bool() { dm.dmDisplayFrequency as f64 } else { 60.0 };

        ctx.monitors.push(MonitorInfo {
            index: ctx.monitors.len() as u32, name: name.trim_matches('\0').into(),
            x: r.left, y: r.top, width: (r.right-r.left) as u32, height: (r.bottom-r.top) as u32,
            is_primary, refresh_rate: refresh,
        });
        BOOL(1)
    }

    let mut ctx = Context { monitors: vec![] };
    unsafe { let _ = EnumDisplayMonitors(HDC::default(), None, Some(callback), LPARAM(&mut ctx as *mut _ as isize)); }
    ctx.monitors
}

// ── Library ───────────────────────────────────────────────────────────────────

// Library commands use `async` so they run on a worker thread, not the UI
// thread (they touch SQLite, the file system and the shell).
#[tauri::command(async)]
pub fn get_clips(search: String) -> Result<Vec<library::Clip>, String> {
    library::get_all_clips(&search).map_err(|e| e.to_string())
}

fn db() -> Result<rusqlite::Connection, String> {
    library::open().map_err(|e| e.to_string())
}

/// Remove a clip. `mode` = `"library"` drops the row and keeps the file;
/// `"recycle"` sends the file to the Recycle Bin first (a file that is
/// already gone just drops the row). The cached thumbnail is deleted in
/// both cases. Nothing changes if the file cannot be recycled.
#[tauri::command(async)]
pub fn remove_clip(clip_id: i64, mode: String) -> Result<(), String> {
    let conn = db()?;
    let clip = library::get_clip(&conn, clip_id).map_err(|e| e.to_string())?;
    match mode.as_str() {
        "library" => {}
        "recycle" => clip_files::recycle(std::path::Path::new(&clip.filepath))?,
        other => return Err(format!("unknown remove mode: {other:?}")),
    }
    library::delete_row(&conn, clip_id).map_err(|e| e.to_string())?;
    if !clip.thumbnail.is_empty() {
        let _ = std::fs::remove_file(&clip.thumbnail);
    }
    Ok(())
}

/// Rename a clip's file to its sanitized `title` (extension kept, ` (2)`…
/// on collision) and store the typed title. Returns the updated row.
#[tauri::command(async)]
pub fn rename_clip(clip_id: i64, title: String) -> Result<library::Clip, String> {
    clip_files::rename_clip_in(&db()?, clip_id, &title, clip_files::rename_file)
}

#[tauri::command(async)]
pub fn set_favorite(clip_id: i64, favorite: bool) -> Result<(), String> {
    library::set_favorite(&db()?, clip_id, favorite).map_err(|e| e.to_string())
}

#[tauri::command(async)]
pub fn reveal_in_explorer(path: String) -> Result<(), String> {
    clip_files::reveal_in_explorer(&path)
}

/// The main window's HWND opens the clipboard, so the data has an owner.
#[tauri::command(async)]
pub fn copy_files_to_clipboard(app: AppHandle, paths: Vec<String>) -> Result<(), String> {
    #[cfg(windows)]
    let owner = app
        .get_webview_window("main")
        .and_then(|w| w.hwnd().ok())
        .map(|h| h.0 as isize);
    #[cfg(not(windows))]
    let owner = { let _ = &app; None };
    clip_files::copy_files_to_clipboard(&paths, owner)
}

/// Bytes used by clips per folder, with that drive's free space.
#[tauri::command(async)]
pub fn storage_summary() -> Result<Vec<library::FolderUsage>, String> {
    library::storage_summary(&db()?, clip_files::free_space).map_err(|e| e.to_string())
}

#[tauri::command(async)]
pub fn update_clip_tags(clip_id: i64, tags: String) -> Result<(), String> {
    library::update_tags(&db()?, clip_id, &tags).map_err(|e| e.to_string())
}

#[tauri::command(async)]
pub fn add_clip(filepath: String) -> Result<library::Clip, String> {
    let meta = probe_file(&filepath).map_err(|e| e.to_string())?;
    let filename = std::path::Path::new(&filepath)
        .file_name().unwrap_or_default().to_string_lossy().into_owned();
    let mut clip = library::add_clip_to_db(&filepath, &meta, library::infer_kind(&filename), None, None)
        .map_err(|e| e.to_string())?;
    if let Some(thumb) = attach_thumbnail(&filepath, clip.id) {
        clip.thumbnail = thumb;
    }
    Ok(clip)
}

// ── Settings ──────────────────────────────────────────────────────────────────

#[tauri::command]
pub fn get_settings(state: State<'_, SettingsState>) -> Settings {
    state.0.lock().unwrap().clone()
}

/// Anything the running app saves is current-version settings; a changed
/// buffer length or memory cap is applied to a running buffer.
#[tauri::command]
pub fn save_settings(app: AppHandle, mut settings: Settings, state: State<'_, SettingsState>) -> Result<(), String> {
    settings.settings_version = SETTINGS_VERSION;
    // One lock for merge, save and replace: a consent change in between can't be undone.
    let old = {
        let mut cur = state.0.lock().unwrap();
        settings.keep_owned_from(&cur);
        settings.save().map_err(|e| e.to_string())?;
        std::mem::replace(&mut *cur, settings.clone())
    };
    if old.asset_dirs() != settings.asset_dirs() {
        crate::allow_asset_dirs(&app, &settings);
    }
    if capture_config::ring_limits(&old) != capture_config::ring_limits(&settings) {
        apply_ring_limits(&app, &settings);
    }
    crate::overlay::apply_settings(&app);
    Ok(())
}

/// How the UI shows one saved binding.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct HotkeyDescription {
    pub canonical: String,
    pub display: String,
    pub valid: bool,
}

/// Canonical + display form of each saved binding, so the UI never has to
/// know the chord grammar. Unparsable or empty strings come back unchanged
/// with `valid: false` and an empty display.
pub fn describe_bindings(
    map: &std::collections::HashMap<String, String>,
) -> std::collections::HashMap<String, HotkeyDescription> {
    map.iter()
        .map(|(action, s)| {
            let d = match cliplite_core::hotkey::Chord::parse(s) {
                Ok(c) if !c.is_empty() => HotkeyDescription {
                    canonical: c.to_canonical(),
                    display: c.display(),
                    valid: true,
                },
                _ => HotkeyDescription { canonical: s.clone(), display: String::new(), valid: false },
            };
            (action.clone(), d)
        })
        .collect()
}

#[tauri::command]
pub fn describe_hotkeys(
    hotkeys: std::collections::HashMap<String, String>,
) -> std::collections::HashMap<String, HotkeyDescription> {
    describe_bindings(&hotkeys)
}

/// A chord recorded by the WebView (compatibility mode).
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct WebChordOut {
    pub canonical: String,
    pub display: String,
}

/// `KeyboardEvent.code` names (plus `Mouse3`/`Mouse4`/`Mouse5` for mouse
/// buttons) -> the same canonical chord the hook would have recorded. Codes
/// with no binding are dropped; an empty result is an error.
pub fn chord_from_web_codes(codes: &[String]) -> Result<WebChordOut, String> {
    use cliplite_core::hotkey::{Chord, Input, MouseButton};
    let inputs = codes.iter().filter_map(|c| {
        Input::from_web_code(c).or(match c.as_str() {
            "Mouse3" => Some(Input::Mouse(MouseButton::Middle)),
            "Mouse4" => Some(Input::Mouse(MouseButton::X1)),
            "Mouse5" => Some(Input::Mouse(MouseButton::X2)),
            _ => None,
        })
    });
    let chord = Chord::from_inputs(inputs);
    if chord.is_empty() {
        return Err(format!("no bindable key in {codes:?}"));
    }
    Ok(WebChordOut { canonical: chord.to_canonical(), display: chord.display() })
}

/// Convert a chord the WebView recorded (compatibility mode: the hook sent no
/// capture events) to canonical form. Every call means the fallback was used,
/// so it is logged as a warning for the HIL kit to find.
#[tauri::command]
pub fn chord_from_web(codes: Vec<String>) -> Result<WebChordOut, String> {
    let out = chord_from_web_codes(&codes);
    match &out {
        Ok(c) => log::warn!("[hotkeys] capture fallback: recorded in WebView compatibility mode {codes:?} -> {}",
                            c.canonical),
        Err(e) => log::warn!("[hotkeys] capture fallback: {e}"),
    }
    out
}

/// The factory bindings (`Settings::default`), for the UI's Reset button.
#[tauri::command]
pub fn default_hotkeys() -> std::collections::HashMap<String, String> {
    crate::settings::Settings::default().hotkeys
}

/// Re-register global hotkeys from the current settings.
/// Called explicitly after the user confirms changes in the settings panel (SettingsSheet) —
/// NOT on every incremental save (which fires for every slider/dropdown change).
#[tauri::command]
pub fn apply_hotkeys(app: AppHandle, state: State<'_, SettingsState>) -> Result<(), String> {
    let hotkeys = state.0.lock().unwrap().hotkeys.clone();
    crate::reregister_hotkeys(&app, &hotkeys);
    Ok(())
}

// ── Diagnostics ───────────────────────────────────────────────────────────────

/// What Settings → Diagnostics shows.
#[derive(Debug, Serialize)]
pub struct DiagnosticsStatus {
    pub consent: Option<bool>,
    /// False when a stored yes was given under an older policy version: the
    /// consent screen is shown again and nothing is built or sent meanwhile.
    pub consent_version_ok: bool,
    /// False when this build has no diagnostics endpoint: no consent prompt,
    /// no automatic reports, and "Send a report now" is unavailable.
    pub upload_available: bool,
    /// Unix s of the last report or seen-again ping sent.
    pub last_sent: Option<u64>,
    /// Reports waiting to be sent.
    pub pending: usize,
}

fn diagnostics_status_of(app: &AppHandle) -> DiagnosticsStatus {
    let s = settings_of(app);
    let q = diagnostics::queue();
    DiagnosticsStatus {
        consent: s.diagnostics_consent,
        consent_version_ok: s.consent_version_ok(),
        upload_available: diagnostics::queue::upload_enabled(&s.diagnostics_endpoint),
        last_sent: q.last_sent(),
        pending: q.items().len(),
    }
}

/// Store a consent change (memory and disk).
fn store_consent(app: &AppHandle, consent: Option<bool>) -> Result<(), String> {
    let state = app.state::<SettingsState>();
    let mut s = state.0.lock().unwrap();
    s.set_consent(consent);
    s.save().map_err(|e| e.to_string())
}

/// Run blocking work (file and network I/O) on its own thread, never the UI
/// thread or an async worker (the blocking HTTP client must not run there).
async fn off_thread<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("diag-command".into())
        .spawn(move || {
            let _ = tx.send(f());
        })
        .map_err(|e| e.to_string())?;
    rx.await.map_err(|_| "diagnostics task failed".to_string())
}

#[tauri::command]
pub async fn diagnostics_status(app: AppHandle) -> Result<DiagnosticsStatus, String> {
    off_thread(move || {
        // The consent screen is about to show again: drop what an older policy collected.
        let s = settings_of(&app);
        if s.diagnostics_consent == Some(true) && !s.consent_version_ok() {
            diagnostics::queue().purge_below_consent(crate::settings::CURRENT_CONSENT_VERSION);
        }
        diagnostics_status_of(&app)
    })
    .await
}

/// Turn automatic diagnostics on (creates the install identity) or off
/// (clears the queue: nothing already built is sent).
#[tauri::command]
pub async fn set_diagnostics_consent(app: AppHandle, on: bool) -> Result<DiagnosticsStatus, String> {
    let app2 = app.clone();
    off_thread(move || {
        let q = diagnostics::queue();
        if on {
            // Purge first, then record the consent: the moment the new version
            // is stored an uploader pass may run, and nothing from an older
            // policy may still be queued then.
            q.accept_consent(crate::settings::CURRENT_CONSENT_VERSION, || store_consent(&app2, Some(true)))?;
            if let Err(e) = diagnostics::identity::load_or_create(q.root()) {
                log::warn!("diagnostics: identity not created: {e:#}");
            }
            diagnostics::wake_uploader();
        } else {
            store_consent(&app2, Some(false))?;
            q.clear();
        }
        log::info!("diagnostics: automatic reports turned {}", if on { "on" } else { "off" });
        Ok(diagnostics_status_of(&app2))
    })
    .await?
}

#[derive(Debug, Serialize)]
pub struct ReportPreview {
    pub preview_path: String,
}

/// Build a manual report with the user's note and show it in Explorer.
/// Nothing is sent until `confirm_send`.
#[tauri::command]
pub async fn send_report_now(app: AppHandle, note: Option<String>) -> Result<ReportPreview, String> {
    if !diagnostics::queue::upload_enabled(&settings_of(&app).diagnostics_endpoint) {
        return Err("This build can't send reports.".into());
    }
    let path = off_thread(move || diagnostics::build_preview(&app, note)).await?.map_err(|e| format!("{e:#}"))?;
    let preview_path = path.to_string_lossy().into_owned();
    if let Err(e) = clip_files::reveal_in_explorer(&preview_path) {
        log::warn!("diagnostics: preview not shown: {e}");
    }
    Ok(ReportPreview { preview_path })
}

/// The user confirmed the preview: queue it for upload.
#[tauri::command]
pub async fn confirm_send(app: AppHandle, path: String) -> Result<(), String> {
    if !diagnostics::queue::upload_enabled(&settings_of(&app).diagnostics_endpoint) {
        return Err("This build can't send reports.".into());
    }
    off_thread(move || diagnostics::confirm_preview(std::path::Path::new(&path))).await?.map_err(|e| format!("{e:#}"))
}

#[tauri::command]
pub fn open_reports_folder() -> Result<(), String> {
    let dir = diagnostics::queue().reports_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Process::new("explorer").arg(&dir).spawn().map(|_| ()).map_err(|e| format!("Could not open Explorer: {e}"))
}

/// "Delete my data": turn diagnostics off, clear the queue, rotate the
/// identity and delete everything the server holds for the old one (queued
/// and retried when offline).
#[tauri::command]
pub async fn delete_my_data(app: AppHandle) -> Result<diagnostics::queue::DeleteOutcome, String> {
    store_consent(&app, Some(false))?;
    let endpoint = settings_of(&app).diagnostics_endpoint;
    let now = diagnostics::crash::unix_now();
    let outcome = off_thread(move || {
        let q = diagnostics::queue();
        match diagnostics::client::HttpTransport::new() {
            Ok(t) => q.delete_my_data(&t, &endpoint, now),
            Err(e) => {
                log::warn!("diagnostics: HTTP client unavailable, delete queued: {e:#}");
                q.delete_my_data(&diagnostics::client::Offline, &endpoint, now)
            }
        }
    })
    .await?;
    log::info!("diagnostics: delete my data: {outcome:?}");
    Ok(outcome)
}

// ── Utility ───────────────────────────────────────────────────────────────────

#[tauri::command]
pub fn open_path(path: String) -> Result<(), String> {
    #[cfg(windows)] Process::new("explorer").arg(&path).spawn().ok();
    #[cfg(target_os="macos")] Process::new("open").arg(&path).spawn().ok();
    #[cfg(target_os="linux")] Process::new("xdg-open").arg(&path).spawn().ok();
    Ok(())
}

/// Map the UI's format string to an export format (error on anything else).
pub(crate) fn export_args(fmt: &str) -> Result<ExportFormat, String> {
    match fmt {
        "mp4"  => Ok(ExportFormat::Mp4Copy),
        "webm" => Ok(ExportFormat::Webm),
        "gif"  => Ok(ExportFormat::Gif),
        other  => Err(format!("unsupported export format: {other:?}")),
    }
}

/// Run the export synchronously with the given FFmpeg binary.
pub(crate) fn run_export(
    ffmpeg: &std::path::Path, input: &str, output: &str, start: f64, end: f64, format: &str,
) -> Result<(), String> {
    let fmt = export_args(format)?;
    let argv = build_export_command(ffmpeg, std::path::Path::new(input), start, end, fmt, std::path::Path::new(output));
    let mut cmd = Process::new(&argv[0]);
    cmd.args(&argv[1..]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    match cmd.status() {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("FFmpeg export failed ({s})")),
        Err(e) => Err(format!("FFmpeg export failed: {e}")),
    }
}

/// Where a trim of `source` goes: `<stem> (trim).<format>` next to it, with
/// ` (2)`… if taken.
pub(crate) fn export_output_path(
    source: &std::path::Path, format: &str, exists: impl Fn(&std::path::Path) -> bool,
) -> PathBuf {
    let dir = source.parent().unwrap_or(std::path::Path::new("."));
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    clip_files::unique_path(dir, &format!("{stem} (trim)"), format, exists)
}

/// The export path for `source`, skipping names used by a file on disk or by
/// any library row (compared without case), so a stale row never collides.
pub(crate) fn export_target(conn: &rusqlite::Connection, source: &std::path::Path, format: &str) -> PathBuf {
    export_output_path(source, format, |p| {
        p.exists() || library::path_taken(conn, p, None).unwrap_or(false)
    })
}

/// The title a clip shows in the library: the typed title, else
/// `"{app or Desktop} · {HH:MM}"` with `created_at` (stored UTC) in `tz`.
/// Mirrors the frontend's `displayTitle`.
pub(crate) fn export_title_base<Tz: chrono::TimeZone>(
    title: Option<&str>, app: Option<&str>, created_at: &str, tz: &Tz,
) -> String
where Tz::Offset: std::fmt::Display {
    if let Some(t) = title {
        return t.to_string();
    }
    let app = app.unwrap_or("Desktop");
    match chrono::NaiveDateTime::parse_from_str(created_at.trim(), "%Y-%m-%d %H:%M:%S") {
        Ok(utc) => format!("{app} · {}", tz.from_utc_datetime(&utc).format("%H:%M")),
        Err(_) => app.to_string(),
    }
}

/// Trim `[start_time, end_time]` of a library clip into a new file next to
/// it, as MP4 (lossless stream copy), WebM or GIF. The original is never
/// changed. The new file is added to the library (kind `export`, the
/// source's app, title `"<source title or stem> (trim)"`) and returned.
#[tauri::command]
pub async fn export_clip(
    source_clip_id: i64, start_time: f64, end_time: f64, format: String,
) -> Result<library::Clip, String> {
    export_args(&format)?;
    let source = library::get_clip(&db()?, source_clip_id).map_err(|e| e.to_string())?;
    if source.missing {
        return Err("The clip's file is missing.".into());
    }
    let ffmpeg = ffmpeg::find_ffmpeg().map_err(|e| e.to_string())?;
    tauri::async_runtime::spawn_blocking(move || {
        let src = PathBuf::from(&source.filepath);
        let output = export_target(&db()?, &src, &format);
        let out = output.to_string_lossy().into_owned();
        run_export(&ffmpeg, &source.filepath, &out, start_time, end_time, &format)?;

        let meta = probe_file(&out).unwrap_or_else(|_| ClipMeta {
            duration_s: (end_time - start_time).max(0.0),
            width: source.width, height: source.height, fps: source.fps,
            filesize_b: std::fs::metadata(&output).map(|m| m.len() as i64).unwrap_or(0),
            format: format.clone(),
        });
        let base = export_title_base(
            source.title.as_deref(), source.app.as_deref(), &source.created_at, &chrono::Local,
        );
        let title = format!("{base} (trim)");
        let mut clip = library::add_clip_to_db(&out, &meta, "export", source.app.as_deref(), Some(&title))
            .map_err(|e| e.to_string())?;
        if let Some(thumb) = attach_thumbnail(&out, clip.id) {
            clip.thumbnail = thumb;
        }
        Ok(clip)
    })
    .await.map_err(|e| e.to_string())?
}

#[tauri::command(async)]
pub fn generate_thumbnail(filepath: String, clip_id: i64) -> Result<String, String> {
    let ffmpeg = ffmpeg::find_ffmpeg().map_err(|e| e.to_string())?;
    generate_thumb(&ffmpeg, &filepath, clip_id).map_err(|e| e.to_string())
}

// ── Internal helpers ──────────────────────────────────────────────────────────

fn probe_file(filepath: &str) -> anyhow::Result<ClipMeta> {
    let ffprobe = ffmpeg::find_ffprobe()?;
    let out = Process::new(ffprobe)
        .args(["-v","quiet","-print_format","json","-show_streams","-show_format",filepath])
        .stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null())
        .output()?;
    let data: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    let fmt = &data["format"];
    let video = data["streams"].as_array()
        .and_then(|s| s.iter().find(|s| s["codec_type"] == "video"));
    let (w, h, fps) = video.map(|v| (
        v["width"].as_i64().unwrap_or(0),
        v["height"].as_i64().unwrap_or(0),
        parse_fps(v["r_frame_rate"].as_str().unwrap_or("30/1")),
    )).unwrap_or((0, 0, 30.0));
    Ok(ClipMeta {
        duration_s: fmt["duration"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0.0),
        width: w, height: h, fps,
        filesize_b: fmt["size"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0),
        format: fmt["format_name"].as_str().unwrap_or("").into(),
    })
}

fn parse_fps(s: &str) -> f64 {
    s.split_once('/').map(|(n, d)| {
        let n: f64 = n.parse().unwrap_or(30.0);
        let d: f64 = d.parse().unwrap_or(1.0);
        if d != 0.0 { n / d } else { 30.0 }
    }).unwrap_or_else(|| s.parse().unwrap_or(30.0))
}

fn generate_thumb(ffmpeg: &PathBuf, filepath: &str, clip_id: i64) -> anyhow::Result<String> {
    let dir = crate::settings::app_dir().join("thumbnails");
    std::fs::create_dir_all(&dir)?;
    let out = dir.join(format!("{clip_id}.jpg"));
    Process::new(ffmpeg)
        .args(["-y","-ss","0","-i",filepath,"-frames:v","1","-vf","scale=320:-1",
               out.to_str().unwrap_or("")])
        .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
        .output()?;
    Ok(out.to_string_lossy().into())
}

// ── Debug commands ────────────────────────────────────────────────────────────

/// Expose full internal state for debugging.
#[tauri::command]
pub fn get_debug_state(
    hotkey_handle: State<'_, crate::HotkeyListenerHandle>,
    settings: State<'_, SettingsState>,
    recorder: State<'_, RecorderState>,
    overlay: State<'_, crate::overlay::OverlayState>,
) -> serde_json::Value {
    let hotkeys = settings.0.lock().unwrap().hotkeys.clone();
    let is_recording = recorder.0.lock().unwrap().recording_path.is_some();
    let hotkey_status = hotkey_handle.0.lock().unwrap().as_ref().map(|l| l.status());
    let listener_alive = hotkey_status.is_some();

    serde_json::json!({
        "hotkeys": hotkeys,
        "listener_alive": listener_alive,
        "hotkey_status": hotkey_status,
        "is_recording": is_recording,
        "overlay": overlay.debug(),
        "timestamp": chrono::Utc::now().to_rfc3339(),
    })
}

/// Run a hotkey action as if its chord was pressed (debug panel / tests).
/// Goes through the listener's dispatcher, so the action runs in Rust and
/// `hotkey-fired` is emitted exactly as for a real press. Accepts action
/// names (`start`, `replay_save`, ...) and the legacy event suffixes
/// (`start-recording`, ...).
#[tauri::command]
pub fn simulate_hotkey(
    action: String,
    hotkey_handle: State<'_, crate::HotkeyListenerHandle>,
) -> Result<(), String> {
    let action = crate::hotkey_actions::Action::from_any(&action)?;
    log::info!("[debug] simulating hotkey action {}", action.as_str());
    with_listener(&hotkey_handle, |l| l.simulate(action))
}

fn with_listener(
    handle: &crate::HotkeyListenerHandle,
    f: impl FnOnce(&crate::hotkey_listener::HotkeyListener) -> Result<(), String>,
) -> Result<(), String> {
    match handle.0.lock().unwrap().as_ref() {
        Some(l) => f(l),
        None => Err("hotkey listener is not running".into()),
    }
}

/// Start recording a chord for the settings UI. The matcher is paused until
/// the capture ends; progress arrives as `hotkey-capture` events.
#[tauri::command]
pub fn begin_hotkey_capture(hotkey_handle: State<'_, crate::HotkeyListenerHandle>) -> Result<(), String> {
    with_listener(&hotkey_handle, |l| l.begin_capture())
}

#[tauri::command]
pub fn cancel_hotkey_capture(hotkey_handle: State<'_, crate::HotkeyListenerHandle>) -> Result<(), String> {
    with_listener(&hotkey_handle, |l| l.cancel_capture())
}


#[cfg(test)]
#[path = "commands_ipc_tests.rs"]
mod ipc_tests;

#[cfg(test)]
mod export_tests {
    use super::*;
    use cliplite_core::ffmpeg::ExportFormat;

    #[test]
    fn export_args_maps_ui_strings() {
        assert_eq!(export_args("mp4"), Ok(ExportFormat::Mp4Copy));
        assert_eq!(export_args("webm"), Ok(ExportFormat::Webm));
        assert_eq!(export_args("gif"), Ok(ExportFormat::Gif));
    }

    #[test]
    fn export_args_rejects_anything_else() {
        for bad in ["", "MP4", "mkv", "mov", "gif ", "avi"] {
            assert!(export_args(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn export_output_path_sits_next_to_source() {
        use std::path::Path;
        let src = Path::new(r"C:\clips\replay_1.mp4");
        assert_eq!(export_output_path(src, "gif", |_| false), Path::new(r"C:\clips\replay_1 (trim).gif"));
        let taken = Path::new(r"C:\clips\replay_1 (trim).mp4");
        assert_eq!(export_output_path(src, "mp4", |p| p == taken), Path::new(r"C:\clips\replay_1 (trim) (2).mp4"));
    }

    #[test]
    fn export_title_base_matches_displayed_title() {
        let tz = chrono::FixedOffset::east_opt(2 * 3600).unwrap();
        let at = "2026-12-06 10:05:30";
        assert_eq!(export_title_base(Some("My clip"), Some("Valorant"), at, &tz), "My clip");
        assert_eq!(export_title_base(None, Some("Valorant"), at, &tz), "Valorant · 12:05");
        assert_eq!(export_title_base(None, None, at, &tz), "Desktop · 12:05");
        assert_eq!(export_title_base(None, None, "garbage", &tz), "Desktop");
    }

    #[test]
    fn export_target_skips_stale_db_rows() {
        use std::path::Path;
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        library::create_schema(&conn).unwrap();
        let meta = ClipMeta { duration_s: 1.0, width: 1, height: 1, fps: 1.0, filesize_b: 1, format: "mp4".into() };
        // The file is gone but its row is still there (different case).
        let stale = r"Z:\no such dir\REPLAY_1 (TRIM).mp4";
        library::insert_clip(&conn, stale, &meta, "export", None, None).unwrap();
        let src = Path::new(r"Z:\no such dir\replay_1.mp4");
        assert_eq!(export_target(&conn, src, "mp4"), Path::new(r"Z:\no such dir\replay_1 (trim) (2).mp4"));
        assert_eq!(export_target(&conn, src, "gif"), Path::new(r"Z:\no such dir\replay_1 (trim).gif"));
    }

    #[test]
    fn benign_failures_do_not_reach_diagnostics() {
        assert!(is_benign_failure("replay buffer is empty"));
        assert!(is_benign_failure(crate::recorder::NOTHING_NEW));
        assert!(is_benign_failure(BUFFER_INACTIVE));
        assert!(is_benign_failure("not recording"));
        assert!(is_benign_failure(RECORDER_DIED), "reported as a crash instead");
        assert!(is_benign_failure("recorder process exited before answering save_replay"));
        assert!(is_benign_failure("recorder process is not running"));
        assert!(!is_benign_failure("rec"), "short messages are not a prefix match");
        assert!(!is_benign_failure("remux failed (exit code 1): Invalid data"));
        assert!(!is_benign_failure("Failed to spawn recorder: not found"));
    }

    #[test]
    fn apply_decision_table() {
        assert_eq!(apply_decision(true, false), ApplyAction::Restart);
        assert_eq!(apply_decision(true, true), ApplyAction::Defer);
        assert_eq!(apply_decision(false, true), ApplyAction::Defer);
        assert_eq!(apply_decision(false, false), ApplyAction::Nothing);
    }

    /// Real-FFmpeg check of `export_clip` (WebM + GIF). Skips unless
    /// `bin/ffmpeg.exe` and `bin/ffprobe.exe` exist next to the crate.
    #[test]
    fn run_export_webm_gif_mp4_end_to_end() {
        let bin = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("bin");
        let (ff, fp) = (bin.join("ffmpeg.exe"), bin.join("ffprobe.exe"));
        if !ff.exists() || !fp.exists() { eprintln!("skipped: no bundled ffmpeg/ffprobe"); return; }
        let dir = std::env::temp_dir().join(format!("cliplite_export_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src.mp4");
        let st = Process::new(&ff).args(["-y", "-f", "lavfi", "-i", "testsrc=size=640x360:rate=30:duration=3",
            "-f", "lavfi", "-i", "sine=frequency=440:duration=3", "-c:v", "libx264", "-c:a", "aac", "-shortest"])
            .arg(&src).output().unwrap();
        assert!(st.status.success(), "source gen failed");
        let probe = |p: &std::path::Path, entry: &str| -> String {
            let o = Process::new(&fp).args(["-v", "error", "-select_streams", "v:0", "-show_entries", entry,
                "-of", "default=nw=1:nk=1"]).arg(p).output().unwrap();
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        };
        let dur = |p: &std::path::Path| -> f64 {
            let o = Process::new(&fp).args(["-v", "error", "-show_entries", "format=duration", "-of", "default=nw=1:nk=1"])
                .arg(p).output().unwrap();
            String::from_utf8_lossy(&o.stdout).trim().parse().unwrap()
        };
        for (fmt, ext, codec) in [("webm", "webm", "vp9"), ("gif", "gif", "gif"), ("mp4", "mp4", "h264")] {
            let out = dir.join(format!("out.{ext}"));
            run_export(&ff, &src.to_string_lossy(), &out.to_string_lossy(), 0.5, 2.5, fmt).unwrap();
            assert!(out.exists(), "{fmt}: output missing");
            assert_eq!(probe(&out, "stream=codec_name"), codec, "{fmt}: codec");
            let d = dur(&out);
            eprintln!("{fmt}: codec={codec} duration={d:.3}");
            assert!((d - 2.0).abs() < 0.6, "{fmt}: duration {d}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod describe_tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn describes_legacy_and_new_strings() {
        let mut m = HashMap::new();
        m.insert("start".to_string(), "CommandOrControl+Shift+R".to_string());
        m.insert("stop".to_string(), "".to_string());
        m.insert("pause".to_string(), "Bogus+Nope".to_string());
        let d = describe_bindings(&m);
        assert_eq!(d["start"], HotkeyDescription {
            canonical: "Ctrl+Shift+R".into(), display: "Ctrl + Shift + R".into(), valid: true,
        });
        assert!(!d["stop"].valid && d["stop"].display.is_empty());
        assert!(!d["pause"].valid);
    }

    fn codes(c: &[&str]) -> Vec<String> {
        c.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn chord_from_web_codes_builds_canonical_chord() {
        assert_eq!(chord_from_web_codes(&codes(&["ControlRight", "AltLeft", "F12"])), Ok(WebChordOut {
            canonical: "Ctrl+Alt+F12".into(), display: "Ctrl + Alt + F12".into(),
        }));
        assert_eq!(chord_from_web_codes(&codes(&["ControlLeft", "Backquote"])).unwrap().canonical, "Ctrl+Backquote");
        assert_eq!(chord_from_web_codes(&codes(&["ShiftLeft", "Mouse4"])).unwrap().canonical, "Shift+Mouse4");
        assert_eq!(chord_from_web_codes(&codes(&["MetaLeft", "Digit1"])).unwrap().canonical, "Win+1");
        // Unmappable codes are dropped; nothing usable is an error.
        assert_eq!(chord_from_web_codes(&codes(&["Unidentified", "KeyK"])).unwrap().canonical, "K");
        assert!(chord_from_web_codes(&codes(&["Unidentified"])).is_err());
        assert!(chord_from_web_codes(&[]).is_err());
    }

    #[test]
    fn hotkey_display_of_bound_unbound_and_invalid() {
        let mut s = Settings::default();
        let d = hotkey_display(&s, "replay_save").expect("default is bound");
        assert!(d.contains("F12"), "{d}");
        s.hotkeys.insert("replay_save".into(), "not a chord +".into());
        assert_eq!(hotkey_display(&s, "replay_save"), None);
        s.hotkeys.remove("replay_save");
        assert_eq!(hotkey_display(&s, "replay_save"), None);
    }

    #[test]
    fn default_hotkeys_all_parse_and_cover_every_action() {
        let d = crate::settings::Settings::default().hotkeys;
        for a in ["start", "stop", "pause", "replay_toggle", "replay_save", "library"] {
            assert!(d.contains_key(a), "{a}");
        }
        assert!(describe_bindings(&d).values().all(|x| x.valid));
    }
}
