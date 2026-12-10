# Automatic Diagnostics & Triage Dashboard Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** ClipLite detects capture and stability problems, builds scrubbed diagnostic reports, and uploads them automatically after one-time consent. A Rust/Axum service ingests and groups them, and an owner-only dashboard lets the owner triage them.

**Architecture:**
- A shared pure crate (`cliplite-diag`) defines the report schema, the API contract, scrubbing, fingerprints, clip-timing analysis and leak scanning.
- The recorder measures health from TS frame PTS. The desktop app probes system info, evaluates triggers, builds and queues reports, and uploads through presigned R2 URLs.
- A separate Cargo workspace (`services/diagnostics-api`) holds the Axum API, Postgres via sqlx, the S3/R2 client, GitHub OAuth, and a React dashboard.
- Terraform manages R2 and Neon, `fly.toml` deploys to Fly, and GitHub Actions runs CI and deploys.

**Tech Stack:** Rust (serde, regex, sha2, zip), Tauri v2, windows 0.58 (DXGI, registry), Axum 0.7/0.8, sqlx (Postgres), an S3 presign crate, oauth2, tower, React 18 + Vite + TS, Terraform (cloudflare and neon providers), Fly.io, GitHub Actions.

**Spec:** `docs/superpowers/specs/2026-12-09-auto-diagnostics-design.md`. Read §2, §4 and §7a in full.

## Global Constraints
- **Privacy:**
  - Nothing personal leaves the PC unscrubbed: Windows user name (long and 8.3 forms), home path, machine name, audio device names, emails, IPs.
  - No video, screenshots or audio are ever uploaded.
  - Nothing is sent without consent. Turning it off stops all sending.
  - Fixtures use synthetic names only, e.g. user `Jane Q Doe` with 8.3 form `JANEQD~1` and machine `TEST-PC-01`.
- **No secrets in the client or the repo.** Server secrets come only from env (Fly secrets or GitHub Actions secrets).
- **Report bundle limits:** max 5 MB, logs capped at 3 MB (trimmed from the oldest end), health ring 300 samples at 1 Hz.
- **Triggers:**
  - fps below 80% of target for 30 s
  - more than 10 stalls per minute; a stall is a PTS gap longer than 4 frame intervals
  - 3 or more engine restarts within 10 min
  - any crash
  - any save failure
  - 3 or more failures of the same action within 10 min
  - Suppressed for 15 s after an engine start or restart, while the buffer is off, and for fps/stalls when the capture source is `gfxcapture`.
  - Each trigger fires once per episode and re-arms after 5 min of health.
- **Upload queue and de-duplication:**
  - Queue: max 20 reports or 50 MB, oldest dropped first, exponential backoff 1 min → 1 h.
  - De-dup: same fingerprint and app version from the same install within 24 h sends a `seen-again` ping only.
- **API:**
  - Upload URL expiry 10 min, with content-length enforced.
  - Dashboard download URL expiry 5 min.
  - Rate limits: per install 30 requests/hour, per IP 120 requests/hour.
  - Unknown `schema_version` is rejected.
  - The dashboard allowlist comes from env `DASHBOARD_GITHUB_USER_IDS`. If it is empty, everyone is rejected (fail closed).
- **Retention:** bundles 90 days (R2 lifecycle), metadata 1 year.
- **The desktop app must never block, stall or nag** because of diagnostics. Diagnostics work runs off the UI thread, and network failure is silent apart from logs.
- **Repo layout:**
  - `services/diagnostics-api` is its own Cargo workspace, excluded from the root workspace.
  - `crates/cliplite-diag` has no `windows` dependency.
- **Do not run the app, `tauri dev` or anything that opens windows or injects input** (the owner may be gaming).
- **Verification:**
  - Root: `CARGO_TARGET_DIR=<repo>/target/ui RUSTFLAGS=-Dwarnings cargo build --workspace && cargo test --workspace`
  - `apps/desktop`: `npm run typecheck && npm test && npm run build`
  - Server: `cd services/diagnostics-api && cargo test` (DB tests use `#[sqlx::test]` and are skipped when `DATABASE_URL` is unset; CI provides Postgres), plus `npm run build` in its `dashboard/`
