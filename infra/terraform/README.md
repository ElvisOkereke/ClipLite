# ClipLite diagnostics infrastructure (Google Cloud)

Terraform for everything the diagnostics API needs on GCP, in one dedicated project (`cliplite-diag-<suffix>`). Postgres stays on Neon, outside Terraform.

Cost: Secret Manager's free tier covers 6 active secret versions and this setup has 13, so about $0.50 a month. Cloud Run, Scheduler, Pub/Sub and Functions stay inside their free tiers at friend scale. The bucket lives in us-east4 (next to the service and to Neon), where Cloud Storage's Always Free tier does **not** apply (it covers only us-east1, us-west1 and us-central1), so bundles cost a few cents per GB-month, well inside the budget.

| File | Resources |
|---|---|
| `main.tf` | Enabled APIs; Artifact Registry repo `cliplite`; report bucket (uniform access, public access prevention, 90-day delete); `diag-storage` service account (owner of the HMAC key); the Secret Manager secrets, created **empty** |
| `run.tf` | `diag-run` runtime service account; Cloud Run service `cliplite-diagnostics` (min 0, max 1, 1 vCPU, 512 MiB, concurrency 40, 900 s, public; plain env for the agent loop) |
| `run.tf` (logging) | `google_logging_project_exclusion` `drop-cloud-run-request-logs`: Cloud Run request logs (client IP, user agent, URL with the install id) are never stored, which keeps `docs/privacy.md` true. App stdout logs still are |
| `wif.tf` | Workload Identity pool `github` and provider `github-actions` (only `ElvisOkereke/ClipLite`, pinned by its immutable repository and owner ids, on `refs/heads/main` in the `production` environment); `diag-deployer` service account |
| `budget.tf` | Pub/Sub topic `budget-alerts`; $5 monthly budget (emails at 50/90/100%); kill-switch Cloud Function `budget-killswitch` with its runtime, trigger and build service accounts, source bucket and build repository |

## Who can do what

| Principal | Role | On |
|---|---|---|
| `diag-storage` | `storage.objectAdmin` | the report bucket only |
| `diag-run` | `secretmanager.secretAccessor` | each of the 13 app secrets (per secret) |
| `allUsers` | `run.invoker` | the Cloud Run service (the app does its own auth) |
| GitHub OIDC principals of `attribute.repository_id/1226809013` (the provider also requires owner id `57872669`, environment `production` and ref `refs/heads/main`) | `iam.workloadIdentityUser` | `diag-deployer` |
| `diag-deployer` | `artifactregistry.writer` | repo `cliplite` |
| `diag-deployer` | `run.developer` | service `cliplite-diagnostics` |
| `diag-deployer` | `iam.serviceAccountUser` | `diag-run` |
| `budget-killswitch` | `billing.projectManager` | this project |
| `budget-killswitch` | `browser` (read-only project metadata, so it can read the billing state) | this project |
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
# (If ADC isn't set up, Terraform also takes a short-lived token from your gcloud
#  login: export GOOGLE_OAUTH_ACCESS_TOKEN=$(gcloud auth print-access-token), valid ~1 hour.)
gcloud services enable serviceusage.googleapis.com cloudresourcemanager.googleapis.com \
  billingbudgets.googleapis.com cloudbilling.googleapis.com --project "$P"

# Create the Google service agents up front. On a fresh project they appear lazily,
# and the kill-switch trigger fails validation ("Caller does not have required
# permission to use project") until they exist and their roles propagate (1-2 min).
for s in eventarc pubsub cloudfunctions run; do
  gcloud beta services identity create --service=$s.googleapis.com --project "$P"
done

terraform init

# Budget currency: the amount is in the billing account's currency. If this does
# not print USD, pass -var budget_usd=<the equivalent of $5> to every apply below.
gcloud billing accounts describe "$BA" --format='value(currencyCode)'

