//! In-game pop-ups: a second webview window (`overlay`) that is transparent,
//! topmost, click-through, never activated and excluded from screen capture.
//!
//! Rust drives it: `notify` shows a card, `update_recording` the REC chip,
//! `apply_settings` follows a settings save. The page (overlay.html) sends
//! `overlay_ready` once it listens; notices sent before that are buffered
//! (`NoticeBuffer`) and flushed then.
//!
//! Every `overlay-notice` / `overlay-rec` payload carries an increasing `seq`.
//! After each event it handles while nothing is on screen, the page calls
//! `hide_overlay(seq)` with the last seq it saw; Rust hides only if that is
//! the last seq it sent (no newer event in flight) and the REC chip is off.
//!
//! On Windows older than 10 2004 (build 19041) the window cannot be excluded
//! from capture, so it is not created and pop-ups stay off (the sound cue
//! still works). `get_debug_state().overlay` reports this.
//!
//! The window is shown with `SetWindowPos(HWND_TOPMOST, .., SWP_NOACTIVATE |
//! SWP_SHOWWINDOW)` so a game keeps focus. After `create`, never call Tauri
//! window methods on it (`show`, `set_focus`, `set_position`, `set_size`,
//! `set_always_on_top`, ...): tao believes the window is hidden, and any
//! window-flag change makes it `SW_HIDE` the window and rewrite GWL_EXSTYLE.
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager};

use crate::settings::{Settings, SettingsState};

pub const LABEL: &str = "overlay";
/// Logical size of the overlay window (cards, plus the REC chip above them).
pub const SIZE_LOGICAL: (u32, u32) = (360, 320);
/// Logical distance from the monitor edge.
pub const MARGIN_LOGICAL: u32 = 24;
/// Notices kept while the page is not ready yet; older ones are dropped.
pub const BUFFER_CAP: usize = 10;
/// First Windows build with `WDA_EXCLUDEFROMCAPTURE` (10 2004).
pub const MIN_BUILD_FOR_EXCLUSION: u32 = 19041;
/// Must match `main` exactly, or WebView2 refuses to create the window. Used
/// only if the config somehow has no `main` window args.
const FALLBACK_BROWSER_ARGS: &str = "--disable-gpu --disable-software-rasterizer --disable-gpu-compositing";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Corner {
    TopLeft,
    #[default]
    TopRight,
    BottomLeft,
    BottomRight,
}

/// A monitor rectangle in physical pixels (origin may be negative).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Physical top-left of a `size_logical` window in `corner` of `monitor`,
/// `margin_logical` from its edges, at DPI `scale`.
pub fn place(corner: Corner, monitor: Rect, size_logical: (u32, u32), scale: f64, margin_logical: u32) -> (i32, i32) {
    let (w, h) = physical_size(size_logical, scale);
    let m = (margin_logical as f64 * scale).round() as i32;
    let left = monitor.x + m;
    let top = monitor.y + m;
    let right = monitor.x + monitor.width as i32 - w - m;
    let bottom = monitor.y + monitor.height as i32 - h - m;
    match corner {
        Corner::TopLeft => (left, top),
        Corner::TopRight => (right, top),
        Corner::BottomLeft => (left, bottom),
        Corner::BottomRight => (right, bottom),
    }
}

fn physical_size(size_logical: (u32, u32), scale: f64) -> (i32, i32) {
    ((size_logical.0 as f64 * scale).round() as i32, (size_logical.1 as f64 * scale).round() as i32)
}

/// One pop-up, sent to the page as `overlay-notice`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Notice {
    ClipSaved { id: String, secs: Option<f64>, app: Option<String>, shortcut: Option<String>, thumbnail: Option<String> },
    ThumbnailReady { id: String, thumbnail: String },
    RecordingStarted { app: Option<String> },
    RecordingPaused,
    RecordingResumed,
    RecordingStopped { filename: String },
    BufferOn { secs: u32 },
    BufferOff,
    CaptureRestarted,
    Error { message: String },
}

impl Notice {
    /// Notices that put a card on screen. `ThumbnailReady` only updates one.
    fn adds_card(&self) -> bool {
        !matches!(self, Notice::ThumbnailReady { .. })
    }

    /// Notices that play the sound cue (when `overlay_sound` is on).
    fn has_cue(&self) -> bool {
        crate::sound::Cue::of(self).is_some()
    }
}

