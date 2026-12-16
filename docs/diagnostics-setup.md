# Diagnostics: setup on Google Cloud

The diagnostics pipeline (desktop reports, the ingestion API, the triage dashboard) is built and tested. This page says how it is deployed on Google Cloud and who does what. The exact commands live in [`infra/terraform/README.md`](../infra/terraform/README.md); they are not repeated here.

**Status:** deployed. The service runs on Cloud Run and CI deploys it from `main`. The steps below are kept for rebuilding the project from scratch.

## What runs where

| Piece | Where |
|---|---|
| API and dashboard | Cloud Run service `cliplite-diagnostics`, us-east4, max 1 / min 0 instances (scales to zero) |
| Report bundles | Cloud Storage bucket in US-EAST4, objects deleted after 90 days |
| Metadata (installs, groups, reports) | Neon Postgres, aws-us-east-1, unchanged. Created by hand; it is not in Terraform |
| Secrets | Secret Manager, 13 secrets: `DATABASE_URL`, `S3_ACCESS_KEY_ID`, `S3_SECRET_ACCESS_KEY`, `SESSION_KEY`, `REAPER_TOKEN`, `DASHBOARD_GITHUB_USER_IDS`, `GITHUB_CLIENT_ID`, `GITHUB_CLIENT_SECRET`, plus the agent loop's `FUELIX_API_KEY`, `GITHUB_APP_ID`, `GITHUB_APP_INSTALLATION_ID`, `GITHUB_APP_PRIVATE_KEY`, `AGENT_LEDGER_TOKEN` (always created; mounted on Cloud Run only with the Terraform variable `agent_loop_enabled = true`) |
| Cleanup of expired data | Cloud Scheduler job `diag-reap`, hourly, calls `POST /internal/reap` with a bearer token |
| Issue triage | Cloud Scheduler job `diag-triage`, hourly, calls `POST /internal/triage` with the same bearer token |
| Deploys | GitHub Actions, keyless (Workload Identity Federation) |
| Cost guard | $5 budget with alerts at 50, 90 and 100%, plus a kill switch |

The Cloud Run URL looks like `https://cliplite-diagnostics-<project number>.us-east4.run.app`. Below it is called `<Cloud Run URL>`.

Expected cost at friend-group scale: a few cents to a dollar or so a month. Cloud Run and Scheduler stay in their free tiers; Secret Manager costs about $0.42-0.50 a month (13 active secret versions, 6 free, $0.06 each). The bucket is in us-east4, which is outside Cloud Storage's free tier, but it holds little.

## Who does what

### Controller (Claude, with gcloud, terraform and gh)

Follow the first-time setup in [`infra/terraform/README.md`](../infra/terraform/README.md):

1. Run Terraform in two phases (secrets first, then Cloud Run, Workload Identity, budget and kill switch).
2. Create the HMAC key for the bucket with gcloud and set all secret values in Secret Manager. Values are piped in, never written to a file, the shell history or Terraform state.
3. Create the hourly Cloud Scheduler job with gcloud. It is not in Terraform so the `REAPER_TOKEN` stays out of state.
4. Create the `production` GitHub environment and set the four repository variables (`GCP_PROJECT`, `GCP_REGION`, `GCP_WIF_PROVIDER`, `GCP_DEPLOYER_SA`).
5. Run the kill-switch dry run (see below).

### Owner

1. **Create the GitHub OAuth app** (dashboard sign-in) at <https://github.com/settings/developers>, **OAuth Apps, New OAuth App**:
   - Application name: `ClipLite diagnostics`
   - Homepage URL: `<Cloud Run URL>`
   - Authorization callback URL: `<Cloud Run URL>/auth/callback`

   Then **Generate a new client secret** and hand the Client ID and secret to the controller. They are shown once.
2. **Approve each deploy.** The deploy job runs in the protected `production` environment, so every push to `main` that touches the service waits for your approval in the Actions tab.
3. **Confirm the budget alert email arrives** at the billing account's contact address.
4. **Sign in and check** (see Post-deploy checks).

## How deploys work

- A push to `main` that touches `services/diagnostics-api/`, `crates/cliplite-diag/` or `docs/privacy.md` runs the tests, then the `deploy` job in [`diagnostics-api.yml`](../.github/workflows/diagnostics-api.yml).
- The job is skipped until the four `GCP_*` repository variables exist.
- It builds the image, pushes it to Artifact Registry and runs `gcloud run deploy` with the image digest. Database migrations run when the server starts.
- No key file exists. The job exchanges its GitHub OIDC token for the short-lived token of the `diag-deployer` service account. Google only accepts that token for this repository (pinned by its numeric id), the `main` branch and the `production` environment.

## Configuration the service reads

Secrets come from Secret Manager; plain values are set in `infra/terraform/run.tf`. See [`services/diagnostics-api/README.md`](../services/diagnostics-api/README.md) for the full table.

