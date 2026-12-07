//! In-game pop-ups: a second webview window (`overlay`) that is transparent,
//! topmost, click-through, never activated and excluded from screen capture.
//!
//! Rust drives it: `notify` shows a card, `set_recording` the REC chip. The
//! page (overlay.html) sends `overlay_ready` once it listens; notices sent
//! before that are buffered (`NoticeBuffer`) and flushed then. The page calls
//! `hide_overlay` when it has nothing left on screen.
//!
//! Never call Tauri `show()` / `set_focus()` on this window: it is shown with
//! `SetWindowPos(HWND_TOPMOST, .., SWP_NOACTIVATE | SWP_SHOWWINDOW)` so a game
//! keeps focus.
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
/// A `hide_overlay` arriving this soon after a notice was sent is stale (the
/// page asked before it got the new card) and is ignored.
const HIDE_GRACE_MS: u64 = 1000;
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
    ClipSaved { id: String, secs: f64, app: Option<String>, shortcut: Option<String>, thumbnail: Option<String> },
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
    /// Notices that play the sound cue (when `overlay_sound` is on).
    fn has_cue(&self) -> bool {
        matches!(self, Notice::ClipSaved { .. } | Notice::RecordingStarted { .. } | Notice::RecordingStopped { .. })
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

/// Whether a `hide_overlay` request should be honoured.
fn should_hide(now_ms: u64, last_notice_ms: Option<u64>, chip_visible: bool) -> bool {
    !chip_visible && last_notice_ms.is_none_or(|t| now_ms.saturating_sub(t) >= HIDE_GRACE_MS)
}

#[derive(Default)]
struct Inner {
    /// The page sent `overlay_ready`.
    ready: bool,
    buffer: NoticeBuffer,
    rec: RecState,
    last_notice_ms: Option<u64>,
}

#[derive(Default)]
pub struct OverlayState(Mutex<Inner>);

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn settings(app: &AppHandle) -> Settings {
    app.state::<SettingsState>().0.lock().unwrap().clone()
}

fn chip_visible(s: &Settings, rec: &RecState) -> bool {
    s.overlay_enabled && s.overlay_rec_timer && rec.recording
}

/// What the page is told about recording: nothing while the timer is off.
fn rec_for_ui(s: &Settings, rec: RecState) -> RecState {
    if s.overlay_rec_timer { rec } else { RecState::default() }
}

/// Show a pop-up for `n` (or queue it until the page is ready), and play the
/// sound cue if enabled, even when pop-ups are off.
#[allow(dead_code)] // wired into the cores in T2
pub fn notify(app: &AppHandle, n: Notice) {
    let s = settings(app);
    if s.overlay_sound && n.has_cue() {
        crate::sound::cue(&n);
    }
    if !s.overlay_enabled {
        return;
    }
    let state = app.state::<OverlayState>();
    let mut inner = state.0.lock().unwrap();
    if !inner.ready {
        inner.buffer.push(n);
        return;
    }
    inner.last_notice_ms = Some(now_ms());
    drop(inner);
    show(app, &s);
    if let Err(e) = app.emit_to(LABEL, "overlay-notice", n) {
        log::warn!("overlay: emit notice failed: {e}");
    }
}

/// Update the REC chip. Shows the window only while recording with the timer on.
#[allow(dead_code)] // wired into the cores in T2
pub fn set_recording(app: &AppHandle, rec: RecState) {
    let s = settings(app);
    let state = app.state::<OverlayState>();
    let mut inner = state.0.lock().unwrap();
    inner.rec = rec;
    if !inner.ready || !s.overlay_enabled {
        return;
    }
    drop(inner);
    if chip_visible(&s, &rec) {
        show(app, &s);
    }
    if let Err(e) = app.emit_to(LABEL, "overlay-rec", rec_for_ui(&s, rec)) {
        log::warn!("overlay: emit rec failed: {e}");
    }
}

/// The page listens now: send what was queued and the current REC state.
#[tauri::command]
pub fn overlay_ready(app: AppHandle) {
    let s = settings(&app);
    let state = app.state::<OverlayState>();
    let mut inner = state.0.lock().unwrap();
    inner.ready = true;
    let queued = inner.buffer.drain();
    let rec = inner.rec;
    if !s.overlay_enabled {
        return;
    }
    if !queued.is_empty() {
        inner.last_notice_ms = Some(now_ms());
    }
    drop(inner);
    if !queued.is_empty() || chip_visible(&s, &rec) {
        show(&app, &s);
    }
    for n in queued {
        if let Err(e) = app.emit_to(LABEL, "overlay-notice", n) {
            log::warn!("overlay: emit notice failed: {e}");
        }
    }
    if let Err(e) = app.emit_to(LABEL, "overlay-rec", rec_for_ui(&s, rec)) {
        log::warn!("overlay: emit rec failed: {e}");
    }
}

/// The page has no card and no chip on screen.
#[tauri::command]
pub fn hide_overlay(app: AppHandle) {
    let s = settings(&app);
    let state = app.state::<OverlayState>();
    let inner = state.0.lock().unwrap();
    if !should_hide(now_ms(), inner.last_notice_ms, chip_visible(&s, &inner.rec)) {
        return;
    }
    drop(inner);
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = handle.get_webview_window(LABEL) {
            win32::hide(&win);
        }
    });
}

