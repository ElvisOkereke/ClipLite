# ClipLite — Automatic diagnostics and triage dashboard

Status: draft for owner review · 2026-12-09

> **Amended 2026-12-10:** hosting moved from Fly.io and Cloudflare R2 to Google Cloud (Cloud Run and Cloud Storage; Neon stays). See [2026-12-10-diagnostics-on-gcp-design.md](2026-12-10-diagnostics-on-gcp-design.md). Mentions of Fly.io and R2 below are the original design.
Follow-up project (designed separately): an agent loop that reads these reports and opens fix PRs.

## 1. Intent

A friend's 5-minute clip stuttered the whole time: about 22 fps instead of 60, in bursts with stalls of up to 500 ms. The only evidence was the video file. The likely causes, such as a hybrid-GPU laptop, an AMD or Intel encoder, a GPU at 100%, or a high-refresh display, can't be told apart without information from that PC. The owner expects this to keep happening as more friends try ClipLite.

The goal is that **ClipLite notices problems itself and sends you everything needed to diagnose them automatically**, and that you can triage them in a web dashboard. It is also the first slice of the Phase 4 backend (Rust/Axum on Fly.io, Cloudflare R2, Neon Postgres, Terraform) and a portfolio showcase: diagnostics ingestion, observability, infrastructure-as-code.

## 2. Goals

1. **Health monitoring in the app.** While capturing, the engine measures:
   - the fps it actually receives vs the target (from video frames counted in the TS chunker, which is exact and essentially free)
   - stalls (gaps longer than 4 frame intervals)
   - engine restarts and their reasons
   - save, start and stop failures
   - hotkey dispatch failures
   - crashes (Rust panic in either process; the recorder exiting unexpectedly)
2. **Automatic reports.** When a trigger fires, ClipLite builds a report and uploads it in the background. Triggers:
   - fps below 80% of target for 30 s
   - more than 10 stalls per minute
   - 3 or more engine restarts in 10 minutes
   - any crash
   - any save failure
   - 3 or more failures of the same action in 10 minutes
3. **The report** is a zip of at most 5 MB:
   - `manifest.json`: versioned schema with app version and git SHA, install id, trigger, timestamps, fingerprint inputs and health summary.
   - **System info:** Windows build; CPU; RAM; each GPU with vendor, model and driver version, and whether it drives a display; each display with resolution, refresh rate, scaling and the adapter driving it; a hybrid-GPU flag; the detected and chosen encoder; capture source.
   - **Settings,** with paths scrubbed.
   - **Health samples:** 1 Hz for the last 5 minutes: actual fps, stalls and ring seconds.
   - **Logs:** scrubbed app and recorder logs since app start, capped at 3 MB and trimmed from the oldest end.
   - **Clip timing (optional):** if the trigger relates to the last saved clip, a frame-timing summary of that clip: nominal vs actual fps, gap histogram and largest gaps. This is today's manual analysis turned into code. The video itself is never uploaded.
4. **Consent, asked once.** On first launch (and for existing users on the first launch after this update) one screen asks: "Send diagnostics automatically?" It explains in plain words what is sent and what never is, links to the privacy notice, and has **Turn on** (primary) and **Not now**. After that, sending is fully automatic. Settings → Diagnostics has the on/off switch, **Send a report now** (with an optional note), **Open the reports folder**, and **Delete my data** (deletes everything the server holds for this install id).
5. **Scrubbing,** before anything leaves the PC:
   - Windows user name, home-folder path and machine name become `<user>`, `<home>` and `<machine>`, including 8.3 short forms (`AHEEEE~1`-style).
   - Audio device friendly names become `<mic-1>`, `<speaker-1>`.
   - IP addresses and email addresses are masked.
   - Game and app names are kept, because they are needed for diagnosis. The consent text says so.
   - The server re-applies the same scrubber as a second line of defence.
6. **Offline-safe.** Reports are queued in `app_dir()/reports/` and retried with backoff. The queue holds at most 20 reports or 50 MB, and the oldest is dropped first. The app never blocks or slows down because of diagnostics.
7. **De-duplication.** If the same fingerprint fires again from the same install within 24 h, the client sends only a small "seen again" ping with a counter. The full bundle is not re-uploaded.
8. **Ingestion API** (`services/diagnostics-api`, Axum on Fly.io):
   - `POST /v1/reports`: takes the manifest, validates it, and returns `{report_id, upload_url}` (an R2 PUT URL, 10-minute expiry, content-length capped).
   - `POST /v1/reports/{id}/complete`
   - `POST /v1/reports/seen-again`
   - `DELETE /v1/installs/{install_id}`
   - Rate limits per install id and per IP. Unknown schema versions are rejected.
   - The client embeds no secrets. The install id is a random UUID, not an account.
