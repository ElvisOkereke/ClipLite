# ClipLite diagnostics API

Axum service that ingests diagnostics reports from the desktop app (`/v1/*`) and serves the owner-only triage dashboard (`/auth/*`, `/api/*` and the React app in `dashboard/`). Configuration is read from the environment; see `.env.example` and `src/config.rs`.

## Local development

1. Start Postgres and an S3 stand-in: `docker compose -f docker-compose.dev.yml up -d`.
2. Copy `.env.example` to `.env` and fill it in. You need a GitHub OAuth app whose callback URL is `<PUBLIC_BASE_URL>/auth/callback`, plus your numeric GitHub user id in `DASHBOARD_GITHUB_USER_IDS`. If that list is empty, nobody can sign in.
3. Run the server with `cargo run` (it listens on port 8080).

### Dashboard

- **Built:** run `npm ci && npm run build` in `dashboard/`. The server then serves `dashboard/dist` (or `DASHBOARD_DIR`) at `http://localhost:8080`, and `PUBLIC_BASE_URL=http://localhost:8080`.
- **Hot reload:** run `npm run dev` in `dashboard/`. Vite serves the app on `http://localhost:5174` and proxies `/api`, `/auth` and `/privacy` to the server on 8080. For this mode, set `PUBLIC_BASE_URL=http://localhost:5174` for the server, and register `http://localhost:5174/auth/callback` as the OAuth callback. Then the OAuth redirect comes back through the proxy, and the CSRF `Origin` check matches the page's origin.

Session cookies are always `Secure`. Browsers accept them on `http://localhost`, but not on other plain-HTTP hosts.

### Configuration

All settings come from the environment; a bad or missing required one stops startup with a list of every problem.

