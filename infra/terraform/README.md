# ClipLite diagnostics infrastructure (Google Cloud)

Terraform for everything the diagnostics API needs on GCP, in one dedicated project (`cliplite-diag-<suffix>`). Postgres stays on Neon, outside Terraform.

| File | Resources |
|---|---|
| `main.tf` | Enabled APIs; Artifact Registry repo `cliplite`; report bucket (uniform access, public access prevention, 90-day delete); `diag-storage` service account (owner of the HMAC key); the Secret Manager secrets, created **empty** |
| `run.tf` | `diag-run` runtime service account; Cloud Run service `cliplite-diagnostics` (min 0, max 1, 1 vCPU, 512 MiB, concurrency 40, 120 s, public) |
| `wif.tf` | Workload Identity pool `github` and provider `github-actions` (only `ElvisOkereke/ClipLite` in the `production` environment); `diag-deployer` service account |
| `budget.tf` | Pub/Sub topic `budget-alerts`; $5 monthly budget (emails at 50/90/100%); kill-switch Cloud Function `budget-killswitch` with its runtime, trigger and build service accounts, source bucket and build repository |

## Who can do what

| Principal | Role | On |
|---|---|---|
| `diag-storage` | `storage.objectAdmin` | the report bucket only |
| `diag-run` | `secretmanager.secretAccessor` | each of the 8 app secrets (per secret) |
| `allUsers` | `run.invoker` | the Cloud Run service (the app does its own auth) |
| GitHub OIDC principals of `attribute.repository/ElvisOkereke/ClipLite` (and the provider condition: environment `production`) | `iam.workloadIdentityUser` | `diag-deployer` |
| `diag-deployer` | `artifactregistry.writer` | repo `cliplite` |
| `diag-deployer` | `run.developer` | service `cliplite-diagnostics` |
| `diag-deployer` | `iam.serviceAccountUser` | `diag-run` |
| `budget-killswitch` | `billing.projectManager` | this project |
| `budget-killswitch-trigger` | `run.invoker` | the kill-switch function's service |
| `budget-killswitch-build` | `logging.logWriter` | this project |
| `budget-killswitch-build` | `artifactregistry.writer` | repo `killswitch-build` |
| `budget-killswitch-build` | `storage.objectViewer` | the kill-switch source bucket |
| `billing-budget-alert@system.gserviceaccount.com` | `pubsub.publisher` | topic `budget-alerts` |

## What is deliberately not in Terraform

Nothing secret is in the configuration or the state. Secret Manager secrets are created empty, and their values are piped in with gcloud.

- **The HMAC key.** `google_storage_hmac_key` would store the secret key in state, so the key is created with `gcloud storage hmac create` and piped straight into Secret Manager.
- **The Cloud Scheduler job** that calls `POST /internal/reap` hourly. The endpoint expects `Authorization: Bearer <REAPER_TOKEN>`. OIDC does not fit: the service is public, so Cloud Run would not check an OIDC token, and the app only knows the shared token. A Terraform job would hold the token in its headers, and so in state (a refresh reads the headers back even with `ignore_changes`). The job is created once with gcloud, from Secret Manager.
- **The service image.** The first apply uses a public placeholder (`var.image`). After that, CI deploys with `gcloud run deploy`, and Terraform ignores the image.

## First-time setup

Run these in Git Bash, from `infra/terraform`. Use the project id and the billing account id; neither one is committed.