# 1. Phase one: just the secrets and the HMAC key's owner (plus the APIs and the
#    bucket they depend on), so values can be added before Cloud Run references
#    them. Cloud Run cannot create a revision while any secret has no version.
terraform apply -var project_id="$P" -var billing_account="$BA" \
  -target=google_secret_manager_secret.app -target=google_service_account.storage \
  -target=google_storage_bucket_iam_member.storage_object_admin

# 2. Secret values, piped (never in a file, the shell history or state).
#    On Windows (Git Bash), gcloud, openssl and gh end their output with \r\n, so
#    every pipe below strips \r as well: a stray \r silently breaks keys and tokens.
SA=$(terraform output -raw storage_service_account 2>/dev/null || echo "diag-storage@$P.iam.gserviceaccount.com")
read -r ACCESS SECRET < <(gcloud storage hmac create "$SA" --project "$P" --format='value(metadata.accessId,secret)' | tr -d '\r')
if [ -n "$ACCESS" ] && [ -n "$SECRET" ]; then
  printf %s "$ACCESS" | gcloud secrets versions add S3_ACCESS_KEY_ID     --project "$P" --data-file=-
  printf %s "$SECRET" | gcloud secrets versions add S3_SECRET_ACCESS_KEY --project "$P" --data-file=-
else
  # The output fields differ in this gcloud version, so nothing was stored. Delete
  # the orphaned key (gcloud storage hmac list, then update --deactivate, delete) and retry.
  echo "hmac create output not parsed; see: gcloud storage hmac list --project $P"
fi
unset ACCESS SECRET

openssl rand -base64 48 | tr -d '\r\n' | gcloud secrets versions add SESSION_KEY  --project "$P" --data-file=-
openssl rand -hex 32    | tr -d '\r\n' | gcloud secrets versions add REAPER_TOKEN --project "$P" --data-file=-
gh api user --jq .id    | tr -d '\r\n' | gcloud secrets versions add DASHBOARD_GITHUB_USER_IDS --project "$P" --data-file=-

# Neon DIRECT (not -pooler) connection string, typed or pasted without echo:
read -rs DB && printf %s "$DB" | gcloud secrets versions add DATABASE_URL --project "$P" --data-file=- ; unset DB

# GitHub OAuth app with callback https://cliplite-diagnostics-<project number>.us-east4.run.app/auth/callback
# (the project number is `gcloud projects describe "$P" --format='value(projectNumber)'`):
read -rs ID  && printf %s "$ID"  | gcloud secrets versions add GITHUB_CLIENT_ID     --project "$P" --data-file=- ; unset ID
read -rs SEC && printf %s "$SEC" | gcloud secrets versions add GITHUB_CLIENT_SECRET --project "$P" --data-file=- ; unset SEC
# The OAuth app needs the service URL, which exists only after phase two. Until then,
# store a placeholder in both so Cloud Run can start; add the real values later and
# redeploy (a new revision reads `latest`):
#   printf placeholder | gcloud secrets versions add GITHUB_CLIENT_ID     --project "$P" --data-file=-
#   printf placeholder | gcloud secrets versions add GITHUB_CLIENT_SECRET --project "$P" --data-file=-

# 3. Phase two: the rest (Cloud Run with the placeholder image, WIF, budget, kill switch).
terraform apply -var project_id="$P" -var billing_account="$BA"   # add -var alert_email=... if wanted

# 4. Hourly reaper job. The token goes from Secret Manager straight into the job
#    (briefly visible in gcloud's argv to local `ps`; fine on a single-user machine).
URL=$(terraform output -raw service_url)
gcloud scheduler jobs create http diag-reap --project "$P" --location "$R" \
  --schedule "17 * * * *" --time-zone UTC --http-method POST \
  --uri "$URL/internal/reap" --attempt-deadline 120s \
  --headers "Authorization=Bearer $(gcloud secrets versions access latest --secret REAPER_TOKEN --project "$P" | tr -d '\r\n')"