| Variable | Default | Meaning |
|---|---|---|
| `DATABASE_URL` | required | Postgres connection string. With Neon, use the **direct** (unpooled) connection string, not the `-pooler` one: migrations take advisory locks, which a transaction-mode pooler does not support. The pool keeps no idle connections beyond 60 s (so a serverless Postgres such as Neon can suspend), recycles them after 30 min and waits at most 10 s for one. |
| `S3_ENDPOINT`, `S3_BUCKET`, `S3_ACCESS_KEY_ID`, `S3_SECRET_ACCESS_KEY` | required | S3-compatible storage (R2, GCS interoperability, MinIO). The old `R2_ENDPOINT`, `R2_BUCKET`, `R2_ACCESS_KEY_ID` and `R2_SECRET_ACCESS_KEY` still work as aliases; `S3_*` wins when both are set. |
| `PUBLIC_BASE_URL` | required | Public http(s) URL of the service (OAuth callback, HSTS when https). |
| `SESSION_KEY` | required | At least 32 bytes; signs dashboard sessions. |
| `GITHUB_CLIENT_ID`, `GITHUB_CLIENT_SECRET` | required | GitHub OAuth app for the dashboard. |
| `DASHBOARD_GITHUB_USER_IDS` | empty | Comma-separated numeric GitHub ids allowed in; empty means nobody. |
| `DASHBOARD_DIR` | `dashboard/dist` | The built dashboard. |
| `PORT` | `8080` | Listen port (Cloud Run sets it). |
| `CLIENT_IP_SOURCE` | see below | `peer`, `fly` or `cloud_run`: where the per-IP rate limit gets the client address. |
| `CLIENT_IP_TRUSTED_HOPS` | `1` | With `cloud_run`: which `X-Forwarded-For` entry from the right is the client; whole number, at least 1. |
| `TRUST_FLY_CLIENT_IP` | unset | Legacy: `true` means `CLIENT_IP_SOURCE=fly`. |
| `GLOBAL_CREATES_PER_HOUR` | `30` | New reports accepted per hour across all clients; whole number, at least 1. Must be at least 5 times `PER_IP_CREATES_PER_HOUR`, or startup fails. |
| `PER_IP_CREATES_PER_HOUR` | `6` | New reports one client IP may create per hour (on top of the general per-IP limit), so one client cannot use up the global ceiling; whole number, at least 1. |
| `REAPER_MODE` | `internal` | `internal` runs the clean-up hourly in the process; `external` disables that loop and enables `POST /internal/reap`. |
| `REAPER_TOKEN` | unset | Bearer token for `POST /internal/reap`; at least 32 characters, and required (startup fails without it) when `REAPER_MODE=external`. |
| `AGENT_EVIDENCE_TOKEN` | retired | Ignored (startup warning). Evidence is read with a run token from `GET /api/agent/runs/{id}/evidence`: a snapshot frozen on the run when its session opened (404 `no_evidence` when there was none, 409 `evidence_cleared` once it was dropped). |
| `AGENT_LEDGER_TOKEN` | unset | Bearer token for `GET /api/agent/budget`, `POST /api/agent/runs` (body `issue_number`, `label`, `model`, `github_run_id`, `github_run_attempt`; one row per GitHub run attempt, 409 for a second; the run cap comes from the label: `agent:fix` and `agent:upkeep` $5, `agent:design` $3, `agent:build` $20) and `POST /api/agent/runs/{id}/finish` (`outcome`, `pr_url`; reported tokens and cost are ignored, the run token is revoked and the evidence snapshot cleared) and `GET /api/agent/runs/{id}/evidence-snapshot` (the snapshot for the publish job: 200, 404 `no_evidence` when the session opened without evidence, 409 `evidence_cleared` when the snapshot was dropped by the reaper or a "Delete my data", 409 `no_session` or `already_finished`); at least 32 characters. Unset: every `/api/agent/*` route answers 404, the session and evidence routes included. The agent routes share a 30 per hour per-IP limit (model calls only count failed authentications). |
| `GITHUB_REPOSITORY_ID` | `1226809013` | Numeric id of `GITHUB_REPO`. `POST /api/agent/runs/{id}/session` with `{"oidc_token"}` exchanges a GitHub Actions OIDC token (RS256 from GitHub's JWKS; this repository id, `job_workflow_ref` exactly `<GITHUB_REPO>/.github/workflows/agent.yml@refs/heads/main`, environment `agent`, `run_id` and `run_attempt` equal to the row's `github_run_id` and `github_run_attempt`) for `{"run_token"}`, once per run (409 after). The token is stored hashed and lasts until the run finishes or three hours after it opened. |
| `OIDC_AUDIENCE` | `PUBLIC_BASE_URL` | The `aud` the OIDC token must carry (with or without a trailing slash). |
| `FUELIX_API_KEY` | unset | The model gateway key (Secret Manager). Enables the metered model proxy at `POST /api/agent/llm/v1/messages` and `/api/agent/llm/v1/messages/count_tokens` (run token as `Authorization: Bearer` or `x-api-key`); every other path under it is 404. Top-level request fields and `anthropic-beta` values are allowlisted to what Claude Code 2.1.333 sends (see `ALLOWED_FIELDS` and `ALLOWED_BETAS` in `src/llm_proxy.rs`): any other field, non-custom tools, document blocks, url/file sources or `file_id`, `tool_addition`/`tool_reference` blocks, a 1-hour cache TTL or a `context_management` edit other than clearing gets 400 naming the field, and other betas are dropped. Bodies are limited to 16 MiB and 1,000,000 JSON values (413), one is parsed at a time, and the parsed body is re-serialised before it is forwarded. Cost comes from `usage.iterations` when present. Each call reserves its worst case (at least $0.50) in `agent_runs.reserved_usd` before it is forwarded, is refused with 429 past the run cap or the monthly cap (spend plus reservations), and moves its charge into `est_usd` when it settles; a stream whose cost passes the run's remaining cap is cut off. At most 2 metered calls and 1 `count_tokens` call per run are in flight (429 beyond); at most 4 request bodies are being read at once, 2 per run, each within 30 s (503 after a 10 s wait for a permit, 408 for a slow body). Reservations left by a crash are charged at startup. Unset: the proxy answers 404. |
| `FUELIX_BASE_URL` | `https://api.fuelix.ai` | The model gateway. |
| `AGENT_PRICES_JSON` | built in | A JSON price table (USD per million tokens: `input`, `output`, `cache_read`, `cache_write` for at least `claude-sonnet-5-5`, `claude-opus-5-5` and `claude-haiku-5-5`) replacing the built-in one (the Global Constraints table). |
| `AGENT_MIN_CONSENT_VERSION` | `2` | Evidence, and the triage counts and summaries, only include reports whose consent version is at least this (legacy reports with none are never included). |
| `AGENT_MONTHLY_CAP_USD` | `50` | Monthly agent spend cap (UTC calendar month), reported by the budget route and enforced by the model proxy; must be greater than 0. |
| `GITHUB_REPO` | `ElvisOkereke/ClipLite` | `owner/name`. The evidence route only matches groups whose `issue_url` is exactly `https://github.com/<repo>/issues/<n>`. |
| `GITHUB_APP_ID`, `GITHUB_APP_INSTALLATION_ID` | unset | The GitHub App that opens issues and comments in `GITHUB_REPO`: its app id and its installation id on the repository, both positive whole numbers. Set all three `GITHUB_APP_*` or none: only some of them stops startup. |
| `GITHUB_APP_PRIVATE_KEY` | unset | The App's private key, a PKCS#1 or PKCS#8 PEM (`\n` escapes are accepted, written as `\n` in code formatting, for one-line values). A key that doesn't parse stops startup; the key is never logged. All three `GITHUB_APP_*` plus `REAPER_MODE=external` and `REAPER_TOKEN` enable `POST /internal/triage` (same bearer as the reaper, 10/h per IP): groups with status `new`, no `issue_url` and enough consented reports (below) get an issue with a privacy-safe summary (counts and a hardware histogram, never game names, logs or ids); regressed groups with an issue get one comment per regression. Returns `{created, commented, failed}`. Unset: the route answers 404. |
| `TRIAGE_MIN_INSTALLS` | `2` | Installs a group needs before triage opens an issue; whole number, at least 1. |
| `TRIAGE_MIN_REPORTS` | `3` | Reports a group needs before triage opens an issue; whole number, at least 1. Both thresholds must hold (AND). Only reports whose consent version is at least `AGENT_MIN_CONSENT_VERSION` count, and the issue's counts, dates, versions and histogram come from those reports alone. |
| `GITHUB_ISSUES_TOKEN` | retired | Ignored (startup warning). Triage uses the GitHub App above. |

