# ClipLite — In-game pop-ups (overlay)

Status: approved by owner 2026-12-07 · branch `phase2/overlay` (from `phase2/ui-redesign`)

## Intent
When the owner saves a clip or starts or stops recording while gaming, they want to see that it worked without alt-tabbing. The layout was accepted from the redesign mockup: a corner card ("Clip saved · 0:42 · Valorant") plus a small REC timer.

## Approaches
1. **Custom overlay window (chosen).** A transparent, always-on-top, click-through Tauri window that never takes focus and is excluded from screen capture. It draws over borderless and windowed games.
2. Windows native notifications. Rejected: Focus Assist hides them during games, and they can't be styled.
3. A DirectX hook inside the game. Rejected: it is exactly what anti-cheat bans.

## Design
- **The window.** A second Tauri webview window, `overlay`:
  - transparent, undecorated and topmost, with no taskbar entry
  - **never activated**: shown with no-activate; extended styles NOACTIVATE, TOOLWINDOW, TRANSPARENT and LAYERED
  - mouse clicks pass through it
  - `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`, so it never appears in clips
  - placed in a corner of the **captured monitor** (`selected_monitor`); top-right by default, any corner configurable
  - hidden when nothing is on screen
- **Cards.** A card appears for each of these:
  - clip saved, with thumbnail when ready, length, source app and the save shortcut
  - recording started
  - recording paused or resumed
  - recording stopped, with the saved file name
  - replay buffer on or off
  - capture restarted (once per streak, the same gate as the in-app message)
  - errors (save failed, "Nothing new since the last clip", start failed)
- **Card behaviour.** Each card auto-hides after 3 s, with at most 3 stacked; the oldest goes first.
- **REC timer chip.** While recording, a chip in the opposite corner shows `REC m:ss`, or `PAUSED`. It can be turned off.
- **Triggering.** The Rust side triggers every pop-up at the point where the action happens, whether it came from a hotkey, the UI or the tray. This works while the main window is hidden in the tray.
- **Settings ("Overlay" section).**
  - pop-ups on/off (default on)
  - corner (default top-right)
  - REC timer on/off (default on)
  - sound cue on/off (**default off**, because the chime would be recorded into clips that include system audio)
  - The section notes that exclusive-fullscreen games can't show pop-ups, which is what the sound cue is for.

## Non-goals and anti-goals
- **Non-goals:** exclusive-fullscreen pop-ups (impossible without hooking the game), drawing inside the game, interactive buttons on the overlay.
- **Anti-goal: stealing focus.** The overlay must never steal focus; a game minimizing would be a failure.
- **Anti-goal: appearing in clips.**
- **Anti-goal: frame cost.** It must not measurably cost game frames: idle when hidden, no animation loops.

## Left to the builder
- Window creation details and the Win32 calls.
- Whether the overlay is a separate Vite entry (`overlay.html`) or a route.
- How the thumbnail reaches an already-shown card.
- How the sound is played: a short tone generated in memory and played with `PlaySoundW` `SND_MEMORY|SND_ASYNC`. No audio files, and nothing goes through FFmpeg or WASAPI.

## Risks to check on hardware
- WebView2 transparency while the app runs with `--disable-gpu-compositing`. Every window must use the same `additionalBrowserArgs`, or WebView2 refuses to create the second window.
- `WDA_EXCLUDEFROMCAPTURE` needs Windows 10 2004 or later. On older builds the call fails, which is logged; the pop-up might then appear in clips.
- Whether the overlay is excluded from both ddagrab and gfxcapture captures.
