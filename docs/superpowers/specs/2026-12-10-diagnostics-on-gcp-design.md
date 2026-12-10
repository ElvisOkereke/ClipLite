# Diagnostics backend on Google Cloud (replaces Fly.io + Cloudflare R2)

Status: approved by owner 2026-12-10. Amends `2026-12-09-auto-diagnostics-design.md` §2 goals 8, 11 and 12, plus §6 and §7a.10. Branch `phase4/gcp`.

## Why
The owner wants the backend free until ClipLite earns money, with costs bounded, and prefers GCP: the gcloud CLI is already set up, and GCP matters for ML Eng/MLOps roles and for later BigQuery/Vertex work. Fly keeps a VM running all the time (about $3.70/month, with no cap on the free plan), and Cloudflare R2 has no spend cap. Cloud Run scales to zero, and its free tier covers friend scale.

## Target architecture
- **Compute: Cloud Run (service `cliplite-diagnostics`, region `us-east4`).**
  - The region is close to Neon's aws-us-east-1.
  - Sizing: min instances 0, **max instances 1** (a hard ceiling on compute, and it keeps the in-memory rate limiter correct), 1 vCPU, 512 MiB, concurrency 40, request timeout 120 s.
  - Image comes from Artifact Registry. Secrets come from Secret Manager.
- **Storage: Google Cloud Storage bucket, same location as the service.**
  - Uniform bucket-level access, public access prevention enforced, and a lifecycle rule that deletes objects after 90 days.
  - The server uses GCS's S3-compatible XML API (`https://storage.googleapis.com`, SigV4 with an **HMAC key** of a dedicated service account), so the existing `rusty-s3` client and presigned PUT and GET keep working.
  - Upload size enforcement must be re-verified against GCS (signed `content-length`). If GCS doesn't honour it, add `x-goog-content-length-range`.
- **Database: Neon, unchanged** (the existing Neon project). The pool sets `idle_timeout` to 60 s and `min_connections` to 0, so Neon's compute scales to zero between bursts and stays inside the free 100 CU-hours.
- **Background reaper:** Cloud Run instances sleep, so the in-process hourly loop is replaced. The env var `REAPER_MODE` takes `internal` (default, as today) or `external`.
  - With `external`, an endpoint `POST /internal/reap` runs one reaper pass.
  - Authorization is a bearer `REAPER_TOKEN` from Secret Manager, compared in constant time. The route returns 404 if the token is unset.
  - Cloud Scheduler calls it hourly.
- **Client IP for rate limits:** a new setting, `CLIENT_IP_SOURCE`, with values `peer`, `fly` and `cloud_run`.
  - Behind Cloud Run, the client IP is the **last entry of `X-Forwarded-For`** as appended by Google's front end. Taking the last entry means a client can't spoof the header.
  - Default: `cloud_run` when env `K_SERVICE` is set (Cloud Run sets it), `fly` when `FLY_APP_NAME` is set, `peer` otherwise.
  - `TRUST_FLY_CLIENT_IP` still works for back-compat, mapping to `fly`.
- **Global create ceiling:** configurable with `GLOBAL_CREATES_PER_HOUR`, **default 30**. That bounds worst-case storage growth to about 30 × 5 MB per hour.
- **Deploy: GitHub Actions with Workload Identity Federation**, so no service-account keys exist anywhere.
  - A deployer service account is limited to pushing to Artifact Registry and deploying that one Cloud Run service.
  - The job builds the image, pushes it, then runs `gcloud run deploy`.
  - It stays behind the protected `production` environment with the owner as reviewer.
- **Infrastructure as code:** Terraform with the `google` provider, in `infra/terraform`, replacing the Cloudflare and Fly config. It covers:
  - the dedicated project's APIs
  - Artifact Registry
  - the bucket, its HMAC service account and key
  - the runtime and deployer service accounts (the Scheduler job is made with gcloud and a bearer header, so it has no service account), with least-privilege IAM
  - the Secret Manager secrets, which Terraform creates **empty**; values are added with gcloud, piped in, never in state
  - the Cloud Run service
  - the Cloud Scheduler job
  - the WIF pool and provider, restricted to `ElvisOkereke/ClipLite` and the `production` environment
  - the billing budget and kill switch

  Neon stays as is: it's created outside Terraform, and importing it is optional.
- **Cost guardrails (the hard cap):**
  - A **dedicated GCP project** (`cliplite-diag-<suffix>`) linked to the owner's billing account.
  - A billing budget of $5/month with email alerts at 50%, 90% and 100%.
  - A **kill switch**: the budget publishes to Pub/Sub, and a small Cloud Function (2nd gen, Python) detaches billing from *this project only* when actual cost reaches or exceeds the budget. This is Google's documented pattern. The function's service account has `billing.projectManager` on this project, plus `roles/browser` so it can read the project.
  - The docs explain the consequence: everything in the project stops until billing is re-linked. That's why the project is dedicated.

## What goes away
`fly.toml`, the Fly deploy job, the Cloudflare and Neon Terraform files, and the R2-specific docs. Git history keeps them. Deleting the empty Fly app is a separate decision for the owner.

## Non-goals
Cloud SQL, a GKE or VM setup, multi-region, and a custom domain (the default `run.app` URL is used).

## Owner checks
1. The dashboard login works at the Cloud Run URL.
2. "Send a report now" appears on the dashboard.
3. A wrong-size upload is refused by GCS.
4. The budget alert email arrives (send a test notification).
5. The kill-switch function's dry-run log shows it would detach billing.