**Limits are per instance.** Every rate limiter (per install, per IP, the global create ceiling) lives in the memory of one process and resets on restart or scale-to-zero. The "all clients" guarantee of `GLOBAL_CREATES_PER_HOUR` therefore holds only with a **maximum of one instance** (Cloud Run `max-instances=1`); with N instances the effective ceiling is up to N times higher.

**Client IP.** When `CLIENT_IP_SOURCE` is unset it is resolved in this order: legacy `TRUST_FLY_CLIENT_IP=true` gives `fly`; `K_SERVICE` set (Cloud Run) gives `cloud_run`; `FLY_APP_NAME` set gives `fly`; otherwise `peer`.

- `peer` uses the TCP peer address and ignores every forwarding header.
- `fly` uses `Fly-Client-IP`.
- `cloud_run` uses the `CLIENT_IP_TRUSTED_HOPS`-th entry of `X-Forwarded-For` counting from the right. Each trusted proxy appends the address it saw, so entries further left are client-supplied and are never used; the count never skips past an unparsable entry. If that entry is missing or not an IP, the peer address is used. Direct Cloud Run (`run.app`) means hops=1; behind an external load balancer or CDN means hops=2 (`client-supplied..., client, lb`).

**External reaper.** Cloud Run instances scale to zero, so an in-process hourly loop would not run. With `REAPER_MODE=external` and `REAPER_TOKEN` set, a scheduler calls `POST /internal/reap` with `Authorization: Bearer <REAPER_TOKEN>`. It runs one clean-up pass and returns the counts as JSON (`pending_reports`, `expired_reports`, `orphan_objects`, `empty_groups`). A wrong or missing token gets 401 (compared in constant time). The route is only registered when the mode is `external` and a token is set; otherwise every method on the path answers 404. It has its own per-IP limit (10 per hour, separate from the ingest limiter), and a pass that starts while another is still running gets 409.

### Tests

- `cargo test` runs the unit and handler tests. The `#[sqlx::test]` DB tests also run when `DATABASE_URL` is set at build time.
- `npm test` in `dashboard/` runs the TypeScript tests.

## Operations

- **Revoking access:** sessions can't be revoked one at a time. Either remove the GitHub id from `DASHBOARD_GITHUB_USER_IDS` (checked on every request, so it takes effect immediately), or rotate `SESSION_KEY`, which signs everyone out.
- **HSTS:** when `PUBLIC_BASE_URL` is https, every response carries `Strict-Transport-Security: max-age=31536000`.
- **Downloads:** bundle downloads are presigned GETs that expire after 5 minutes. A download is logged as an event; the URL never is.