/// Recording state for the REC chip, sent as `overlay-rec`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecState {
    pub recording: bool,
    pub paused: bool,
    /// Unix ms when the recording started.
    pub started_at_ms: Option<u64>,
    /// Total ms spent paused so far.
    pub paused_total_ms: u64,
}

/// Layout config for the page (`overlay-config`): which corner it sits in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct OverlayConfig {
    pub corner: Corner,
}

/// Current unix time in ms, for `RecClock`.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Tracks the recording's start and pauses so the REC chip can show elapsed
/// time. Times are unix ms passed in by the caller (pure, testable).
#[derive(Debug, Default, Clone, Copy)]
pub struct RecClock {
    started_at: Option<u64>,
    paused_total: u64,
    paused_since: Option<u64>,
}

impl RecClock {
    pub fn start(&mut self, now: u64) {
        *self = RecClock { started_at: Some(now), ..Default::default() };
    }

    /// True if this changed the state (recording and not already paused).
    pub fn pause(&mut self, now: u64) -> bool {
        if self.started_at.is_some() && self.paused_since.is_none() {
            self.paused_since = Some(now);
            return true;
        }
        false
    }

    /// True if this changed the state (was paused).
    pub fn resume(&mut self, now: u64) -> bool {
        match self.paused_since.take() {
            Some(since) => {
                self.paused_total += now.saturating_sub(since);
                true
            }
            None => false,
        }
    }

    pub fn stop(&mut self) {
        *self = RecClock::default();
    }

    /// The chip state at `now`. While paused, the running pause is included in
    /// `paused_total_ms` (so the page can freeze elapsed time).
    pub fn state(&self, now: u64) -> RecState {
        let Some(started) = self.started_at else { return RecState::default() };
        let running_pause = self.paused_since.map_or(0, |s| now.saturating_sub(s));
        RecState {
            recording: true,
            paused: self.paused_since.is_some(),
            started_at_ms: Some(started),
            paused_total_ms: self.paused_total + running_pause,
        }
    }
}

/// Notices waiting for the page; holds the newest `BUFFER_CAP`.
#[derive(Debug, Default)]
pub struct NoticeBuffer(VecDeque<Notice>);

impl NoticeBuffer {
    pub fn push(&mut self, n: Notice) {
        if self.0.len() == BUFFER_CAP {
            self.0.pop_front();
        }
        self.0.push_back(n);
    }

    pub fn drain(&mut self) -> Vec<Notice> {
        self.0.drain(..).collect()
    }
}

/// An event payload stamped with its sequence number.
#[derive(Debug, Clone, Serialize)]
pub struct Stamped<T> {
    pub seq: u64,
    #[serde(flatten)]
    pub body: T,
}

/// A `hide_overlay(ack)` is honoured only if the page has seen the last event
/// sent (`ack == last_emitted`) and the REC chip is not on screen.
fn should_hide(ack: u64, last_emitted: u64, chip_visible: bool) -> bool {
    !chip_visible && ack == last_emitted
}

/// Whether this Windows build can exclude the overlay from screen capture.
pub fn capture_exclusion_supported(build: u32) -> bool {
    build >= MIN_BUILD_FOR_EXCLUSION
}

#[derive(Default)]
struct Inner {
    /// The window exists and is excluded from capture.
    usable: bool,
    os_build: u32,
    /// The page sent `overlay_ready`.
    ready: bool,
    buffer: NoticeBuffer,
    rec: RecState,
    /// Start/pause times behind `rec`; changed only under this lock, so a
    /// snapshot is taken and applied atomically.
    clock: RecClock,
    /// Seq of the last event sent to the page.
    seq: u64,
    /// We showed the window and have not hidden it since.
    shown: bool,
}

#[derive(Default)]
pub struct OverlayState(Mutex<Inner>);

impl OverlayState {
    /// For `get_debug_state`.
    pub fn debug(&self) -> serde_json::Value {
        let i = self.0.lock().unwrap();
        serde_json::json!({
            "usable": i.usable,
            "os_build": i.os_build,
            "capture_exclusion_supported": capture_exclusion_supported(i.os_build),
            "ready": i.ready,
            "shown": i.shown,
            "seq": i.seq,
        })
    }
}

fn settings(app: &AppHandle) -> Settings {
    app.state::<SettingsState>().0.lock().unwrap().clone()
}

