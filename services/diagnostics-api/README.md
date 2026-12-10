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
| `DATABASE_URL` | required | Postgres connection string. The pool keeps no idle connections beyond 60 s (so a serverless Postgres such as Neon can suspend), recycles them after 30 min and waits at most 10 s for one. |
| `S3_ENDPOINT`, `S3_BUCKET`, `S3_ACCESS_KEY_ID`, `S3_SECRET_ACCESS_KEY` | required | S3-compatible storage (R2, GCS interoperability, MinIO). The old `R2_ENDPOINT`, `R2_BUCKET`, `R2_ACCESS_KEY_ID` and `R2_SECRET_ACCESS_KEY` still work as aliases; `S3_*` wins when both are set. |
| `PUBLIC_BASE_URL` | required | Public http(s) URL of the service (OAuth callback, HSTS when https). |
| `SESSION_KEY` | required | At least 32 bytes; signs dashboard sessions. |
| `GITHUB_CLIENT_ID`, `GITHUB_CLIENT_SECRET` | required | GitHub OAuth app for the dashboard. |
| `DASHBOARD_GITHUB_USER_IDS` | empty | Comma-separated numeric GitHub ids allowed in; empty means nobody. |
| `DASHBOARD_DIR` | `dashboard/dist` | The built dashboard. |
| `PORT` | `8080` | Listen port (Cloud Run sets it). |
| `CLIENT_IP_SOURCE` | see below | `peer`, `fly` or `cloud_run`: where the per-IP rate limit gets the client address. |
| `TRUST_FLY_CLIENT_IP` | unset | Legacy: `true` means `CLIENT_IP_SOURCE=fly`. |
| `GLOBAL_CREATES_PER_HOUR` | `30` | New reports accepted per hour across all clients; whole number, at least 1. |
| `REAPER_MODE` | `internal` | `internal` runs the clean-up hourly in the process; `external` disables that loop and enables `POST /internal/reap`. |
| `REAPER_TOKEN` | unset | Bearer token for `POST /internal/reap`. |

**Client IP.** When `CLIENT_IP_SOURCE` is unset it is resolved in this order: legacy `TRUST_FLY_CLIENT_IP=true` gives `fly`; `K_SERVICE` set (Cloud Run) gives `cloud_run`; `FLY_APP_NAME` set gives `fly`; otherwise `peer`.

- `peer` uses the TCP peer address and ignores every forwarding header.
- `fly` uses `Fly-Client-IP`.
- `cloud_run` uses the **last** parsable entry of `X-Forwarded-For`. Google's front end appends the address it saw, so earlier entries are client-supplied and are never used. A missing or unparsable header falls back to the peer address.

**External reaper.** Cloud Run instances scale to zero, so an in-process hourly loop would not run. With `REAPER_MODE=external` and `REAPER_TOKEN` set, a scheduler calls `POST /internal/reap` with `Authorization: Bearer <REAPER_TOKEN>`. It runs one clean-up pass and returns the counts as JSON (`pending_reports`, `expired_reports`, `orphan_objects`, `empty_groups`). A wrong or missing token gets 401 (compared in constant time), and the route answers 404 when the mode is `internal` or no token is set. It is rate limited per client IP, not per install.

### Tests

- `cargo test` runs the unit and handler tests. The `#[sqlx::test]` DB tests also run when `DATABASE_URL` is set at build time.
- `npm test` in `dashboard/` runs the TypeScript tests.

## Operations

- **Revoking access:** sessions can't be revoked one at a time. Either remove the GitHub id from `DASHBOARD_GITHUB_USER_IDS` (checked on every request, so it takes effect immediately), or rotate `SESSION_KEY`, which signs everyone out.
- **HSTS:** when `PUBLIC_BASE_URL` is https, every response carries `Strict-Transport-Security: max-age=31536000`.
- **Downloads:** bundle downloads are presigned GETs that expire after 5 minutes. A download is logged as an event; the URL never is.
