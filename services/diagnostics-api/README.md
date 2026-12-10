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

### Tests

- `cargo test` runs the unit and handler tests. The `#[sqlx::test]` DB tests also run when `DATABASE_URL` is set at build time.
- `npm test` in `dashboard/` runs the TypeScript tests.

## Operations

- **Revoking access:** sessions can't be revoked one at a time. Either remove the GitHub id from `DASHBOARD_GITHUB_USER_IDS` (checked on every request, so it takes effect immediately), or rotate `SESSION_KEY`, which signs everyone out.
- **HSTS:** when `PUBLIC_BASE_URL` is https, every response carries `Strict-Transport-Security: max-age=31536000`.
- **Downloads:** bundle downloads are presigned GETs that expire after 5 minutes. A download is logged as an event; the URL never is.