fn active(s: &Settings, i: &Inner) -> bool {
    i.usable && s.overlay_enabled
}

fn chip_visible(s: &Settings, i: &Inner) -> bool {
    active(s, i) && s.overlay_rec_timer && i.rec.recording
}

/// What the page is told about recording: nothing while the timer is off.
fn rec_for_ui(s: &Settings, rec: RecState) -> RecState {
    if s.overlay_rec_timer { rec } else { RecState::default() }
}

// The helpers below run with the state lock held. Seq assignment and the
// posting of show/hide to the main thread happen under the lock, so seq order
// and main-thread order agree. Events are only *queued* (`Out`) there and sent
// after the lock is released: `emit_to` under the lock would deadlock if
// tauri's `tracing` feature were ever enabled (its span handling can re-enter
// code that takes this lock). The page keeps the highest seq it has seen, so
// two events that reach it out of order cannot leave a stale ack.

/// Events to send once the lock is released.
type Out = Vec<(&'static str, serde_json::Value)>;

fn queue<T: Serialize>(i: &mut Inner, out: &mut Out, event: &'static str, body: T) {
    // The seq advances only for a payload that will be sent: an unsent seq
    // would make every later ack look stale and wedge the window.
    let seq = i.seq + 1;
    match serde_json::to_value(Stamped { seq, body }) {
        Ok(v) => {
            i.seq = seq;
            out.push((event, v));
        }
        Err(e) => log::warn!("overlay: serialize {event} failed: {e}"),
    }
}

/// Send queued events. If one is lost the page never acks its seq, so hide a
/// window that has no reason to stay up (no chip) instead of leaving it wedged.
fn send(app: &AppHandle, out: Out) {
    let mut lost = false;
    for (event, payload) in out {
        if let Err(e) = app.emit_to(LABEL, event, payload) {
            log::warn!("overlay: emit {event} failed: {e}");
            lost = true;
        }
    }
    if lost {
        let s = settings(app);
        let state = app.state::<OverlayState>();
        let mut i = state.0.lock().unwrap();
        if i.shown && !chip_visible(&s, &i) {
            hide(app, &mut i);
        }
    }
}

/// Move to the captured monitor's corner and show without activating.
fn show(app: &AppHandle, i: &mut Inner, s: &Settings) {
    let monitors = crate::commands::get_monitors();
    let Some(m) = crate::capture_config::captured_monitor(s, &monitors) else { return };
    let rect = Rect { x: m.x, y: m.y, width: m.width, height: m.height };
    let corner = s.overlay_corner;
    i.shown = true;
    let handle = app.clone();
    // Win32 window calls go to the window's own (main) thread: a cross-thread
    // SetWindowPos would block on it.
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = handle.get_webview_window(LABEL) {
            win32::show_on(&win, rect, corner);
        }
    });
}

fn hide(app: &AppHandle, i: &mut Inner) {
    i.shown = false;
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = handle.get_webview_window(LABEL) {
            win32::hide(&win);
        }
    });
}

/// (show a pop-up, play the sound cue) for `n` under `s`. The cue does not
/// depend on pop-ups being enabled.
pub fn notice_policy(s: &Settings, n: &Notice) -> (bool, bool) {
    (s.overlay_enabled, s.overlay_sound && n.has_cue())
}

/// Show a pop-up for `n` (or queue it until the page is ready), and play the
/// sound cue if enabled, even when pop-ups are off.
pub fn notify(app: &AppHandle, n: Notice) {
    let s = settings(app);
    let (show_popup, sound) = notice_policy(&s, &n);
    if sound {
        crate::sound::cue(&n);
    }
    if !show_popup {
        return;
    }
    let mut out = Out::new();
    {
        let state = app.state::<OverlayState>();
        let mut i = state.0.lock().unwrap();
        if !active(&s, &i) {
            return;
        }
        if !i.ready {
            i.buffer.push(n);
            return;
        }
        if n.adds_card() {
            show(app, &mut i, &s);
        }
        queue(&mut i, &mut out, "overlay-notice", n);
    }
    send(app, out);
}