| Variable | Notes |
|---|---|
| `DATABASE_URL` | Neon direct (not `-pooler`) connection string |
| `S3_ENDPOINT`, `S3_BUCKET`, `S3_ACCESS_KEY_ID`, `S3_SECRET_ACCESS_KEY` | Cloud Storage over its S3-compatible API with an HMAC key. The old `R2_*` names still work as aliases |
| `PUBLIC_BASE_URL` | The Cloud Run URL |
| `SESSION_KEY`, `GITHUB_CLIENT_ID`, `GITHUB_CLIENT_SECRET`, `DASHBOARD_GITHUB_USER_IDS` | Dashboard sign-in and the numeric-id allowlist |
| `CLIENT_IP_SOURCE`, `CLIENT_IP_TRUSTED_HOPS` | Where the per-IP rate limit reads the client address. `cloud_run` here |
| `GLOBAL_CREATES_PER_HOUR` (default 30), `PER_IP_CREATES_PER_HOUR` (default 6) | Rate limits. They live in one instance's memory, which is why max instances is 1 |
| `REAPER_MODE`, `REAPER_TOKEN` | `external` here: Cloud Scheduler calls `/internal/reap` with the token |
| `FUELIX_API_KEY`, `FUELIX_BASE_URL`, `GITHUB_APP_ID`, `GITHUB_APP_INSTALLATION_ID`, `GITHUB_APP_PRIVATE_KEY`, `AGENT_LEDGER_TOKEN`, `TRIAGE_MIN_INSTALLS`, `TRIAGE_MIN_REPORTS`, `AGENT_MIN_CONSENT_VERSION`, `AGENT_MONTHLY_CAP_USD`, `GITHUB_REPO`, `GITHUB_REPOSITORY_ID` | The agent loop: the model proxy, the GitHub App that opens issues, the run ledger and the triage thresholds. Setup: [`infra/terraform/README.md`](../infra/terraform/README.md); how it works: [agent-loop.md](agent-loop.md) |

## Desktop build

The desktop app reads `CLIPLITE_DIAG_URL` at compile time. An empty value means the build never uploads anything, so a build without it is a normal ClipLite with the feature off. The URL is the public API address, not a secret. There is no release workflow yet, so a local installer build sets it by hand:

```powershell
$env:CLIPLITE_DIAG_URL = "<Cloud Run URL>"
$env:CLIPLITE_GIT_SHA  = (git rev-parse --short HEAD)    # shown in reports
cd apps\desktop
npm run bundle
```

When a release workflow is added, it should pass both variables to the build step.

## Post-deploy checks

1. **Health:** `curl <Cloud Run URL>/health` returns `ok` (HTTP 200). (`/healthz` also exists, but Cloud Run's front end reserves paths ending in `z`, so it never reaches the service from outside.) The first call after idle can take a few seconds (cold start).
2. **Login:** `<Cloud Run URL>/login` shows the privacy notice and a GitHub button. Your account reaches the (empty) Groups view; a different GitHub account (private window) is rejected.
3. **A real report:** build the desktop app with `CLIPLITE_DIAG_URL`, accept the consent screen, then **Settings, Diagnostics, Send a report now**. It should appear on the dashboard within a minute. Download the bundle and check that it has no Windows user name, machine name or audio device names.
4. **Upload size is enforced.** The API signs `content-length` into the upload URL so a client cannot upload more than it declared. Whether Cloud Storage's S3 interface enforces that is not yet proven. The repo's S3 smoke test (`cargo test --test s3_smoke`, in `services/diagnostics-api`) asserts it: a longer body must be refused. Run it against the real bucket with the `diag-storage` HMAC key (it has `objectAdmin` on the bucket, which is enough: with `S3_TEST_BUCKET` set the test creates no bucket and deletes only its own `smoke-<uuid>/` objects). Pipe the values from Secret Manager so they are never printed:

   ```bash
   cd services/diagnostics-api
   S3_TEST_ENDPOINT=https://storage.googleapis.com    S3_TEST_BUCKET="$(terraform -chdir=../../infra/terraform output -raw bucket)"    S3_TEST_ACCESS_KEY="$(gcloud secrets versions access latest --secret S3_ACCESS_KEY_ID --project "$P")"    S3_TEST_SECRET_KEY="$(gcloud secrets versions access latest --secret S3_SECRET_ACCESS_KEY --project "$P")"    cargo test --test s3_smoke
   ```

   If it fails, the API's own size check on `complete` is the backstop; tell the maintainer before relying on the 5 MB cap at upload time.
5. **Reaper:** run the scheduler job once (`gcloud scheduler jobs run diag-reap`) and look for a 2xx on `/internal/reap` in the service's request log. 401 or 404 means the header was dropped or the service has no `REAPER_TOKEN`.
6. **Retention:** `terraform plan` shows no changes, and the bucket has a lifecycle rule deleting objects after 90 days.

## The kill switch

If actual cost for the month reaches the $5 budget, the `budget-killswitch` function detaches billing from this dedicated project, which stops everything in it until billing is linked again by hand. It acts on that one project only.

It is not instant: billing data lags by hours, so spend can overshoot before it fires.

It ships in **dry-run** mode: it logs what it would do and changes nothing. The controller tests it by publishing a fake budget message and reading the function log (see "The kill switch" in the Terraform README). **Arm it only after the dry-run log is clean.** If the log shows `PermissionDenied`, leave it in dry-run until that is fixed. Once armed, never publish a test message at or over the budget: it would really detach billing.

## Cleanup

`terraform destroy` removes the project's resources (empty the bucket first; the Terraform README's Troubleshooting section covers the Cloud Run deletion protection). The Neon project is separate; delete it in the Neon console.