/// Create the hidden overlay window and apply the Win32 styles and capture
/// exclusion. Called once from setup (main thread).
pub fn create(app: &AppHandle) -> tauri::Result<()> {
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
    win32::init(&win);
    Ok(())
}

/// Move to the captured monitor's corner and show without activating.
fn show(app: &AppHandle, s: &Settings) {
    let monitors = crate::commands::get_monitors();
    let m = monitors
        .iter()
        .find(|m| m.index == s.selected_monitor)
        .or_else(|| monitors.iter().find(|m| m.is_primary))
        .or_else(|| monitors.first());
    let Some(m) = m else { return };
    let rect = Rect { x: m.x, y: m.y, width: m.width, height: m.height };
    let corner = s.overlay_corner;
    let handle = app.clone();
    // Win32 window calls go to the window's own (main) thread: a cross-thread
    // SetWindowPos would block on it.
    let _ = app.run_on_main_thread(move || {
        let Some(win) = handle.get_webview_window(LABEL) else { return };
        let scale = win
            .available_monitors()
            .ok()
            .and_then(|ms| ms.into_iter().find(|mon| mon.position().x == rect.x && mon.position().y == rect.y))
            .map(|mon| mon.scale_factor())
            .unwrap_or(1.0);
        let pos = place(corner, rect, SIZE_LOGICAL, scale, MARGIN_LOGICAL);
        win32::show_no_activate(&win, pos, physical_size(SIZE_LOGICAL, scale));
    });
}

#[cfg(windows)]
mod win32 {
    use tauri::WebviewWindow;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, ShowWindow,
        GWL_EXSTYLE, HWND_TOPMOST, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, WDA_EXCLUDEFROMCAPTURE,
        WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
    };

    const EX_STYLES: u32 = WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0;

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

    pub fn init(win: &WebviewWindow) {
        let Some(h) = hwnd(win) else {
            log::warn!("overlay: no HWND");
            return;
        };
        ensure_styles(h);
        // Windows 10 2004+; older builds fail and the pop-up may appear in clips.
        if let Err(e) = unsafe { SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE) } {
            log::warn!("overlay: SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE) failed: {e}");
        }
    }

    pub fn show_no_activate(win: &WebviewWindow, (x, y): (i32, i32), (w, h): (i32, i32)) {
        let Some(hw) = hwnd(win) else { return };
        ensure_styles(hw);
        // Twice: moving onto a monitor with another DPI makes the window
        // handle WM_DPICHANGED during the first call, which may resize or
        // move it; the second call puts it back where it belongs.
        for _ in 0..2 {
            if let Err(e) = unsafe { SetWindowPos(hw, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW) } {
                log::warn!("overlay: SetWindowPos failed: {e}");
                return;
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
    use tauri::WebviewWindow;
    pub fn init(_: &WebviewWindow) {}
    pub fn show_no_activate(_: &WebviewWindow, _: (i32, i32), _: (i32, i32)) {}
    pub fn hide(_: &WebviewWindow) {}
}

#[cfg(test)]
#[path = "overlay_tests.rs"]
mod tests;