/// Change the recording clock with `f` (which returns whether it changed
/// anything) and update the REC chip from the result. The snapshot is taken
/// and applied under the overlay lock, so two racing updates cannot leave a
/// stale chip. Shows the window only while recording with the timer on.
/// Returns what `f` returned.
pub fn update_recording(app: &AppHandle, f: impl FnOnce(&mut RecClock) -> bool) -> bool {
    let s = settings(app);
    let mut out = Out::new();
    let changed;
    {
        let state = app.state::<OverlayState>();
        let mut i = state.0.lock().unwrap();
        changed = f(&mut i.clock);
        let rec = i.clock.state(now_ms());
        i.rec = rec;
        if active(&s, &i) && i.ready {
            if chip_visible(&s, &i) {
                show(app, &mut i, &s);
            }
            queue(&mut i, &mut out, "overlay-rec", rec_for_ui(&s, rec));
        }
    }
    send(app, out);
    changed
}

/// Follow a settings save: hide when disabled; otherwise resend the REC state
/// (the timer may have been turned on or off) and re-place on the current
/// corner and captured monitor.
pub fn apply_settings(app: &AppHandle) {
    let s = settings(app);
    let mut out = Out::new();
    {
        let state = app.state::<OverlayState>();
        let mut i = state.0.lock().unwrap();
        if !i.usable {
            return;
        }
        if !s.overlay_enabled {
            if i.shown {
                hide(app, &mut i);
            }
            // A hidden page must stop ticking its REC chip.
            if i.ready {
                queue(&mut i, &mut out, "overlay-rec", RecState::default());
            }
        } else if i.ready {
            if i.shown || chip_visible(&s, &i) {
                show(app, &mut i, &s);
            }
            queue(&mut i, &mut out, "overlay-config", OverlayConfig { corner: s.overlay_corner });
            let rec = rec_for_ui(&s, i.rec);
            queue(&mut i, &mut out, "overlay-rec", rec);
        }
    }
    send(app, out);
}

/// The page listens now: send what was queued and the current REC state.
#[tauri::command]
pub fn overlay_ready(app: AppHandle) {
    let s = settings(&app);
    let mut out = Out::new();
    {
        let state = app.state::<OverlayState>();
        let mut i = state.0.lock().unwrap();
        i.ready = true;
        let queued = i.buffer.drain();
        if !active(&s, &i) {
            return;
        }
        if queued.iter().any(Notice::adds_card) || chip_visible(&s, &i) {
            show(&app, &mut i, &s);
        }
        queue(&mut i, &mut out, "overlay-config", OverlayConfig { corner: s.overlay_corner });
        for n in queued {
            queue(&mut i, &mut out, "overlay-notice", n);
        }
        let rec = rec_for_ui(&s, i.rec);
        queue(&mut i, &mut out, "overlay-rec", rec);
    }
    send(&app, out);
}

/// The page has nothing on screen and has seen events up to `seq`.
#[tauri::command]
pub fn hide_overlay(app: AppHandle, seq: u64) {
    let s = settings(&app);
    let state = app.state::<OverlayState>();
    let mut i = state.0.lock().unwrap();
    if i.shown && should_hide(seq, i.seq, chip_visible(&s, &i)) {
        hide(&app, &mut i);
    }
}

/// Create the hidden overlay window and apply the Win32 styles and capture
/// exclusion. Called once from setup (main thread). On Windows builds that
/// cannot exclude it from capture, no window is created and pop-ups stay off.
pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let build = win32::os_build();
    app.state::<OverlayState>().0.lock().unwrap().os_build = build;
    if !capture_exclusion_supported(build) {
        log::warn!(
            "overlay: disabled; Windows build {build} < {MIN_BUILD_FOR_EXCLUSION} cannot exclude it from capture, \
             so pop-ups would appear in clips (sound cue still works)"
        );
        return Ok(());
    }
    let args = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == "main")
        .and_then(|w| w.additional_browser_args.clone())
        .unwrap_or_else(|| FALLBACK_BROWSER_ARGS.to_string());
    let (w, h) = SIZE_LOGICAL;
    let win = tauri::WebviewWindowBuilder::new(app, LABEL, tauri::WebviewUrl::App("overlay.html".into()))
        .title("ClipLite overlay")
        .inner_size(w as f64, h as f64)
        .transparent(true)
        .decorations(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .focused(false)
        // tao keeps WS_EX_NOACTIVATE in its own style flags with this, so a
        // later style rewrite by tao cannot drop it.
        .focusable(false)
        .visible(false)
        .shadow(false)
        .resizable(false)
        .additional_browser_args(&args)
        .build()?;
    win.set_ignore_cursor_events(true)?;
    let excluded = win32::init(&win);
    if !excluded {
        log::warn!("overlay: disabled; capture exclusion failed, pop-ups would appear in clips");
        // Don't keep a WebView2 alive for a window that is never shown.
        if let Err(e) = win.destroy() {
            log::warn!("overlay: destroying the unusable window failed: {e}");
        }
    }
    app.state::<OverlayState>().0.lock().unwrap().usable = excluded;
    Ok(())
}

