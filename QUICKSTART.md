# ClipLite — Quick Start

## Run in dev mode (recommended)

```powershell
cd "Y:\CODING PROJECTS\LW_Clipper\cliplite-tauri"
powershell -File scripts\fetch-ffmpeg.ps1   # first time only (pinned FFmpeg 8.1.1)
cd apps\desktop
npm install          # first time only
npx tauri dev
```

- Frontend (`.tsx`) changes apply instantly via HMR — no restart needed.
- Rust changes trigger an automatic recompile and restart (~30s).
- DevTools open automatically in debug builds.

## Production build

```powershell
cd "Y:\CODING PROJECTS\LW_Clipper\cliplite-tauri\apps\desktop"
npm run bundle   # release recorder + app; installer ships cliplite-recorder.exe and FFmpeg
```

Outputs to `target/release/`. Both `cliplite.exe` and `cliplite-recorder.exe` must be in the same directory.

## Key files to know

| File | Purpose |
|---|---|
| `src/App.tsx` | Shell: top bar, library, settings panel, global event listeners |
| `src/capture.ts` | `useCapture()`: replay buffer and recording state for the top bar |
| `src/components/LibraryView.tsx` + `library/` | Clip library: sidebar, grid, detail panel, context menu |
| `src/components/settings/` | Settings side panel and its sections (incl. hotkey capture) |
| `src/api.ts` | All `invoke()` wrappers for Tauri commands |
| `apps/desktop/src-tauri/src/hotkey_listener.rs` | Win32 WM_HOTKEY message pump |
| `apps/desktop/src-tauri/src/commands.rs` | All `#[tauri::command]` handlers |
| `apps/desktop/src-tauri/src/lib.rs` | Tauri builder + app setup |
| `apps/desktop/src-tauri/capabilities/default.json` | **Required** Tauri v2 ACL permissions |
| `apps/desktop/src-tauri/tauri.conf.json` | Window config, WebView2 args |
| `~/.cliplite/logs/app.<date>.jsonl` / `recorder.<date>.jsonl` (JSON lines; filter by `cid`) | Backend log, rotated daily, 7 kept |

## Persistent data locations

| Path | Contents |
|---|---|
| `~/.cliplite/settings.json` | App settings |
| `~/.cliplite/library.db` | Clip library (SQLite) |
| `~/.cliplite/thumbnails/` | Clip thumbnails |
| `~/Videos/ClipLite/` | Default recording output |
| `~/.cliplite/logs/app.<date>.jsonl` / `recorder.<date>.jsonl` (JSON lines; filter by `cid`) | Backend log |

## Default hotkeys

| Action | Default |
|---|---|
| Start recording | `Ctrl+Alt+F9` |
| Stop recording | `Ctrl+Alt+F10` |
| Pause/resume | `Ctrl+Alt+F11` |
| Open library | `Ctrl+Alt+F7` |
| Toggle replay buffer | `Ctrl+Alt+F8` |
| Save replay clip | `Ctrl+Alt+F12` |

All hotkeys are configurable in Settings → Hotkeys; press Save in the panel to apply. Saved bindings are kept when defaults change.

## Things that must never be removed

- `CREATE_BREAKAWAY_FROM_JOB` in `commands.rs::spawn_recorder_isolated()` — without it, recording throttles to 17fps inside Tauri's Windows Job Object.
- `#[serde(default)]` on the `Settings` struct in `settings.rs` — without it, all settings reset when any new field is added.
- `apps/desktop/src-tauri/capabilities/default.json` with `"core:default"` — without it, `listen()` throws a permission error and hotkeys silently don't work.
- WASAPI event-driven capture (`AUDCLNT_STREAMFLAGS_EVENTCALLBACK`) in `rec_audio.rs` — `Sleep()` in the audio thread interferes with DWM vsync.
- MKV format for replay buffer temp file — MP4 is unreadable while FFmpeg is writing it.

## Things to never do

- Don't add `hwdownload` to the NVENC pipeline — it caps at ~18fps at 1440p.
- Don't use dshow for mic capture in FFmpeg — it causes the same GPU kernel lock stalls as NVIDIA audio.
- Don't call `detectHwEncoder()` from a component that remounts — it spawns FFmpeg each time. `App.tsx` calls it once.
- Recording status is polled every 3 s by `useCapture` (capture.ts); avoid adding faster polling elsewhere — it adds IPC and GPU scheduler pressure.
- Don't use `std::env::temp_dir()` for named pipe paths — may return an 8.3 short path FFmpeg can't open.
- Don't hardcode audio sample rate as 44100 — read from `IAudioClient::GetMixFormat().nSamplesPerSec`.

## Troubleshooting hotkeys

1. Open Settings → Diagnostics → Debug panel.
2. Click a simulate button — if the Recent Events list shows the event, frontend listeners work.
3. Press a physical hotkey — backend log (`~/.cliplite/logs/app.<date>.jsonl` / `recorder.<date>.jsonl` (JSON lines; filter by `cid`)) should show `"stage":"hotkey.pressed"` then `"stage":"hotkey.dispatched"` with the same `cid`.
4. If browser console shows `event.listen not allowed` — `apps/desktop/src-tauri/capabilities/default.json` is missing or malformed.

## Troubleshooting video stalls

Most common cause: system audio is set to an NVIDIA/GPU audio device. Switch to USB/Realtek audio in the Microphone or System Audio dropdown. The UI tags GPU devices with `⚠ GPU` and shows an orange warning.

See `ARCHITECTURE.md` §10 for the full stall root-cause tree.
