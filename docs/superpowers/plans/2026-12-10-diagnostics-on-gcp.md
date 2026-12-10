# Diagnostics on GCP Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Run the diagnostics service on Cloud Run with GCS and Neon, deployed through keyless GitHub Actions, with Terraform-managed infrastructure and a billing kill switch.

**Architecture:** See the spec. Code changes are small and config-driven (storage endpoint, client-IP source, reaper mode, pool idle timeout, global ceiling). Infrastructure moves to the Terraform `google` provider, and CI moves to Workload Identity Federation.

**Tech Stack:** Rust/Axum (existing), rusty-s3 against the GCS XML API, Terraform `hashicorp/google` (pinned), Cloud Run, Artifact Registry, Secret Manager, Cloud Scheduler, Pub/Sub, Cloud Functions 2nd gen (Python 3.12), GitHub Actions `google-github-actions/auth` + `setup-gcloud` (pinned to SHAs).

**Spec:** `docs/superpowers/specs/2026-12-10-diagnostics-on-gcp-design.md` (amends `2026-12-09-auto-diagnostics-design.md`).

## Global Constraints
- No secrets in the repo or in Terraform state. Secret Manager secrets are created empty by Terraform, and values are added with `gcloud secrets versions add --data-file=-` from a pipe.
- No service-account JSON keys anywhere. CI uses WIF.
- Least privilege: each service account gets only the roles it needs, on the narrowest resource.
- Cloud Run: max instances 1, min 0.
- Defaults: global ceiling 30 creates per hour; bucket lifecycle 90 days; budget $5.
- Pin GitHub Actions to full SHAs, and pin Terraform providers.
- Don't run the desktop app or anything that opens windows. Disk on Y: is tight, so build in a temp `CARGO_TARGET_DIR` on C: and delete it afterwards.
- No real cloud calls in tests. Infrastructure is applied by the controller with the owner's authority after review.
- Commits end with a blank line, then `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. `git status` must be clean.

## Review Focus
1. **Spoofed `X-Forwarded-For` behind Cloud Run:** the rate limiter must use the last entry, appended by the front end, never the first. (T1 tests.)
2. **Reaper endpoint abuse:** without the token, or with the token unset, it returns 404 or 401 and does no work. Compare in constant time. (T1 tests.)
3. **Neon free-tier exhaustion:** idle connections close within 60 s, so compute can suspend. (T1 test of the pool options builder.)
4. **The kill switch must only ever touch its own project and must be idempotent.** A duplicate Pub/Sub message, or a cost under the budget, does nothing. (T2 unit tests of the function's decision logic.)
5. **WIF provider attribute condition** must restrict deploys to repository `ElvisOkereke/ClipLite` and the `production` environment, so forks and PRs can't mint tokens. (T2 review, plus `terraform validate`.)

---

### Task 1: Service config for Cloud Run (code)
**Files:** `services/diagnostics-api/src/{config.rs, auth.rs or wherever client IP is resolved, main.rs, lib.rs, ratelimit.rs, reaper.rs, routes/mod.rs}`, new `routes/internal.rs`, tests, `services/diagnostics-api/README.md`.

**Produces:**
- `ClientIpSource { Peer, Fly, CloudRun }`, resolved by `client_ip_source(explicit: Option<&str>, legacy_trust_fly: Option<&str>, k_service: Option<&str>, fly_app_name: Option<&str>) -> Result<ClientIpSource>`:
  - an explicit `CLIENT_IP_SOURCE` wins;
  - otherwise legacy `TRUST_FLY_CLIENT_IP=true` means `Fly`;
  - otherwise `K_SERVICE` set means `CloudRun`;
  - otherwise `FLY_APP_NAME` set means `Fly`;
  - otherwise `Peer`.
- With `CloudRun`, the client IP is the last comma-separated entry of `X-Forwarded-For` that parses as an IP. Fall back to the peer address if the header is missing or unparsable.
- `REAPER_MODE` is `internal` (default) or `external`.
  - With `external`, the background loop isn't spawned, and `POST /internal/reap` with `Authorization: Bearer <REAPER_TOKEN>` runs one pass.
  - The route returns 200 with counts, 401 for a bad token (constant-time compare), and 404 if `REAPER_TOKEN` is unset or the mode is `internal`.
  - It's exempt from the per-install limiter but limited per IP.
- `GLOBAL_CREATES_PER_HOUR` env, default 30, must be at least 1.
- DB pool: `idle_timeout(60s)`, `min_connections(0)`, `max_lifetime(30 min)`, `acquire_timeout(10s)`, set through a pure `pool_options()` that the tests inspect.
- `PORT` is honoured as it is today (Cloud Run sets it to 8080).
- [ ] TDD each item: write the failing test first, then the code.
- [ ] Verify with `cargo test` (DB tests with a portable Postgres on C:, as before), `fmt` and `clippy -D warnings`.
- [ ] Commit `feat(diag-api): Cloud Run client IP, external reaper endpoint, configurable ceiling, Neon-friendly pool`.

### Task 2: Terraform for GCP, the kill-switch function, and the deploy workflow
**Files:**
- Replace `infra/terraform/*` (Cloudflare/Neon) with `google` provider config: `versions.tf`, `variables.tf` (project_id, billing_account, region `us-east4`, github_repo `ElvisOkereke/ClipLite`, budget_usd 5, alert_email), `main.tf` or split files, `outputs.tf`, `README.md`, and the `.gitignore` kept.
- New `infra/killswitch/` (`main.py`, `requirements.txt`, `test_main.py`).
- Rewrite `.github/workflows/diagnostics-api.yml` so the deploy job uses WIF and Cloud Run.
- Delete `services/diagnostics-api/fly.toml`.
- Keep `services/diagnostics-api/Dockerfile`, which needs to listen on `$PORT`; check that it does.

**Produces:**
- Terraform resources:
  - enabled APIs: run, artifactregistry, secretmanager, cloudscheduler, iamcredentials, sts, cloudbilling, billingbudgets, pubsub, cloudfunctions, cloudbuild, eventarc
  - Artifact Registry docker repo `cliplite`
  - GCS bucket with UBLA, PAP enforced and a 90-day lifecycle rule
  - service account `diag-storage` with `roles/storage.objectAdmin` on the bucket, plus `google_storage_hmac_key` (the secret goes straight into Secret Manager versions via `google_secret_manager_secret_version`; document that this lands in state, OR create the HMAC key with gcloud out-of-band. Choose and justify; prefer out-of-band to keep secrets out of state)
  - service account `diag-run` with `secretAccessor` on the needed secrets only
  - Secret Manager secrets: `DATABASE_URL`, `SESSION_KEY`, `GITHUB_CLIENT_ID`, `GITHUB_CLIENT_SECRET`, `R2_ACCESS_KEY_ID`, `R2_SECRET_ACCESS_KEY` (rename the env vars to generic `S3_*` in T1 if cheap, keeping the old names as aliases; otherwise keep them), `REAPER_TOKEN`, `DASHBOARD_GITHUB_USER_IDS`
  - Cloud Run v2 service with env, secrets, max 1, min 0, 512Mi, concurrency 40, timeout 120s and `ingress all`; the image is a variable that the first deploy fills
  - Cloud Scheduler hourly job POSTing to `/internal/reap` with the token header from a secret, or OIDC; justify which
  - WIF pool and provider: GitHub OIDC with `attribute_condition` `assertion.repository=='ElvisOkereke/ClipLite' && assertion.environment=='production'`
  - service account `diag-deployer` with `artifactregistry.writer` on the repo, `run.developer` on the service, and `iam.serviceAccountUser` on `diag-run`
  - Pub/Sub topic, billing budget ($5, alerts at 50/90/100%, publishing to the topic), and the kill-switch Cloud Function 2nd gen subscribed to the topic, with its own service account holding `roles/billing.projectManager` on the project
- Kill-switch `main.py`: pure `should_disable(payload: dict, project_id: str) -> bool`, true only when `costAmount >= budgetAmount`, plus a handler that calls Cloud Billing `projects.updateBillingInfo(name=projects/{id}, billingAccountName="")`. It's idempotent: if billing is already disabled, it does nothing. `DRY_RUN` env defaults to true for the first deploy, and the docs say to flip it after the test.
- Workflow:
  - the test job is unchanged
  - the deploy job: on push to main, `environment: production`, guarded by the repo variables `GCP_WIF_PROVIDER`, `GCP_DEPLOYER_SA`, `GCP_PROJECT` and `GCP_REGION` being set (skip otherwise)
  - steps: `google-github-actions/auth` (WIF), `setup-gcloud`, `docker build` from the repo-root context, push to Artifact Registry tagged with the git SHA, `gcloud run deploy cliplite-diagnostics --image ... --region ...`
  - every action pinned to a SHA
- [ ] Python tests for `should_disable`, run in CI with a small job.
- [ ] `terraform fmt -check` and `validate` in CI (the existing workflow, now running the google provider).
- [ ] Commit `feat(infra): GCP Terraform (Cloud Run, GCS, WIF, budget kill switch) and keyless deploy`.

### Task 3: Docs
**Files:** `docs/diagnostics-setup.md` (rewrite for GCP and Neon: what the controller automates with gcloud and Terraform, what the owner does — the GitHub OAuth app, approving deploys, and the kill-switch dry-run test), `docs/privacy.md` (storage provider is now Google Cloud Storage, US region), `README.md`, `ARCHITECTURE.md`, `docs/ROADMAP.md`, and an amendment pointer in the 2026-12-09 spec.
- [ ] Commit `docs: diagnostics on GCP`.