# After the first real deploy, check it end to end: run it once, then read the job's
# last attempt (request logs are excluded, see run.tf):
#   gcloud scheduler jobs describe diag-reap --location "$R" --project "$P" --format='value(status,lastAttemptTime)'
# An empty status means success. A 401 or 404 means the header was dropped or the
# service has no REAPER_TOKEN.
# gcloud scheduler jobs run diag-reap --location "$R" --project "$P"   # only after the first real deploy

# 5. The protected `production` environment: the WIF provider only trusts jobs in
#    it, on main. Owner as required reviewer; deployments only from main. PUT is
#    idempotent. After this, every push to main that touches the service waits
#    for the owner's approval before it deploys.
OWNER_ID=$(gh api user --jq .id | tr -d '\r')
gh api -X PUT repos/ElvisOkereke/ClipLite/environments/production --input - <<EOF
{"reviewers":[{"type":"User","id":$OWNER_ID}],
 "deployment_branch_policy":{"protected_branches":false,"custom_branch_policies":true}}
EOF
gh api -X POST repos/ElvisOkereke/ClipLite/environments/production/deployment-branch-policies \
  -f name=main -f type=branch   # an error saying main already exists is fine

# 6. Repository variables (not secrets) for the deploy job; then deploy: `gh workflow run diagnostics-api --ref main` (later, any push to main touching the service deploys).
#    (`terraform output github_variables` shows the same values.)
N=$(gcloud projects describe "$P" --format='value(projectNumber)')
gh variable set GCP_PROJECT      --repo ElvisOkereke/ClipLite --body "$P"
gh variable set GCP_REGION       --repo ElvisOkereke/ClipLite --body "$R"
gh variable set GCP_WIF_PROVIDER --repo ElvisOkereke/ClipLite --body "projects/$N/locations/global/workloadIdentityPools/github/providers/github-actions"
gh variable set GCP_DEPLOYER_SA  --repo ElvisOkereke/ClipLite --body "diag-deployer@$P.iam.gserviceaccount.com"
```

After rotating any secret, disable or destroy the old version (`gcloud secrets versions disable`): old versions stay enabled and billed. If you rotate `REAPER_TOKEN`, update the headers of `diag-reap` and `diag-triage` too (`gcloud scheduler jobs update http <job> --update-headers ...`).

## Agent loop setup (one time)

The agent loop adds five empty secrets (`FUELIX_API_KEY`, `GITHUB_APP_ID`, `GITHUB_APP_INSTALLATION_ID`, `GITHUB_APP_PRIVATE_KEY`, `AGENT_LEDGER_TOKEN`) and plain Cloud Run env (`TRIAGE_MIN_INSTALLS=2`, `TRIAGE_MIN_REPORTS=3`, `AGENT_MIN_CONSENT_VERSION=2`, `AGENT_MONTHLY_CAP_USD=50`, `GITHUB_REPO`, `GITHUB_REPOSITORY_ID`, `FUELIX_BASE_URL`). The triage thresholds are both required: an issue opens only when a problem is seen on at least 2 installs **and** in at least 3 reports. The request timeout is 900 s for streaming, and max instances stays 1 (startup recovery of run reservations assumes one instance). `OIDC_AUDIENCE` is unset, so it defaults to `PUBLIC_BASE_URL`. The old `AGENT_EVIDENCE_TOKEN` and `GITHUB_ISSUES_TOKEN` are retired; the service ignores them if set.

The five secrets and their IAM grants are always created, but Cloud Run mounts them only when the Terraform variable `agent_loop_enabled` is `true` (default `false`). A revision can't start while a mounted secret has no version, and the server treats each missing value as "that feature is off", so the order is:

1. `terraform apply` as usual. The five secrets are created empty and **not** mounted; the service keeps running with every agent feature off (no ledger, no model proxy, no triage).
2. Add the values (steps 1-3 below). If the GitHub App doesn't exist yet, wait: all five must have a version before the next step.
3. `terraform apply -var agent_loop_enabled=true` (or set `agent_loop_enabled = true` in your local `terraform.tfvars`, so a later plain apply doesn't unmount them). This rolls a revision that reads all five.

Git Bash, same variables as above (`P`, `R`, `URL`). Every pipe strips `\r`, and no value is printed.

```bash
# 1. The Fuel iX key, from the owner's Claude Code settings (never echoed).
python -c "import json,os;print(json.load(open(os.path.expanduser('~/.claude/settings.json')))['env']['ANTHROPIC_AUTH_TOKEN'],end='')" \
  | tr -d '\r\n' | gcloud secrets versions add FUELIX_API_KEY --project "$P" --data-file=-

