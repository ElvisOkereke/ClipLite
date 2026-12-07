# In-game Overlay Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Show pop-ups for clip, recording and buffer events in a click-through, never-focused, capture-excluded overlay window on top of borderless and windowed games.

**Architecture:** Rust owns the overlay. `overlay.rs` creates a hidden second webview window at startup, applies Win32 styles (no-activate, click-through, exclude from capture), positions it on the captured monitor, and exposes `overlay::notify(app, Notice)` plus `overlay::set_recording(app, RecState)`. Those emit events only to the overlay window and show it without activating it. The command cores call them at each action point. A small separate Vite entry (`overlay.html` → `overlay.tsx`) renders the cards and the REC chip, and asks Rust to hide the window when it is empty.

**Tech Stack:** Tauri v2 (`WebviewWindowBuilder`), windows 0.58 (WindowsAndMessaging, Gdi, Media/Audio `PlaySoundW`), React 18 + TS, vitest.

**Spec:** `docs/superpowers/specs/2026-12-07-in-game-overlay-design.md`

## Global Constraints
- **The overlay must never take focus or activate.**
  - Show it with `ShowWindow(SW_SHOWNOACTIVATE)`, or `SetWindowPos(HWND_TOPMOST, …, SWP_NOACTIVATE|SWP_SHOWWINDOW)`. Never use Tauri `show()`/`set_focus()` on it.
  - Extended styles: `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_LAYERED`.
  - Set `set_ignore_cursor_events(true)`.
- **The overlay must not appear in clips:** `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE /*0x11*/)`. If it fails (Windows older than 10 2004), log a warning and continue.
- **WebView2 arguments:** the overlay window uses exactly the same `additionalBrowserArgs` as `main` (`--disable-gpu --disable-software-rasterizer --disable-gpu-compositing`). Mismatched arguments make window creation fail.
- **Settings defaults:**
  - `overlay_enabled: true`
  - `overlay_corner: "top-right"` (`"top-left"|"top-right"|"bottom-left"|"bottom-right"`)
  - `overlay_rec_timer: true`
  - `overlay_sound: false`
  - Use serde defaults so existing settings files load; `settings_version` stays.
- **Behaviour:**
  - Card lifetime is 3000 ms, with at most 3 cards; the oldest is evicted.
  - The REC chip sits in the corner diagonally opposite the cards.
  - Margin is 24 px from the monitor edge, scaled by DPI.
  - The overlay window is 360×320 logical px for cards. The chip is rendered in the same window only when the chip's corner shares a side with the cards' corner. Otherwise use a second tiny window or reposition; this choice is left to the builder, and the simplest valid option is to place the chip in the *same* corner stack, above the cards.
- **No input injection or screen-takeover tests.** The owner may be gaming. Verify with:
  - `CARGO_TARGET_DIR=target/ui RUSTFLAGS=-Dwarnings cargo build --workspace` and `cargo test --workspace`
  - `apps/desktop`: `npm run typecheck`, `npm test`, `npm run build`