- Pin new npm dependencies exactly. Rust dependencies use caret versions with `Cargo.lock` committed.
- Commits end with a blank line, then `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Check `git status` for build artifacts before committing.

## Review Focus
1. **The user name shows up in an unexpected spelling:** lowercase, forward slashes (`C:/Users/Jane Q Doe/`), URL-encoded (`Jane%20Q%20Doe`), JSON-escaped (`C:\\Users\\Jane Q Doe`), or 8.3. Every one is scrubbed. (T1 `scrub_variants` test.)
2. **The server is unreachable for days:** the queue stays within its caps, the app is unaffected, consent state persists, and the queue drains once the server is back. (T4 `queue_caps_and_backoff` test with a fake transport.)
3. **An abusive or broken client** is rejected with 4xx and stores nothing:
   - an oversized manifest
   - a bogus `schema_version`
   - an upload that never completes (expires; the report row is reaped after 24 h)
   - `complete` without an object in R2
   - `seen-again` or `DELETE` with the wrong secret
   - a burst over the rate limit
   (T5 handler tests.)
4. **Health false positives** don't trigger:
   - a static desktop with ddagrab (frames are still duplicated at full fps)
   - pausing a recording
   - the 15 s window after a restart
   - `gfxcapture` low fps
   (T3 trigger tests.)
5. **"Delete my data" while a report is uploading:** server data is deleted. The client rotates its id and secret and clears its queue. A late `complete` for the old id is rejected. (T5 `complete_after_delete_rejected` and T4 `delete_rotates_and_clears_queue`.)

---

### Task 1: `cliplite-diag` shared crate

**Files:** Create `crates/cliplite-diag/` (`Cargo.toml`, `src/lib.rs`, `schema.rs`, `api.rs`, `scrub.rs`, `fingerprint.rs`, `timing.rs`, `leak.rs`, tests). Modify the root `Cargo.toml` workspace members.

**Produces (exact names):**
- **`schema.rs`:**
  - `pub const SCHEMA_VERSION: u32 = 1;`
  - `ReportManifest { schema_version, report_local_id: String, install_id: String, app_version: String, git_sha: String, created_at: String /*RFC3339 UTC*/, trigger: Trigger, system: SystemInfo, settings: serde_json::Value, health: Vec<HealthSample>, clip_timing: Option<ClipTiming>, note: Option<String>, fingerprint_inputs: FingerprintInputs }`
  - `Trigger { kind: TriggerKind, detail: String }`, where `TriggerKind` is one of `LowFps | Stalls | RestartStorm | Crash | SaveFailed | RepeatedFailure | Manual`
  - `SystemInfo { os_build: String, cpu: String, ram_mb: u64, gpus: Vec<GpuInfo{vendor: GpuVendor, name, driver_version, drives_display: bool}>, displays: Vec<DisplayInfo{width, height, refresh_hz: f64, scale: f64, adapter_index: usize, primary: bool}>, hybrid: bool, encoder_detected: String, encoder_used: String, capture_source: String }`
  - `HealthSample { t: u64 /*unix s*/, target_fps: f64, actual_fps: f64, stalls: u32, ring_secs: f64 }`
  - `ClipTiming { nominal_fps: f64, actual_fps: f64, frames: u64, span_s: f64, gap_histogram: Vec<(u32 /*gap in frame intervals*/, u64 /*count*/)>, largest_gaps_ms: Vec<f64> }`
- **`api.rs`:**
  - `CreateReportRequest { manifest: ReportManifest, bundle_bytes: u64, install_secret_hash: String /*hex sha256, first report registers*/ }`
  - `CreateReportResponse { report_id: String, upload_url: String, expires_in_s: u32 }`
  - `CompleteRequest {}`
  - `SeenAgainRequest { fingerprint: String, app_version: String, count: u32 }`
  - Header `Authorization: Bearer <install_secret>` for `seen-again` and `DELETE`.
  - Paths: `POST /v1/reports`, `POST /v1/reports/{id}/complete`, `POST /v1/reports/seen-again`, `DELETE /v1/installs/{install_id}`.
- **`scrub.rs`:**
  - `Scrubber::new(known: KnownSecrets { user_name, home_dir, home_dir_short, machine_name, audio_devices: Vec<String> })` and `fn scrub(&self, s: &str) -> String`.
  - Exact-value replacement (case-insensitive) covering the variants in Review Focus #1, with the longest values first. Then the generic patterns from `leak.rs`.
  - Placeholders: `<user>`, `<home>`, `<machine>`, `<mic-N>`/`<speaker-N>` (device index), `<email>`, `<ip>`.
- **`leak.rs`:** `fn find_leaks(s: &str) -> Vec<Leak{kind, span}>` and `fn redact_leaks(s: &str) -> (String, usize)`. Generic patterns: `[A-Za-z]:[\\/]+Users[\\/]+(?!<user>)[^\\/<>\s"]+`, `\\?\` user paths, emails, IPv4/IPv6.
- **`fingerprint.rs`:**
  - `pub const FINGERPRINT_VERSION: u32 = 1;`
  - `FingerprintInputs { trigger: TriggerKind, fps_bucket: FpsBucket /*Ok|B50_80|B25_50|Lt25*/, gpu_vendor: GpuVendor, hybrid: bool, encoder: String, capture_source: String, error_template: Option<String> }`
  - `fn error_template(msg: &str) -> String` replaces numbers, hex, quoted strings and paths with `<n>`, `<hex>`, `<str>`, `<path>`.
  - `fn fps_bucket(actual: f64, target: f64) -> FpsBucket`
  - `fn fingerprint(i: &FingerprintInputs) -> String` returns `"v1:" + hex(sha256(canonical json))`.
- **`timing.rs`:** `fn clip_timing(pts_90k: &[i64], nominal_fps: f64) -> ClipTiming`. It sorts, computes gaps in frame intervals (rounded), a histogram capped at 30+ intervals, and the top 8 largest gaps in ms.

- [ ] **Step 1: Failing tests:**
  - `scrub_variants`: every Review Focus #1 form of `Jane Q Doe` / `JANEQD~1` / `TEST-PC-01` / the device `Microphone (Fancy USB Mic)` is replaced, and unrelated text is unchanged.
  - `scrub_longest_first`: the home path wins over the user name.
  - `leak_finds_unscrubbed_user_path` and `leak_ignores_placeholder_path`.
  - `error_template_normalizes`: `"failed at C:\\x\\y.mp4 after 1234 ms (0x887a0026)"` gives `"failed at <path> after <n> ms (<hex>)"`.
  - `fps_bucket_edges`: 0.8 is Ok, 0.79 is B50_80, 0.5 is B50_80, 0.49 is B25_50, 0.24 is Lt25.
  - `fingerprint_stable_and_versioned`: same inputs give the same id, which starts with `v1:`; changing the encoder changes it.
  - `clip_timing_matches_manual`: synthetic PTS of 60 fps bursts with 500 ms gaps give `actual_fps` ≈ the expected value and the histogram has the expected buckets.
  - `manifest_roundtrip_and_rejects_unknown_version_helper`: `fn check_version(v) -> Result`.
- [ ] **Step 2:** `cargo test -p cliplite-diag`. Expected: FAIL.
- [ ] **Step 3:** Implement. Dependencies: serde, serde_json, regex, sha2, hex. Do not depend on `chrono` unless needed.
- [ ] **Step 4:** Run the root verification. Expected: green.
- [ ] **Step 5:** Commit `feat(diag): shared report schema, API contract, scrubber, fingerprint, clip timing`.

### Task 2: Recorder health measurement, clip timing and crash records

**Files:** `crates/cliplite-core/src/ts.rs` (frame PTS hook), `crates/cliplite-core/src/ipc.rs` (`Event::Health`, a `ReplaySaved.clip_timing` field), `crates/cliplite-recorder/src/engine.rs`, new `crates/cliplite-recorder/src/health.rs`, the recorder `main.rs` (panic hook), and tests.

**Produces:**
- `TsChunker` exposes the video frames it has seen: each video PES with PUSI is one frame, and its PTS is recorded. Either an `fn drain_frame_pts(&mut self) -> Vec<i64>` or a callback. No allocation per frame beyond amortised Vec growth.
- `health::HealthMeter`:
  - `on_frame(pts)` and `fn tick(now_unix_s, target_fps, ring_secs) -> HealthSample`, called once per second by the engine. It measures `actual_fps` from frames in the last second and counts stalls (PTS gaps above 4 intervals).
  - It holds a 300-entry ring.
  - `fn reset()` on epoch change.
- `Event::Health { sample: HealthSample, capture_source: String, epoch: u32 }`, unsolicited, once per second while the engine runs.
- At save, the engine computes `ClipTiming` from the snapshot's video-frame PTS (`cliplite_diag::timing::clip_timing`) and returns it in `ReplaySaved { …, clip_timing: Option<ClipTiming> }`, with a serde default.
- Panic hook (recorder): writes `app_dir()/crash/recorder-<unix>.json` `{ when, message, location, backtrace }`, then lets the process exit.
- [ ] **Step 1: Failing tests:**
  - `health_counts_frames_and_stalls` (synthetic PTS)
  - `health_static_ddagrab_full_fps` (evenly spaced PTS → no stalls)
  - `ts_chunker_reports_video_frame_pts` on the existing fixture `sample_2s.ts` (frame count matches ffprobe's count for that file; hard-code the known number after computing it once with our ffprobe and noting it in the test)
  - `replay_saved_carries_clip_timing` (engine_it with the test pattern)
  - the existing engine tests stay green
- [ ] **Step 2:** `cargo test -p cliplite-core -p cliplite-recorder`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the root verification. Expected: green.
- [ ] **Step 5:** Commit `feat(recorder): health from frame PTS, clip timing on save, crash records`.

### Task 3: Desktop: system info, triggers and report builder

**Files:** new `apps/desktop/src-tauri/src/diagnostics/` (`mod.rs`, `sysinfo.rs` (Windows), `triggers.rs`, `report.rs`, tests), `commands.rs` (feed events), `lib.rs`, and `Cargo.toml` (zip, windows features).

**Consumes:** T1 types and `Scrubber`; T2 `Event::Health` and `ReplaySaved.clip_timing`.

**Produces:**
- **`sysinfo::probe() -> SystemInfo`:**
  - OS build via RtlGetVersion. CPU name and RAM. GPUs via DXGI `EnumAdapters1`, with vendor from the PCI vendor id (0x10DE NVIDIA, 0x1002 AMD, 0x8086 Intel). Driver version from the adapter's registry `DriverVersion`, or `CheckInterfaceSupport` UMD version.
  - Displays via `EnumOutputs` per adapter, with refresh rate from `EnumDisplaySettings` and DPI scale.
  - `hybrid` = more than one adapter and the primary display not driven by the adapter used for encoding.
  - The encoder and capture source come from current state. Cache the result for 10 min.
- **`triggers::TriggerEngine`** (pure):
  - `on_health(sample, capture_source, buffer_on, since_engine_start_s) -> Option<Trigger>`
  - `on_event(ev: DiagEvent /*RestartObserved|SaveFailed{msg}|ActionFailed{action,msg}|Crash{...}*/, now) -> Option<Trigger>`
  - Implements the thresholds, suppression and once-per-episode re-arm from Global Constraints.
- **`report::build(trigger, ctx) -> Result<PathBuf /*zip in app_dir()/reports/pending/*/>`:**
  - Bundle contents: `manifest.json`; `system.json` (inside the manifest is fine); `settings.json` (scrubbed); `health.json`; `logs/app.log` and `logs/recorder.log` (since app start, scrubbed, 3 MB cap, oldest trimmed); and `clip_timing.json` when present.
  - `KnownSecrets` is built from the env (`USERNAME`, `USERPROFILE` long and short via `GetShortPathNameW`, `COMPUTERNAME`) plus the current audio device names.
  - The 5 MB cap is enforced by trimming logs further.
  - `fingerprint_inputs` are filled in.
- **Crash detection:**
  - The desktop app sets its own panic hook, writing `crash/app-<unix>.json`.
  - An unclean-shutdown marker `app_dir()/running.lock` is created at start and removed on clean exit. If it is present at the next start, that produces a Crash trigger with the last log lines.
  - Recorder crash records in `crash/` are picked up at startup and sent once.
- [ ] **Step 1: Failing tests:**
  - triggers: `low_fps_after_30s`, `suppressed_first_15s_after_restart`, `no_trigger_when_buffer_off`, `gfxcapture_fps_ignored`, `once_per_episode_rearm_after_5min`, `restart_storm_3_in_10min`, `repeated_failure_3_same_action`
  - report: `report_scrubs_everything` (synthetic logs and settings containing the fixture secrets; unzip and assert no secret string appears in any entry) and `report_respects_size_caps`
  - sysinfo: `vendor_from_pci_id`, plus a pure `hybrid_flag` function test
- [ ] **Step 2:** `cargo test -p cliplite`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the root verification. Expected: green.
- [ ] **Step 5:** Commit `feat(desktop): diagnostics triggers, system probe, scrubbed report bundles, crash markers`.

### Task 4: Desktop: consent, settings, queue and upload client

**Files:** `apps/desktop/src-tauri/src/diagnostics/{queue.rs, client.rs, identity.rs}`, `settings.rs` (fields), `commands.rs` (commands), `lib.rs`; frontend `apps/desktop/src/components/ConsentModal.tsx`, `components/settings/DiagnosticsSection.tsx`, `api.ts`, `types.ts`, the settings `FIELDS` declarations; `docs/privacy.md`.

**Consumes:** T1 `api.rs` contract; T3 `report::build`.

**Produces:**
- **Settings:**
  - `diagnostics_consent: Option<bool>` (None = never asked)
  - `diagnostics_endpoint: String`. The default comes from the build-time env `CLIPLITE_DIAG_URL`; empty means uploading is disabled.
- **`identity`:** install id (UUID v4) and secret (32 random bytes, hex) stored in `app_dir()/diag_identity.json`. Created at first consent. `fn rotate()`.
- **`queue`:**
  - Pending zips plus a sidecar `{fingerprint, app_version, attempts, next_try}`.
  - Caps and backoff come from Global Constraints.
  - The de-dup ledger `sent.json` maps (fingerprint, app_version) to last_sent, with a 24 h window. Within the window, send `seen-again` with a count instead of the report.
  - The `Transport` trait allows a fake in tests.
- **`client`:**
  - Flow: `POST /v1/reports` (with `install_secret_hash` = sha256 hex of the secret), then PUT the zip to `upload_url`, then `POST complete`. `seen-again` and `DELETE` carry the bearer secret.
  - Runs on a background task. 10 s timeouts. Never on the UI thread.
- **Commands:**
  - `set_diagnostics_consent(bool)`
  - `send_report_now(note: Option<String>) -> {preview_path}`: builds the report, opens it for preview in Explorer, and the UI confirms before sending.
  - `confirm_send(path)`
  - `open_reports_folder()`
  - `delete_my_data()`: deletes on the server (best effort; if offline, queues the delete), turns consent off, clears the queue, rotates the identity.
- **UI:**
  - `ConsentModal` is shown once settings have loaded, when `diagnostics_consent == None`. Copy:
    - Title "Help fix problems automatically?"
    - Body: what's sent (system info, scrubbed logs, settings, capture health; game names included) and what's never sent (video, screenshots, audio, your name or PC name).
    - A link to the privacy notice.
    - Buttons **Turn on** (primary) and **Not now**. Closing counts as Not now.
  - `DiagnosticsSection`: the switch, Send a report now (note field), Open reports folder, Delete my data (in-app confirmation), and a "Last sent: …" line.
- **`docs/privacy.md`:** what is collected, why, retention (90 days for bundles, 1 year for metadata), how to turn it off and delete, and contact via a GitHub issue. Plain language.
- [ ] **Step 1: Failing tests:**
  - Rust: `queue_caps_and_backoff`, `dedup_sends_seen_again_within_24h`, `new_app_version_sends_full_report`, `delete_rotates_and_clears_queue`, `no_upload_without_consent`, `endpoint_empty_disables_upload`, all using a fake transport.
  - TS: `DiagnosticsSection` FIELDS coverage, and `consentNeeded(settings)` as a pure function.
- [ ] **Step 2:** `cargo test -p cliplite` and `npm test`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the root verification and the npm checks. Expected: green.
- [ ] **Step 5:** Commit `feat(desktop): diagnostics consent, settings, offline queue and upload client`.

### Task 5: Ingestion API (`services/diagnostics-api`)

**Files:** a new workspace `services/diagnostics-api/` (`Cargo.toml` with a path dependency on `../../crates/cliplite-diag`, `src/main.rs`, `config.rs`, `routes/ingest.rs`, `storage.rs` (S3/R2 client trait plus an in-memory fake), `db.rs`, `ratelimit.rs`, `grouping.rs`, `migrations/0001_init.sql`, tests); `docker-compose.dev.yml` (postgres:16 plus minio, for local use); `.github/workflows/diagnostics-api.yml` (ubuntu, Postgres service, cargo test, dashboard build). Root `Cargo.toml`: `exclude = ["services/diagnostics-api"]`.

**Produces:**
- **Config from env:** `DATABASE_URL`, `R2_ENDPOINT`, `R2_BUCKET`, `R2_ACCESS_KEY_ID`, `R2_SECRET_ACCESS_KEY`, `PUBLIC_BASE_URL`, `SESSION_KEY`, `GITHUB_CLIENT_ID`, `GITHUB_CLIENT_SECRET`, `DASHBOARD_GITHUB_USER_IDS`. Startup fails clearly if a required var is missing.
- **Tables:**
  - `installs(id, secret_hash, created_at, deleted_at)`
  - `groups(id, fp_version, fingerprint, title, status, note, issue_url, first_seen, last_seen, report_count, install_count)`
  - `reports(id, install_id, group_id, app_version, git_sha, trigger, manifest jsonb, object_key, state /*pending|complete|redacted*/, server_redacted bool, created_at, completed_at)`
  - `report_seen(install_id, fingerprint, app_version, count, last_seen)`
- **Ingest handlers:**
  - Validates the schema version and a 64 KB manifest cap.
  - Registers the install, or checks it against the stored secret hash.
  - Computes the fingerprint server-side with `cliplite-diag` (it never trusts a client-supplied fingerprint) and upserts the group.
  - Presigns a PUT with a content-length condition and a 10 min expiry.
- **`complete`:** HEADs the object (it must exist and its size must match), downloads it, unzips, runs `leak::redact_leaks` on every text entry, and re-uploads a cleaned copy if anything was found (deleting the original and setting `server_redacted`). It then marks the report complete.
- **Background reaper:** deletes `pending` reports older than 24 h, and their objects.
- **`DELETE /v1/installs/{id}`:** checks the bearer secret, deletes the install's objects and rows, and marks `deleted_at`. Later requests for that id return 410.
- **Rate limiting:** per install and per IP (token buckets in memory; fine on one Fly machine).
- **`GET /healthz`.**
- [ ] **Step 1: Failing tests (in-memory storage fake; DB tests `#[sqlx::test]`):** every case in Review Focus #3 and #5, plus `fingerprint_computed_server_side`, `complete_redacts_leaks_and_flags`, `seen_again_increments`, `rate_limit_429`, `unknown_schema_400`.
- [ ] **Step 2:** `cargo test` in `services/diagnostics-api` (with a local `DATABASE_URL` if docker is available; otherwise rely on CI for the DB tests and note it). Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the server verification. Expected: green. Push the branch so CI runs the DB tests; it must be green.
- [ ] **Step 5:** Commit `feat(diag-api): ingestion API with presigned uploads, server-side redaction, grouping`.

### Task 6: Dashboard

**Files:** `services/diagnostics-api/src/routes/{auth.rs, dashboard_api.rs}`, a static file service for `dashboard/dist`; `services/diagnostics-api/dashboard/` (Vite + React + TS; reuse the Graphite tokens; charts as plain SVG with no chart library; tests with vitest).

**Produces:**
- **Auth:**
  - GitHub OAuth flow `/auth/login` → `/auth/callback`. The allowlist is checked against the numeric GitHub user id; an empty list rejects everyone.
  - Session is a signed, HttpOnly, Secure, SameSite=Lax cookie lasting 7 days. `/auth/logout`.
  - Every `/api/*` and dashboard route requires a session; requests without one get 401, or a redirect for pages.
- **API:**
  - `GET /api/groups?status=&since=`
  - `GET /api/groups/{id}`, returning shared attributes (the most common GPU, driver and version breakdowns) and its reports
  - `PATCH /api/groups/{id}` (status, note, issue_url)
  - `GET /api/reports/{id}` (manifest)
  - `GET /api/reports/{id}/download`, which redirects to a presigned GET with a 5 min expiry
- **Views:**
  - **Groups:** a table with title, status chip, report and install counts, last seen, versions and a 14-day sparkline.
  - **Group detail:** attribute breakdowns plus the reports list.
  - **Report detail:**
    - manifest panels: system, trigger, settings
    - an fps-over-time SVG chart with target line and stall markers
    - the clip-timing histogram
    - a log viewer that loads entries from the bundle via a server endpoint which unzips the bundle server-side and returns log lines, with search and a level filter
    - a download button
  - **Login page:** links to the privacy notice.
- [ ] **Step 1: Failing tests:**
  - Rust: `allowlist_empty_rejects`, `non_allowlisted_rejected`, `api_requires_session`, `download_presign_expires_5min`.
  - TS: the pure chart scale and sparkline functions, and log filter.
- [ ] **Step 2:** Run the tests. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the server verification plus `npm run build` and `npm test` in the dashboard. Expected: green.
- [ ] **Step 5:** Commit `feat(diag-api): owner-only triage dashboard`.

### Task 7: Infrastructure, deploy, docs and the owner checklist

**Files:** `infra/terraform/` (providers `cloudflare/cloudflare` and `kislerdm/neon`; R2 bucket `cliplite-diagnostics` with a 90-day lifecycle rule and CORS for the PUT; Neon project, database and role; outputs; `README.md`); `services/diagnostics-api/{Dockerfile, fly.toml}`; `.github/workflows/diagnostics-api.yml` (adds a deploy job on main, pushing to Fly with `FLY_API_TOKEN`); `docs/diagnostics-setup.md` (the owner checklist); README.md built-vs-planned, docs/ROADMAP.md, ARCHITECTURE.md (a diagnostics section).

**Produces:**
- `terraform validate` passes. No state or `*.tfvars` with secrets is committed (add them to `.gitignore`).
- **The Docker image** is a multi-stage build that compiles the server and the dashboard and serves `dashboard/dist`.
- **`fly.toml`:** one shared-cpu machine, `/healthz` check, `auto_stop_machines = "off"` (so ingestion is never asleep), region `yyz` or `iad`.
- **`docs/diagnostics-setup.md`** is the step-by-step owner checklist:
  1. Create a Cloudflare account and an R2 API token.
  2. Create a Neon account and API key.
  3. Create a Fly.io account, then `fly apps create`.
  4. Create a GitHub OAuth app, with the callback URL from Fly.
  5. Run `terraform apply` with those tokens.
  6. `fly secrets set` with every env var from T5.
  7. Add GitHub Actions secrets: `FLY_API_TOKEN`, plus `CLIPLITE_DIAG_URL` for desktop release builds.
  8. Find your numeric GitHub id with `gh api user --jq .id` and set `DASHBOARD_GITHUB_USER_IDS`.
  9. Deploy, then log in.
- **The desktop release build** reads `CLIPLITE_DIAG_URL` at build time (`option_env!`). Document it in the installer build notes.
- [ ] **Step 1:** Write the Terraform and run `terraform fmt -check && terraform validate`, if Terraform is installed. Otherwise note it and rely on CI: add a `terraform validate` job with `hashicorp/setup-terraform`.
- [ ] **Step 2:** Write the Dockerfile, `fly.toml` and the deploy job. **Stop. The owner must complete the checklist before the first deploy.** The controller asks the owner.
- [ ] **Step 3:** Docs updates, keeping built vs planned honest: "built; deployed: no / yes after the checklist".
- [ ] **Step 4:** Run all verification. CI green.
- [ ] **Step 5:** Commit `feat(infra): Terraform for R2/Neon, Fly deploy, setup checklist, docs`.