# 2. The ledger token: one value, into Secret Manager and the GitHub environment
#    `agent-ledger` (create the environment first, step 4).
TOK=$(openssl rand -hex 32 | tr -d '\r\n')
printf %s "$TOK" | gcloud secrets versions add AGENT_LEDGER_TOKEN --project "$P" --data-file=-
printf %s "$TOK" | gh secret set AGENT_LEDGER_TOKEN --env agent-ledger --repo ElvisOkereke/ClipLite
unset TOK

# 3. The GitHub App (docs/agent-loop.md, "Owner steps"). The owner leaves
#    github-app.txt (GITHUB_APP_ID=..., GITHUB_APP_INSTALLATION_ID=...) and
#    github-app.pem in C:\tmp\cliplite-secrets; import them, then delete them.
D=/c/tmp/cliplite-secrets
for K in GITHUB_APP_ID GITHUB_APP_INSTALLATION_ID; do
  grep "^$K=" "$D/github-app.txt" | cut -d= -f2- | tr -d '\r\n' \
    | gcloud secrets versions add "$K" --project "$P" --data-file=-
done
tr -d '\r' < "$D/github-app.pem" | gcloud secrets versions add GITHUB_APP_PRIVATE_KEY --project "$P" --data-file=-
rm -f "$D/github-app.txt" "$D/github-app.pem"

# 4. GitHub environments, main only. `agent` holds no secrets; `agent-ledger`
#    holds the ledger token. DIAG_API_URL is a repository variable, so preflight,
#    the agent job and publish all read it (the workflow has no fallback URL).
for E in agent agent-ledger; do
  gh api -X PUT "repos/ElvisOkereke/ClipLite/environments/$E" --input - <<JSON
{"deployment_branch_policy":{"protected_branches":false,"custom_branch_policies":true}}
JSON
  gh api -X POST "repos/ElvisOkereke/ClipLite/environments/$E/deployment-branch-policies" \
    -f name=main -f type=branch   # an error saying main already exists is fine
done
gh variable set DIAG_API_URL --repo ElvisOkereke/ClipLite --body "$URL"
gh variable delete DIAG_API_URL --env agent --repo ElvisOkereke/ClipLite   # an earlier setup's copy; "not found" is fine
# Remove what the old design left in `agent` (a "not found" is fine):
for S in FUELIX_API_KEY AGENT_LEDGER_TOKEN AGENT_EVIDENCE_TOKEN; do
  gh secret delete "$S" --env agent --repo ElvisOkereke/ClipLite
done
gh variable delete FUELIX_BASE_URL --env agent --repo ElvisOkereke/ClipLite

# 5. Hourly triage job, shaped like diag-reap, at minute 47.
gcloud scheduler jobs create http diag-triage --project "$P" --location "$R" \
  --schedule "47 * * * *" --time-zone UTC --http-method POST \
  --uri "$URL/internal/triage" --attempt-deadline 120s \
  --headers "Authorization=Bearer $(gcloud secrets versions access latest --secret REAPER_TOKEN --project "$P" | tr -d '\r\n')"
# After a real deploy: gcloud scheduler jobs run diag-triage --location "$R" --project "$P"

# 6. Labels (--force updates one that exists).
for L in agent:fix agent:upkeep agent:design agent:build agent:opus agent:running agent:done \
         agent:blocked agent:over-budget needs-hardware-check from-diagnostics bug; do
  gh label create "$L" --repo ElvisOkereke/ClipLite --force