- Pin new npm dependencies exactly (none expected).
- Commits end with a blank line, then `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus
1. **Spamming the save hotkey** (5 presses in 2 s): no more than 3 cards, no crash, and the window hides after the last card expires. (T3 reducer test `caps_at_three_evicts_oldest`; T1 `hide_overlay` command called when the list empties.)
2. **The captured monitor changes in settings, or the monitor's DPI differs:** the overlay moves to the new monitor's corner on the next notice. (T1 `place()` tests with DPI 1.5 and a negative-origin secondary monitor.)
3. **Overlay disabled in settings:** no window is shown and no events are sent, but the sound cue still plays if enabled. (T2 `notice_policy` test.)
4. **Main window hidden in the tray:** pop-ups still appear, because Rust triggers them. (T2 wiring in the cores, not the frontend; reviewer checks this.)
5. **A notice before the overlay window has loaded** (startup save): it is queued and shown, not lost. (T1: Rust buffers notices until the overlay emits `overlay-ready`; test the pure buffer.)

---

### Task 1: Overlay window infrastructure (Rust + Vite entry)

**Files:**
- Create: `apps/desktop/src-tauri/src/overlay.rs` (+ `overlay_tests.rs`), `apps/desktop/overlay.html`, `apps/desktop/src/overlay/main.tsx` (minimal renderer for now: list notices as text)
- Modify:
  - `lib.rs`: create the overlay at setup and register the commands
  - `settings.rs`: the four new fields and their defaults
  - `apps/desktop/vite.config.ts`: multi-page `build.rollupOptions.input` with `main: index.html`, `overlay: overlay.html`
  - `capabilities/default.json`: `"windows": ["main", "overlay"]`
  - `Cargo.toml`: windows features if missing
  - `types.ts`: Settings fields

**Interfaces (Produces):**
- `pub enum Corner { TopLeft, TopRight, BottomLeft, BottomRight }`, with serde kebab-case strings as in Global Constraints.
- `pub fn place(corner: Corner, monitor: Rect /*physical px*/, size_logical: (u32,u32), scale: f64, margin_logical: u32) -> (i32, i32)`: the physical top-left position. It handles negative monitor origins.
- `pub enum Notice` (serde-tagged `kind`; field names camelCase toward the UI):
  - `ClipSaved { id: String, secs: f64, app: Option<String>, shortcut: Option<String>, thumbnail: Option<String> }`
  - `ThumbnailReady { id: String, thumbnail: String }`
  - `RecordingStarted { app: Option<String> }`
  - `RecordingPaused`
  - `RecordingResumed`
  - `RecordingStopped { filename: String }`
  - `BufferOn { secs: u32 }`
  - `BufferOff`
  - `CaptureRestarted`
  - `Error { message: String }`
- `pub struct RecState { recording: bool, paused: bool, started_at_ms: Option<u64>, paused_total_ms: u64 }`
- `pub fn notify(app: &AppHandle, n: Notice)`:
  - reads Settings
  - if `overlay_enabled`: repositions on the captured monitor (existing monitor enumeration in commands.rs), shows without activating, and `emit_to("overlay", "overlay-notice", n)`. If the overlay hasn't sent `overlay-ready` yet, it buffers instead.
  - in both cases, if `overlay_sound` is on and the notice is ClipSaved, RecordingStarted or RecordingStopped, it plays the cue (T2 implements the sound; T1 leaves a `sound::cue()` stub call).
- `pub fn set_recording(app, RecState)`: emits `overlay-rec`. It shows the window only if `overlay_rec_timer` is on and a recording is running.
- Tauri commands:
  - `overlay_ready()`: flushes buffered notices and the current RecState
  - `hide_overlay()`: called by the UI when nothing is visible and no chip is shown
- Pure `NoticeBuffer` (`push`, `drain`, with a cap of 10, keeping the newest).
- Window build: label `overlay`, url `overlay.html`, `transparent(true)`, `decorations(false)`, `always_on_top(true)`, `skip_taskbar(true)`, `focused(false)`, `visible(false)`, `shadow(false)`, `resizable(false)`, the same browser args as main. Then the Win32 styles and display affinity from Global Constraints.

- [ ] **Step 1: Failing tests:**
  - `place_top_right_primary` (monitor 0,0,1920,1080, scale 1, size 360×320, margin 24 gives (1536,24))
  - `place_bottom_left_scaled` (scale 1.5: margin 36, height 480)
  - `place_negative_origin` (monitor −1920,0,1920,1080, top-left gives (−1896,24))
  - `buffer_caps_at_ten_keeps_newest`
  - `notice_serializes_tagged` (ClipSaved JSON has `"kind":"clipSaved"` and `"secs"`)
  - `settings_defaults_overlay` (old settings JSON without the fields loads the defaults)
- [ ] **Step 2:** Run `cargo test -p cliplite`. Expected: FAIL.
- [ ] **Step 3:** Implement, including the Vite multi-page config and a minimal `overlay/main.tsx` that listens for `overlay-notice` and `overlay-rec` and calls `overlay_ready` on mount. The overlay page body background must be fully transparent (`html,body{background:transparent}`).
- [ ] **Step 4:** Run the full verification set. Expected: green. `npm run build` must output both `index.html` and `overlay.html` in `dist`.
- [ ] **Step 5:** Commit `feat(overlay): capture-excluded, never-focused overlay window`.

### Task 2: Wire events and sound

**Files:**
- Modify: `commands.rs` (cores), `hotkey_actions.rs`, `recorder.rs` (engine-restarted path), `source_app.rs` usage
- Create: `apps/desktop/src-tauri/src/sound.rs` (+ tests)

**Interfaces:**
- Consumes: T1 `notify`, `set_recording`, `Notice`, `RecState`.
- Produces:
  - Calls at these points. Each is made once, in the core function, regardless of trigger (hotkey, UI or tray):
    - replay save success → `ClipSaved` (id = the new clip's path, the secs, app and the bound `replay_save` display string via the hotkey describe function), then `ThumbnailReady` when `add_clip_in_background` attaches the thumbnail
    - save failure → `Error`, with the friendly message already used for "Nothing new since the last clip"
    - recording start → `RecordingStarted` + `set_recording`
    - pause/resume → notice + `set_recording`
    - stop → `RecordingStopped{filename}` + `set_recording(not recording)`
    - buffer on/off → `BufferOn`/`BufferOff`
    - engine restarted with `notify=true` → `CaptureRestarted`
    - start failure → `Error`
  - `pub fn notice_policy(settings: &Settings, n: &Notice) -> (bool /*show*/, bool /*sound*/)`: pure, used by `notify`.
  - `sound::tone_wav(freq_hz: u32, ms: u32, sample_rate: u32) -> Vec<u8>`: a valid 16-bit mono PCM WAV with a 5 ms fade in and out.
  - `sound::cue(kind)` plays it asynchronously with `PlaySoundW(ptr, None, SND_MEMORY|SND_ASYNC|SND_NODEFAULT)`. Keep the buffer alive in a `static OnceLock` per cue: ClipSaved 880 Hz 90 ms, RecordingStarted 660 Hz 90 ms, RecordingStopped 440 Hz 120 ms.
- [ ] **Step 1: Failing tests:**
  - `notice_policy_disabled_overlay_still_sounds_if_enabled`
  - `notice_policy_sound_only_for_save_start_stop`
  - `tone_wav_header_and_length` (RIFF/WAVE/fmt/data, data length = `sr*ms/1000*2`)
  - `tone_wav_fades` (first and last samples are near 0)
- [ ] **Step 2:** Run `cargo test -p cliplite`. Expected: FAIL.
- [ ] **Step 3:** Implement the wiring and sound.
- [ ] **Step 4:** Run the verification set. Expected: green.
- [ ] **Step 5:** Commit `feat(overlay): pop-ups for clip/recording/buffer events; optional sound cue`.

### Task 3: Overlay UI and settings section

**Files:**
- Rewrite: `apps/desktop/src/overlay/main.tsx`
- Create: `apps/desktop/src/overlay/OverlayApp.tsx`, `overlay/cards.ts` (+ `cards.test.ts`), `overlay/overlay.css`, `apps/desktop/src/components/settings/OverlaySection.tsx`
- Modify: `components/settings/SettingsSheet.tsx` (add the section), section FIELDS (coverage test), `settingsDiff.ts` (overlay fields don't restart capture: add a test)

**Interfaces:**
- Consumes: T1 events `overlay-notice` (Notice JSON) and `overlay-rec` (RecState JSON), commands `overlay_ready` and `hide_overlay`. `format.ts` `formatClock`. The Graphite tokens: copy the needed custom properties into `overlay.css`, so the overlay bundle doesn't import the main `styles.css`.
- Produces `cards.ts`, pure:
  - `type Card = { key: string; notice: Notice; expiresAt: number }`
  - `addCard(cards, notice, now) -> Card[]`: cap 3, evict the oldest, 3000 ms lifetime. `ThumbnailReady` updates the matching ClipSaved card instead of adding one.
  - `expire(cards, now) -> Card[]`
  - `cardText(n: Notice) -> { title: string; detail?: string; tone: "ok"|"info"|"error" }`
    - ClipSaved → `"Clip saved"`, `"0:42 · Valorant · Ctrl+Alt+F12"`
    - RecordingStarted → `"Recording started"`
    - RecordingStopped → `"Recording saved"`, the filename
    - Paused/Resumed → `"Recording paused"`, `"Recording resumed"`
    - BufferOn → `"Replay buffer on"`, `"Last 3:00"`
    - BufferOff → `"Replay buffer off"`
    - CaptureRestarted → `"Capture restarted"`
    - Error → `"Couldn't do that"`, the message
- Behaviour:
  - Cards follow the mockup's in-game toast (dark translucent card, thumbnail 64×36, accent progress bar showing the remaining life).
  - The REC chip shows a red dot and `REC m:ss`, or `PAUSED`, computed from RecState, updated once per second while recording. There is no rAF loop.
  - The window calls `hide_overlay` when there are no cards and no chip.
  - `prefers-reduced-motion` turns off the slide-in.
- `OverlaySection`:
  - the four settings
  - corner picker as four radio buttons
  - the note: "Games in exclusive fullscreen can't show pop-ups. Turn on the sound cue to hear when a clip is saved. The sound will also be recorded in clips that include system audio."
- [ ] **Step 1: Failing tests** in `cards.test.ts`:
  - `caps_at_three_evicts_oldest`
  - `expires_after_3000ms`
  - `thumbnail_updates_existing_card`
  - `cardText` for ClipSaved with and without app/shortcut, and for Error
  - Also `captureChanged` is false for each overlay field.
- [ ] **Step 2:** Run `npm test`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the verification set. Expected: green.
- [ ] **Step 5:** Commit `feat(overlay): pop-up cards, REC chip, overlay settings`.