9. **Grouping.** The server computes a rule-based fingerprint from the symptom and context: trigger type, fps-ratio bucket, GPU vendor, hybrid flag, encoder, capture source, error code or message template. Reports with the same fingerprint form a **group**. Groups have a status (new, investigating, known, fixed in version X), a note, and an optional link to a GitHub issue or PR.
10. **Dashboard** (React + Vite, Graphite style, served by the same Axum app). It is owner-only: GitHub OAuth with an allowlist of GitHub user ids, plus a session cookie. Views:
    - **Groups:** report count, installs affected, first and last seen, versions, GPU vendor and driver breakdown, and a 14-day trend.
    - **Group detail:** the attributes the reports share, plus the list of reports.
    - **Report detail:** manifest viewer, a 1 Hz fps-over-time chart, clip timing histogram, a log viewer with search and filters, and a download link for the bundle.
11. **Infrastructure as code.**
    - Terraform manages the Cloudflare R2 bucket (plus a lifecycle rule) and the Neon project, database and roles.
    - The Fly app is defined in `fly.toml` and deployed from GitHub Actions on merges to main. Fly's own Terraform provider is deprecated, so Fly config stays in `fly.toml`.
    - Database migrations use sqlx.
    - Secrets live only in Fly and GitHub Actions secrets, never in the repo.
12. **Retention.** Report bundles are deleted after 90 days (an R2 lifecycle rule). Group and report metadata are kept for 1 year. A privacy notice in `docs/privacy.md` is shown in the app and on the dashboard's login page.

## 3. Non-goals

- Accounts, share links and the friend-group library (Phase 4 proper).
- The agent loop (the next project).
- Uploading video, screenshots or audio.
- Automatic fixes.
- macOS and Linux clients.

## 4. Anti-goals (failures even if it "works")

- Anything personal leaving the PC unscrubbed: user name, machine name, device names, home paths.
- Uploading without consent, or not honouring the off switch or a deletion request.
- Costing game frames: health monitoring must add no measurable overhead.
- The app breaking, stalling or nagging when offline or when the server is down.
- Secrets in the app or in the public repo.
- An open endpoint that spam can fill up. Size caps, rate limits and expiring upload URLs are mandatory.
- A dashboard anyone can read.

## 5. Constraints

- Desktop: the existing Tauri/Rust app keeps its two-process split. Health is measured in the recorder and sent to the UI process over IPC.
- Server: Rust/Axum on Linux (Fly.io), Neon Postgres, Cloudflare R2 (S3 API), Terraform for R2 and Neon.
- Cost: free tiers, or a few dollars a month at friend scale.
- **Shared code:** a new crate `crates/cliplite-diag` holds the manifest schema, the scrubber, the fingerprint function and the clip-timing analysis. Both the desktop app and the server use it, so there is one source of truth. It must not depend on the `windows` crate. Windows-only system-info probing lives in the desktop crate.
- **Owner steps that can't be automated:** create Fly.io, Cloudflare and Neon accounts and API tokens, create a GitHub OAuth app, and add the secrets to GitHub Actions and Fly. The plan must list these as a checklist and pause for them. Everything else is code.
- The repo is public: no personal info in fixtures, and test fixtures use synthetic data.

## 6. Approaches considered

1. **Phase 4 stack: Axum on Fly.io, R2, Neon, Terraform (chosen by the owner).** It is reusable for Phase 4, makes the strongest portfolio piece, and keeps us in control of grouping and privacy.
2. Sentry. Rejected: custom grouping by GPU or fps signals is awkward, user data sits with a third party, and nothing carries over to Phase 4.
3. Cloudflare Workers, D1 and Pages. Rejected: it diverges from the planned Rust/Postgres backend and makes pgvector harder later.
4. Supabase (owner asked). Not now:
   - R2 has no egress fees, which matters for Phase 4 video.
   - Supabase's free tier pauses inactive projects, which would silently stop ingestion.
   - Neon branching suits the agent loop: one throwaway database per PR.
   - Owning the API in Rust is the portfolio point.
   - Revisit when Phase 4 needs friend sign-in.

## 7. Decisions

- **Owner:** fully automatic sending, option 1 stack, this project before the agent loop.
- **Agent's calls:**
  - Consent asked once.
  - Rule-based fingerprints first.
  - Health measured from TS-chunker frame counts.
  - Shared `cliplite-diag` crate.
  - The trigger thresholds above.
  - 5 MB bundle cap, 90-day retention.
  - Game names kept.
  - Fly configured via `fly.toml`, not Terraform.

## 7a. Detailed behaviour (agent's calls, settled after the builder check)