done

# 7. CodeQL default setup.
gh api -X PATCH repos/ElvisOkereke/ClipLite/code-scanning/default-setup -f state=configured
```

Order: do steps 1-3 before applying with `agent_loop_enabled=true` (a revision cannot start while a mounted secret has no version). The server also refuses to start with only some of `GITHUB_APP_*` set, so give all three a value. Don't deploy (apply or `gcloud run deploy`) while an agent run is in flight: see `docs/agent-loop.md`, Known limits. How the loop works and how to use it: [`docs/agent-loop.md`](../../docs/agent-loop.md).

## The kill switch

When actual cost for the month reaches the budget, `budget-killswitch` detaches the billing account from this project, and **everything in the project stops** until billing is re-linked by hand (Billing > Account management > Link a project). The function only ever acts on the project in its `TARGET_PROJECT_ID` env var; the project id is never taken from the message. It does nothing for costs under the budget, malformed messages, a missing project, or billing that is already off, so duplicate messages are harmless. Source and tests: [`infra/killswitch`](../killswitch).

It is not instantaneous. Billing data lags by hours and budget notifications arrive a few times a day, so spend can overshoot the budget before the switch fires. Detaching billing stops paid services, and Google warns that some resources may be deleted if billing stays off.

It starts in **dry-run** mode (`killswitch_dry_run = true`): it reads the billing state and logs what it would do, but changes nothing. To test it, then arm it:

```bash
gcloud pubsub topics publish budget-alerts --project "$P" \
  --message '{"budgetDisplayName":"test","costAmount":5,"budgetAmount":5,"currencyCode":"USD"}'
gcloud functions logs read budget-killswitch --region "$R" --project "$P" --limit 20
# Expect: "DRY RUN: would detach billing from projects/<id>".
# If the log shows PermissionDenied instead, the function cannot read the billing
# state and would never fire: do NOT arm it (leave killswitch_dry_run=true) until
# that is fixed.
terraform apply -var project_id="$P" -var billing_account="$BA" -var killswitch_dry_run=false
```

Once it is armed, never publish a test message with `costAmount >= budgetAmount`: it would really detach billing.

## Troubleshooting

- **The first apply fails on the Eventarc trigger or the function** with a permission error for a Google service agent: on a fresh project the agents' roles take a few minutes to propagate. Run `terraform apply` again.
- **The first kill-switch test logs "The request was not authenticated … lacks run.routes.invoke"** instead of the DRY RUN line: the trigger's invoker grant hadn't propagated yet. Publish the test message again a minute later.
- **The kill-switch build fails with a storage 403**: Cloud Functions staged the source in its own `gcf-v2-sources-<project number>-<region>` bucket. Grant `budget-killswitch-build` `roles/storage.objectViewer` on that bucket and apply again.
- **The first Cloud Run revision fails with permission denied on a secret**: IAM propagation after the grants. Run `terraform apply` again.
- **`terraform destroy` refuses to delete the Cloud Run service**: the provider turns on `deletion_protection` by default. Apply with `deletion_protection = false` on `google_cloud_run_v2_service.api` first.

## State

After setup, keep the apply values in a local `terraform.tfvars` (git-ignored; copy `terraform.tfvars.example`) with `killswitch_dry_run = false` and any `budget_usd` override, so a later plain `terraform apply` can't quietly put the kill switch back into dry run.

State is local and git-ignored (`*.tfstate*`). It holds no secret values, but it does describe the project, so keep it private and backed up. Never commit `*.tfvars`.

## Validation

CI (`.github/workflows/terraform.yml`) runs `terraform fmt -check`, `terraform init -backend=false` and `terraform validate` with no credentials, plus the kill-switch tests with pytest. Provider versions are pinned in `versions.tf` and `.terraform.lock.hcl` (hashes for Linux, Windows and macOS).