#[cfg(windows)]
mod win32 {
    use super::{physical_size, place, Corner, Rect, MARGIN_LOGICAL, SIZE_LOGICAL};
    use tauri::WebviewWindow;
    use windows::Wdk::System::SystemServices::RtlGetVersion;
    use windows::Win32::Foundation::{HWND, POINT};
    use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONEAREST};
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, ShowWindow,
        GWL_EXSTYLE, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE,
        WDA_EXCLUDEFROMCAPTURE, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
    };

    const EX_STYLES: u32 = WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0;

    /// The real OS build number (RtlGetVersion is not manifest-shimmed); 0 if unknown.
    pub fn os_build() -> u32 {
        let mut v = OSVERSIONINFOW { dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
        if unsafe { RtlGetVersion(&mut v) }.is_ok() { v.dwBuildNumber } else { 0 }
    }

    fn hwnd(win: &WebviewWindow) -> Option<HWND> {
        win.hwnd().ok().map(|h| HWND(h.0 as _))
    }

    /// Add the overlay's extended styles if missing (tao rewrites GWL_EXSTYLE
    /// from its own flags on some changes, which would drop TOOLWINDOW).
    fn ensure_styles(h: HWND) {
        unsafe {
            let cur = GetWindowLongPtrW(h, GWL_EXSTYLE);
            let want = cur | EX_STYLES as isize;
            if want != cur {
                SetWindowLongPtrW(h, GWL_EXSTYLE, want);
            }
        }
    }

    /// Apply the styles and capture exclusion; false if exclusion failed.
    pub fn init(win: &WebviewWindow) -> bool {
        let Some(h) = hwnd(win) else {
            log::warn!("overlay: no HWND");
            return false;
        };
        ensure_styles(h);
        match unsafe { SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE) } {
            Ok(()) => true,
            Err(e) => {
                log::warn!("overlay: SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE) failed: {e}");
                false
            }
        }
    }

    /// Effective DPI scale of the monitor containing `r`'s centre.
    fn scale_for(r: Rect) -> f64 {
        let pt = POINT { x: r.x + r.width as i32 / 2, y: r.y + r.height as i32 / 2 };
        let (mut dx, mut dy) = (96u32, 96u32);
        unsafe {
            let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_err() {
                return 1.0;
            }
        }
        dx as f64 / 96.0
    }

    pub fn show_on(win: &WebviewWindow, monitor: Rect, corner: Corner) {
        let Some(hw) = hwnd(win) else { return };
        ensure_styles(hw);
        let scale = scale_for(monitor);
        let (x, y) = place(corner, monitor, SIZE_LOGICAL, scale, MARGIN_LOGICAL);
        let (w, h) = physical_size(SIZE_LOGICAL, scale);
        unsafe {
            // 1: move onto the target monitor without showing, so tao handles
            // WM_DPICHANGED (if the DPI differs) before the final placement.
            if let Err(e) = SetWindowPos(hw, HWND::default(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) {
                log::warn!("overlay: SetWindowPos (move) failed: {e}");
            }
            // 2: final size and position, topmost, shown without activating.
            if let Err(e) = SetWindowPos(hw, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW) {
                log::warn!("overlay: SetWindowPos (show) failed: {e}");
            }
        }
    }

    pub fn hide(win: &WebviewWindow) {
        if let Some(h) = hwnd(win) {
            unsafe {
                let _ = ShowWindow(h, SW_HIDE);
            }
        }
    }
}

#[cfg(not(windows))]
mod win32 {
    use super::{Corner, Rect};
    use tauri::WebviewWindow;
    pub fn os_build() -> u32 { 0 }
    pub fn init(_: &WebviewWindow) -> bool { false }
    pub fn show_on(_: &WebviewWindow, _: Rect, _: Corner) {}
    pub fn hide(_: &WebviewWindow) {}
}

#[cfg(test)]
#[path = "overlay_tests.rs"]
mod tests;