1. **Server-side data protection.**
   - The R2 bucket is private with no public access. The client uploads with the presigned PUT.
   - On `complete`, the server downloads the bundle and runs a leak scan. The scan looks for generic patterns: `C:\Users\<name>\` where the name isn't a placeholder, `\\?\` user paths, email addresses and IPs. If it finds anything, it redacts it, stores the scrubbed copy, deletes the original and marks the report `server_redacted`. The dashboard shows this, so the client scrubber can be fixed. Uploads are never silently stored as they arrived.
   - Dashboard downloads use presigned GETs that expire after 5 minutes and are only issued after login.
2. **Scrubbing.**
   - It happens at report time with **exact-value replacement**. On the PC, ClipLite knows the real user name, home path (long and 8.3 forms), machine name and audio device names, and replaces those exact strings. Generic regex patterns run after that.
   - No logging code changes are needed.
   - The scrubber has fixture tests with synthetic names containing spaces, Unicode and 8.3 forms.
   - Any leak found in review blocks merging.
3. **Fingerprint.**
   - Inputs:
     - trigger type
     - fps-ratio bucket: <25%, 25–50%, 50–80%, or ok
     - GPU vendor
     - hybrid flag
     - encoder
     - capture source
     - error template: the message with numbers, paths, quoted strings and hex replaced by placeholders
   - Driver version and app version are **not** inputs. They are dashboard breakdowns.
   - The fingerprint carries a version field, and groups are keyed by fingerprint version plus hash.
   - The de-dup window is keyed by fingerprint plus app version, so an update sends a fresh full report. A reinstall means a new install id and a fresh report, which is acceptable.
4. **Install credential and delete.**
   - At first consent, the client generates a random install id and a random 32-byte install secret. The first report registers a hash of the secret.
   - `seen-again` and `DELETE` require the secret as a bearer token.
   - **Delete my data**:
     - deletes the server data
     - turns sending off
     - clears the local queue
     - rotates the id and secret
5. **Health measurement.**
   - The TS chunker counts video PES packets that start a new unit (each is one frame, because the engine runs with `-pes_payload_size 0`) and records their PTS. That gives exact actual fps, and stalls from PTS gaps.
   - The recorder keeps a 300-sample, 1 Hz ring, which is tiny. It sends an unsolicited IPC event `Health{…}` once per second. The recorder and the desktop app ship together, so serde defaults are the only compatibility needed.
   - Overhead rule: no allocation per frame and O(1) work per packet, enforced in code review. It is measured in the next HIL bench run, and the fps cost must stay within the current bench's noise.
6. **Triggers.**
   - The fps and stall triggers are suppressed during the first 15 s after an engine start or restart, while the buffer is off, and for `gfxcapture` (variable frame rate on a static screen). For `gfxcapture` only capture-lost and errors count.
   - Each trigger fires once per episode and re-arms after 5 minutes of health.
7. **Crash scope.**
   - Rust panics in either process are caught by a panic hook, which writes a crash record with a backtrace to `app_dir()/crash/`.
   - An unexpected recorder exit is detected live by the desktop app.
   - A desktop crash is detected at the next launch by an "unclean shutdown" marker.
   - No native minidumps.
8. **Consent UI.**
   - A modal in the main window, shown once settings have loaded.
   - Closing it counts as "Not now", and it is not asked again; it can be turned on in Settings.
   - **Send a report now** works even when automatic sending is off, because it is an explicit action. It shows the contents first.
9. **Dashboard auth.**
   - The allowlist comes from the env var `DASHBOARD_GITHUB_USER_IDS`. If it is empty, nobody can log in (fail closed).
   - The session key comes from env.
   - Cookies are HttpOnly, Secure and SameSite=Lax.
10. **Repo layout.**
    - `services/diagnostics-api` is its **own Cargo workspace** with a path dependency on `crates/cliplite-diag`. The root workspace excludes it, so the desktop lockfile and Windows CI are unaffected.
    - It has its own CI job on ubuntu.
    - The dashboard lives in `services/diagnostics-api/dashboard` (Vite).
11. **Clip timing.**
    - Computed in the recorder at save time from the video-frame PTS in the saved snapshot, using a pure function in `cliplite-diag` that takes a list of PTS values.
    - The summary is stored as a sidecar next to the clip's library entry and included in the manifest.
    - No media parser is needed on the server.

## 8. Owner's checks (end of project)

1. On a fresh profile, the consent screen appears. "Not now" sends nothing; "Turn on" enables sending.
2. **Send a report now** puts it on the dashboard within a minute, and the bundle contains no user name, machine name or device names.
3. A forced low-fps condition creates an automatic report. The HIL kit can simulate this with GPU load; owner-away.
4. Unplugging the network queues the report, which uploads once the network is back.
5. **Delete my data** removes the install's reports from the dashboard.
6. The dashboard rejects any GitHub account other than yours.

## 9. Left to the builder

- Exact crate choices: S3 presigning (for example `aws-sdk-s3` or `rusty-s3`), OAuth (`oauth2`), rate limiting (`tower-governor` or a small token bucket).
- Table layout, beyond `installs`, `reports`, `groups` and `report_seen` as concepts.
- Windows system-info APIs (DXGI adapters and outputs, registry for driver versions, and so on).
- Dashboard component structure.
- How the plan splits tasks. Suggested order:
  1. `cliplite-diag` (schema, scrubber, fingerprint, clip timing)
  2. health monitoring in the recorder
  3. report building, queue and consent in the desktop app
  4. the API plus migrations, with local docker-compose Postgres and a MinIO stand-in for R2 for tests
  5. the dashboard
  6. Terraform, Fly deploy and CI (pauses for the owner checklist)