```bash
P=cliplite-diag-xxxxxx          # the project id
BA=000000-000000-000000         # the billing account id
R=us-east4

# 0. Credentials for Terraform, with the project as quota project. Pre-enable the
#    APIs that Terraform needs before it can enable the others.
gcloud auth application-default login
gcloud auth application-default set-quota-project "$P"
gcloud services enable serviceusage.googleapis.com cloudresourcemanager.googleapis.com \
  billingbudgets.googleapis.com cloudbilling.googleapis.com --project "$P"

terraform init

# 1. Phase one: everything except Cloud Run. Cloud Run cannot create a revision
#    while any secret it references has no version.
terraform apply -var project_id="$P" -var billing_account="$BA" \
  -target=google_secret_manager_secret.app -target=google_service_account.storage \
  -target=google_storage_bucket_iam_member.storage_object_admin

# 2. Secret values, piped (never in a file, the shell history or state).
SA=$(terraform output -raw storage_service_account 2>/dev/null || echo "diag-storage@$P.iam.gserviceaccount.com")
read -r ACCESS SECRET < <(gcloud storage hmac create "$SA" --project "$P" --format='value(metadata.accessId,secret)')
printf %s "$ACCESS" | gcloud secrets versions add S3_ACCESS_KEY_ID     --project "$P" --data-file=-
printf %s "$SECRET" | gcloud secrets versions add S3_SECRET_ACCESS_KEY --project "$P" --data-file=-
unset ACCESS SECRET

openssl rand -base64 48 | tr -d '\n' | gcloud secrets versions add SESSION_KEY  --project "$P" --data-file=-
openssl rand -hex 32    | tr -d '\n' | gcloud secrets versions add REAPER_TOKEN --project "$P" --data-file=-
gh api user --jq .id    | tr -d '\n' | gcloud secrets versions add DASHBOARD_GITHUB_USER_IDS --project "$P" --data-file=-

# Neon DIRECT (not -pooler) connection string, typed or pasted without echo:
read -rs DB && printf %s "$DB" | gcloud secrets versions add DATABASE_URL --project "$P" --data-file=- ; unset DB

# GitHub OAuth app with callback https://cliplite-diagnostics-<project number>.us-east4.run.app/auth/callback
# (the project number is `gcloud projects describe "$P" --format='value(projectNumber)'`):
read -rs ID  && printf %s "$ID"  | gcloud secrets versions add GITHUB_CLIENT_ID     --project "$P" --data-file=- ; unset ID
read -rs SEC && printf %s "$SEC" | gcloud secrets versions add GITHUB_CLIENT_SECRET --project "$P" --data-file=- ; unset SEC

# 3. Phase two: the rest (Cloud Run with the placeholder image, WIF, budget, kill switch).
terraform apply -var project_id="$P" -var billing_account="$BA"   # add -var alert_email=... if wanted

# 4. Hourly reaper job (the token goes from Secret Manager straight into the job).
URL=$(terraform output -raw service_url)
gcloud scheduler jobs create http diag-reap --project "$P" --location "$R" \
  --schedule "17 * * * *" --time-zone UTC --http-method POST \
  --uri "$URL/internal/reap" --attempt-deadline 120s \
  --headers "Authorization=Bearer $(gcloud secrets versions access latest --secret REAPER_TOKEN --project "$P")"

# 5. Repository variables (not secrets) for the deploy job; then a push to main deploys.
#    (`terraform output github_variables` shows the same values.)
N=$(gcloud projects describe "$P" --format='value(projectNumber)')
gh variable set GCP_PROJECT      --repo ElvisOkereke/ClipLite --body "$P"
gh variable set GCP_REGION       --repo ElvisOkereke/ClipLite --body "$R"
gh variable set GCP_WIF_PROVIDER --repo ElvisOkereke/ClipLite --body "projects/$N/locations/global/workloadIdentityPools/github/providers/github-actions"
gh variable set GCP_DEPLOYER_SA  --repo ElvisOkereke/ClipLite --body "diag-deployer@$P.iam.gserviceaccount.com"
```

If you rotate `REAPER_TOKEN`, update the job's header too (`gcloud scheduler jobs update http diag-reap --update-headers ...`).

## The kill switch

When actual cost for the month reaches the budget, `budget-killswitch` detaches the billing account from this project, and **everything in the project stops** until billing is re-linked by hand (Billing > Account management > Link a project). The function only ever acts on the project in its `TARGET_PROJECT_ID` env var; the project id is never taken from the message. It does nothing for costs under the budget, malformed messages, a missing project, or billing that is already off, so duplicate messages are harmless. Source and tests: [`infra/killswitch`](../killswitch).

It starts in **dry-run** mode (`killswitch_dry_run = true`): it reads the billing state and logs what it would do, but changes nothing. To test it, then arm it:

```bash
gcloud pubsub topics publish budget-alerts --project "$P" \
  --message '{"budgetDisplayName":"test","costAmount":5,"budgetAmount":5,"currencyCode":"USD"}'
gcloud functions logs read budget-killswitch --region "$R" --project "$P" --limit 20
# Expect: "DRY RUN: would detach billing from projects/<id>".
terraform apply -var project_id="$P" -var billing_account="$BA" -var killswitch_dry_run=false
```

Once it is armed, never publish a test message with `costAmount >= budgetAmount`: it would really detach billing.

## State

State is local and git-ignored (`*.tfstate*`). It holds no secret values, but it does describe the project, so keep it private and backed up. Never commit `*.tfvars`.

## Validation

CI (`.github/workflows/terraform.yml`) runs `terraform fmt -check`, `terraform init -backend=false` and `terraform validate` with no credentials, plus the kill-switch tests with pytest. Provider versions are pinned in `versions.tf` and `.terraform.lock.hcl` (hashes for Linux, Windows and macOS).
