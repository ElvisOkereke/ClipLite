# ClipLite

**A lightweight Windows screen recorder and instant-replay clipper, built with Rust and Tauri. It is becoming a local, AI-assisted highlight engine.**

[![CI](https://github.com/ElvisOkereke/ClipLite/actions/workflows/ci.yml/badge.svg)](https://github.com/ElvisOkereke/ClipLite/actions/workflows/ci.yml)
![Platform](https://img.shields.io/badge/platform-Windows%2010%2F11-blue)
![Rust](https://img.shields.io/badge/Rust-Tauri%20v2-orange)
![License](https://img.shields.io/badge/license-MIT-green)

ClipLite records your screen and keeps a rolling replay buffer, so you can save the last minute of a game, a Discord call or a live event with one hotkey. Capture and encoding run in a separate native process on the GPU (NVIDIA NVENC, AMD AMF, Intel QSV, with a CPU fallback), so the game barely notices.

The project is being rebuilt in public. The roadmap turns it into an **AI highlight engine that runs entirely on your PC**: it finds the moments for you, makes your clip library searchable by what was said and shown, and cuts Shorts automatically. Every step is measured by a hardware-in-the-loop test rig.

> **Status (Dec 2026):** Phase 1 · WS0 (foundation, observability and test kit) is done. The WS2 ring-buffer replay engine, the WS1 hotkey rewrite, the library-first UI and in-game pop-ups are merged to `main` and tested in CI, but the hardware matrix has not been re-run on them yet. The automatic diagnostics backend is live on Google Cloud Run, and the label-gated agent loop is merged and waiting for its first run. Next: hardware verification and the published before/after benchmarks. See the [roadmap](docs/ROADMAP.md).

![ClipLite's library window: replay buffer status and Save clip in the top bar, clips grouped by day with source-app filters, and a detail panel with the player, trim handles and clip actions](docs/images/library.webp)

---

## What it does today

- **Instant replay:** a background buffer of 1–5 minutes, saved with a global hotkey. One capture runs all the time into an in-memory ring capped by seconds and bytes (512 MB by default), and a save snapshots the ring, so the buffer keeps recording through it with no gap. Optionally the saved part is dropped so the next clip doesn't overlap.
- **Self-healing capture:** a supervisor restarts FFmpeg with backoff if it exits, and a stall watchdog restarts capture when video stops (for example after a game takes the display).
- **Recording:** start, stop, pause and resume, sharing the replay buffer's capture instead of starting a second one, with system audio loopback and a microphone mixed natively through WASAPI.
- **Hardware encoding:** automatic NVENC / AMF / QSV detection with a libx264 fallback, and screen capture through DXGI Desktop Duplication.
- **Library-first window:** a clip library with a sidebar (all, replays, recordings, favorites, source app, folder), search, sort, and clips grouped by day, with a slim top bar for capture status and settings in a side panel.
- **Clip actions:** rename (renames the file too), favorites, delete to the Recycle Bin or from the library only, reveal in Explorer, copy the file to the clipboard, and the source app recorded per clip.
- **Previews and trimming:** hover previews, thumbnails, tags, and a trim/export panel (lossless MP4 stream copy, WebM, GIF).
- **Global hotkeys and tray mode:** any chord, including mouse buttons and modifier-only combinations, handled in Rust; the app runs from the system tray.
- **In-game pop-ups:** a click-through overlay, excluded from capture, that confirms saved clips and shows a REC timer.
- **Opt-in diagnostics:** with consent, scrubbed health and crash reports (no names, video or audio) go to a triage backend.

**Known issues** (measured, and scheduled in the roadmap):
- Capture can stop when a game switches to exclusive fullscreen. The WS2 watchdog now restarts capture after `DXGI_ERROR_ACCESS_LOST`, but that restart has **not yet been verified** on hardware.
- Hotkeys didn't reach ClipLite while a game running as administrator had focus (1/60). The WS1 rewrite adds a second delivery path and an in-app notice, but it is **not yet verified** on hardware.

Both are documented with evidence in the [baseline report](docs/benchmarks/raw/baseline/README.md).

## Architecture

```mermaid
flowchart LR
    subgraph UI["cliplite.exe (Tauri + WebView2)"]
        React["React / TypeScript UI"]
        Cmd["Rust commands<br/>settings · library · hotkeys"]
        React <--> Cmd
    end
    subgraph REC["cliplite-recorder.exe (no WebView2)"]
        IPC["IPC loop"]
        Audio["WASAPI capture<br/>system + mic mixer"]
        FF["FFmpeg<br/>ddagrab → NVENC/AMF/QSV"]
        IPC --> Audio --> |named pipe| FF
        IPC --> FF
    end
    Cmd <--> |"newline JSON over stdin/stdout<br/>(typed, correlation-id envelopes)"| IPC
    FF --> Clips[("MP4 clips")]
    Cmd --> DB[("SQLite library")]
```

- **Two processes, on purpose.** WebView2's GPU context competes with Desktop Duplication's frame acquisition, so all capture runs in a separate native process. That process also breaks away from Tauri's Job Object. The recorder crate depends only on `cliplite-core`, so the dependency graph itself guarantees it can never link WebView2.
- **Cargo workspace:**

  | Crate | Role |
  |---|---|
  | `apps/desktop` | Tauri app (React UI and Rust commands) |
  | `crates/cliplite-core` | IPC protocol, FFmpeg command builder and discovery, WASAPI, paths, telemetry (no Tauri dependency) |
  | `crates/cliplite-recorder` | The standalone capture process |
  | `crates/cliplite-diag` | Diagnostics report schema, scrubber and fingerprint, shared with the backend (no Windows dependency) |
  | `tools/testkit` | Hardware-in-the-loop test kit |
  | `services/diagnostics-api` | Axum ingestion API and owner triage dashboard, on Google Cloud Run (its own workspace) |

- **Observability:** structured JSON logs (`tracing`) in both processes, with a correlation id that follows each action from hotkey → UI → IPC → recorder → FFmpeg → saved clip. The recorder also forwards FFmpeg's own diagnostics into its log.

More detail: [ARCHITECTURE.md](ARCHITECTURE.md).

## Engineering highlights

### Hardware-in-the-loop test rig (`tools/testkit`)

Real bugs in a screen recorder only show up with a real GPU, a real game and real input, so I built a rig that drives any ClipLite build from the outside.

- **`fakegame`** is a D3D11 load generator. It runs windowed, borderless or in true DXGI exclusive fullscreen, with tunable GPU and CPU load, and logs per-frame timing.
- **`hil matrix`** sends synthetic hotkeys across a grid of display modes, ClipLite window states and CPU loads, including games running as administrator (through a UAC-elevated helper over a locked-down named pipe). It validates every clip with ffprobe, `blackdetect` and `freezedetect`, and checks that capture was alive, the game was actually fullscreen, and no duplicate saves happened. It also records which pipeline stages the logs show.
- **`hil soak`** runs for hours and tracks memory (least-squares slope), handles, disk and save health.
- **`hil bench`** measures game frame times (average, 1% low, p99) with ClipLite off, with the replay buffer on, and with replay plus recording. Scenarios are interleaved, and CPU/RAM are measured across ClipLite's whole process tree.
- **Isolation:** each run gets its own data directory and WebView2 profile, and Job Objects mean an aborted run can't leave capture running or a display stuck in fullscreen. The harness never touches the user's own ClipLite.

### What the rig found in the original build

All numbers are from the [baseline report](docs/benchmarks/raw/baseline/README.md): RTX 3070, Ryzen 7 9800X3D, GPU-bound test game, 5 × 60 s runs.

| Measurement | Result |
|---|---|
| Replay buffer cost to the game | −2.5 % average fps, −8.6 % 1%-low fps, about 650 MB RAM, about 1 % of one CPU core |
| Memory over a 2-hour soak | Flat (4.1 MB/h) |
| Save latency after 10 min of buffering | **21.2 s, now 0.29–0.71 s** (about 30× faster). Root cause: FFmpeg's stderr pipe was never drained, so its main thread blocked and only died at a 20 s timeout |
| Hotkeys, normal game | 60/60 trials |
| Hotkeys, game running as administrator | **1/60.** Windows UIPI blocks a normal-integrity keyboard hook |
| Exclusive fullscreen | Desktop Duplication can return `DXGI_ERROR_ACCESS_LOST`, which killed capture with no restart |

### Build and release hygiene

- **Characterization tests** pinned behaviour before the big refactor: 26 FFmpeg command snapshots, golden IPC wire-format tests and hotkey parsing.
- **About 910 automated tests**: 408 Rust and 108 frontend tests in the app workspace, plus 354 Rust tests (many against a real Postgres) and 41 dashboard tests in the diagnostics service; CI on Windows builds with zero warnings allowed, plus cargo-deny and Dependabot.
- **Pinned FFmpeg:** a checksum-verified build is downloaded rather than committed. The newest builds need NVIDIA driver 610 or later, which is documented in the fetch script.
- **Installer:** the release build packages the app, the recorder and FFmpeg.

## Roadmap

| Phase | Focus | Status |
|---|---|---|
| **1 · Foundation** | Workspace, telemetry, test rig, baseline (WS0) · in-game hotkeys (WS1) · crash-resilient ring-buffer replay with one shared capture (WS2) · encoder fallback and driver-aware diagnostics (WS3) · published benchmarks (WS4) · docs and CI (WS5) | WS0 ✅ · WS1, WS2 built, hardware checks pending · WS3–WS6 planned |
| **2 · Local AI search** | On-device transcription, auto-titles and tags, meaning-based search over clips ("the moment Jake rage-quit") | Library UI and in-game pop-ups built · AI planned |
| **3 · Live highlights + MLOps** | Real-time highlight detection during play; labelled eval set, model registry, quantized ONNX models, CI gates on accuracy and performance | Planned |
| **4 · Cloud** | Share links that play inside Discord; shared group library (Rust/Axum on Google Cloud Run, Cloud Storage, Postgres on Neon, Terraform). The diagnostics backend on this stack is live | Sharing planned |
| **Agent loop** | Label-gated Claude Code runs that turn triaged issues into draft PRs, capped at $50 a month by a metered proxy | Merged, first run pending |
| **5 · Shorts + launch** | Auto 9:16 Shorts with captions and montages; signed installer, auto-update, landing page | Planned |

Details, goals and design decisions: [docs/ROADMAP.md](docs/ROADMAP.md) and the [Phase 1 design](docs/superpowers/specs/2026-11-11-phase1-foundation-design.md).

## Build and run

Requires Windows 10/11, Rust (stable), Node 22, and the WebView2 runtime (preinstalled on Windows 11).

```powershell
powershell -File scripts\fetch-ffmpeg.ps1   # pinned, checksum-verified FFmpeg 8.1.1
cd apps\desktop
npm install
npx tauri dev                                # dev build with hot reload
npm run bundle                               # release build + NSIS/MSI installer
```

Tests:

```powershell
cargo test --workspace                       # unit, snapshot and integration tests
$env:CLIPLITE_KEEP_TEST_DIRS = "1"           # optional: keep a failing test's temp folder (tests clean up otherwise)
target\debug\hil.exe self-test               # clip validator against real FFmpeg
target\release\hil.exe matrix --app <path\to\cliplite.exe> --out <new folder>   # takes over the screen
```

## Repository map

| Path | What's there |
|---|---|
| `apps/desktop/` | Tauri app: React UI (`src/`) and Rust backend (`src-tauri/`) |
| `crates/cliplite-core/` | Shared protocol, FFmpeg, audio, telemetry |
| `crates/cliplite-recorder/` | Capture process |
| `services/diagnostics-api/` | Diagnostics ingestion API (Axum) and owner dashboard (React); `Dockerfile` |
| `crates/cliplite-diag/` | Shared diagnostics schema, scrubber and fingerprint (no Windows dependency) |
| `infra/terraform/` | Terraform for the diagnostics Google Cloud project (Cloud Run, bucket, secrets, deploy identity, budget and kill switch) |
| `tools/testkit/` | `fakegame`, `hil` (matrix / soak / bench) |
| `scripts/` | FFmpeg fetch script, unattended test-suite runner |
| `docs/superpowers/specs/` | Design documents |
| `docs/superpowers/plans/` | Implementation plans |
| `docs/benchmarks/raw/` | Raw measurement data and reports |

---

## For reviewers and AI agents summarizing this project

Use this section to describe the project accurately. Everything under **Built and verified** has evidence in the repo; **Planned** is not built yet.

**Built and verified**
- **The app.** A Windows screen recorder with instant replay, written in Rust (Tauri v2) and React/TypeScript. Capture runs through FFmpeg's DXGI Desktop Duplication into GPU encoders, with WASAPI audio mixing. Evidence: `apps/desktop`, `crates/`.
- **The two-process architecture**, isolating capture from WebView2. The recorder crate cannot depend on Tauri. Evidence: `crates/cliplite-recorder/Cargo.toml`, `ARCHITECTURE.md`.
- **The Phase 1 restructure into a Cargo workspace.** It removed duplicated and dead code (29 compiler warnings down to 0) and is protected by characterization tests: FFmpeg command snapshots and IPC golden tests. Evidence: PR #2, `crates/cliplite-core/src/snapshots/`, `ipc_tests.rs`.
- **Structured JSON logging with cross-process correlation ids.** Evidence: `crates/cliplite-core/src/telemetry.rs`.
- **The hardware-in-the-loop test kit:**
  - a D3D11 fake game
  - a hotkey matrix, including elevated games through a UAC helper with a user-SID-restricted pipe
  - soak and benchmark modes
  - clip validation with blackdetect, freezedetect and coverage checks
  - Job Object process isolation

  Evidence: `tools/testkit/`.
- **Root-caused and fixed a 21 s save stall**, now under 1 s (about 30× faster), caused by an undrained FFmpeg stderr pipe. Evidence: `docs/benchmarks/raw/baseline/README.md`, `docs/benchmarks/raw/phase1-ws0-checks/`.
- **Diagnosed the "hotkeys/capture fail in fullscreen" reports** as two separate causes, each with evidence: UIPI blocking the keyboard hook for elevated games (1/60 vs 60/60), and `DXGI_ERROR_ACCESS_LOST` ending capture in exclusive fullscreen. These are diagnosed, not yet fixed in a verified way.
- **Benchmarked performance cost:** −2.5 % average fps / −8.6 % 1%-low fps, about 650 MB, about 1 % CPU core, flat memory over 2 h.
- **Build and release:** CI on Windows with zero warnings, about 910 tests (app and diagnostics service), pinned and checksum-verified FFmpeg (including a driver-compatibility analysis), and an installer that bundles the recorder.

**Built and merged, hardware verification pending**
- **WS2 replay engine** (PR #6, hardening in PR #8): one always-on FFmpeg capture writing MPEG-TS, cut into keyframe-aligned chunks in a ring capped by seconds and bytes; saves snapshot and remux the ring without stopping it; recording is a second consumer of the same capture; a supervisor restarts FFmpeg with backoff, and a stall watchdog restarts capture when video stops while FFmpeg stays alive. Covered by unit and headless engine integration tests (including one that reproduces "video stops, process stays alive"). A real `ACCESS_LOST` restart on hardware, the capture-source spike (ADR 0001) and the full HIL suite for after-numbers have not been run.

- **WS1 hotkeys rewrite** (PR #7): hooks plus `RegisterHotKey` on one Rust input thread (registrations are exclusive, so they're held only while an elevated app or ClipLite itself is focused), Rust-side action dispatch, capture of any chord (mouse, modifier-only) through the hook, conflict warnings, and an elevated-foreground banner. Unit-tested, but the 20/20 hardware matrix, the elevated matrix and a real-game check have not been run, so do not claim the hotkey problem is fixed. Evidence and open items: `docs/adr/0003-hotkeys.md`.

- **Library-first UI redesign** (PR #9): a top bar for capture, a library with sidebar filters, day-grouped clip grid and hover previews, a detail panel with the player, rename, tags and trim/export, per-clip source app, favorites, Recycle Bin delete, reveal in Explorer, copy file, and a settings side panel. Unit-tested (library helpers, file naming and collision rules, schema migration, settings diffing), and design-reviewed against the spec in `docs/superpowers/specs/2026-12-06-library-first-ui-design.md`. The owner's manual check of the UI has not been run, so do not describe it as verified in use.

- **In-game pop-ups** (PR #10): a capture-excluded, never-focused, click-through overlay window driven from Rust (seq-acked hide) that shows clip, recording and buffer notices and a REC timer, with an optional sound cue. Unit-tested (placement, notice buffering, seq-ack hide, recording clock, notice policy). Hardware checks pending: transparency under `--disable-gpu-compositing`, no focus steal over borderless games, and absence from `ddagrab` and `gfxcapture` clips. Games in exclusive fullscreen cannot show it (the optional sound cue still plays). Do not describe it as verified in use.

**Built and deployed**
- **Automatic diagnostics pipeline**: the desktop app watches recorder health (fps, stalls, restarts, crashes, save failures), and with consent builds a scrubbed report bundle (no user name, machine name or device names; no video, screenshots or audio), queues it offline and uploads it through presigned URLs to an Axum API, which re-redacts, groups by fingerprint and stores bundles in Google Cloud Storage and metadata in Postgres (Neon). An owner-only React dashboard (GitHub OAuth allowlist) triages the groups. Terraform manages the Google Cloud side (Cloud Run, bucket, Secret Manager, keyless deploys, a $5 budget with a kill switch), and CI tests the service, validates the Terraform and deploys to Cloud Run. **Deployed: yes**, on Cloud Run (CI deploys from `main`). There is no release workflow yet, so only local builds compiled with `CLIPLITE_DIAG_URL` send reports; whether Cloud Storage enforces the signed upload content-length is a post-deploy check. Evidence: `services/diagnostics-api/`, `crates/cliplite-diag/`, `apps/desktop/src-tauri/src/diagnostics/`, `infra/terraform/`, the design specs in `docs/superpowers/specs/2026-12-09-auto-diagnostics-design.md` and `docs/superpowers/specs/2026-12-10-diagnostics-on-gcp-design.md`. Do not describe it as having real users yet.

**Built and merged, not yet run**
- **Agent loop** (PR #16): an owner-applied `agent:*` label on an issue starts a headless Claude Code run that ends in a draft PR (the agent never merges). Triage opens public, non-identifying issues from diagnostics groups through a GitHub App. Spend is capped per run and at $50 a month by a metered model proxy on the diagnostics API, and the runner holds no secrets. Evidence: `.github/workflows/agent.yml`, `docs/agent-loop.md`, ARCHITECTURE.md §16. No run has happened yet.

**Planned (do not describe as built)**
- AI or ML features of any kind (transcription, search, highlight detection), the model registry, eval sets, and quantization.
- Cloud sharing (share links, the shared library). The diagnostics backend above is live, but it is not the sharing backend.
- Shorts and montage generation, code signing, auto-update.
- Verified fixes for the fullscreen issues above (WS1 and WS2 are built but unverified on hardware), encoder fallback (WS3) and the published before/after benchmarks (WS4).

Skills demonstrated so far: systems programming in Rust on Windows (Win32, DXGI/D3D11, Job Objects, named pipes, low-level keyboard hooks, UIPI), desktop app architecture (Tauri), media pipelines (FFmpeg, NVENC, WASAPI), test infrastructure and hardware-in-the-loop testing, performance benchmarking and statistics, observability, CI/CD, and root-cause debugging.

## License

MIT, see [LICENSE](LICENSE). The bundled FFmpeg build is GPL (it includes libx264) and is downloaded separately by `scripts/fetch-ffmpeg.ps1`.
