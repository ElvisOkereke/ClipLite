# Diagnostics: owner setup checklist

The diagnostics pipeline (desktop reports, the ingestion API, the triage dashboard) is built and tested, but **not deployed**. Nothing is created in any cloud until you work through this list. It takes about an hour and costs roughly $0 to $5 a month at friend-group scale (Fly shared-cpu machine; R2 and Neon free tiers).

You will make four accounts or tokens, then provision storage and a database with Terraform, then deploy the API to Fly.io.

Commands are PowerShell. Replace `<app>` with your Fly app name (the default is `cliplite-diagnostics`; Fly app names are global, so if it is taken pick another and edit `app = ...` in `services/diagnostics-api/fly.toml`). The API's public address is then `https://<app>.fly.dev`.

Install once: [Terraform](https://developer.hashicorp.com/terraform/install), [flyctl](https://fly.io/docs/flyctl/install/) and the [GitHub CLI](https://cli.github.com/) (`gh auth login`).

## 1. Cloudflare account and R2 token

1. Sign up at <https://dash.cloudflare.com/sign-up>. R2 needs a payment method on file, even though the free tier (10 GB) covers this project.
2. In the sidebar open **Storage & databases, then R2 object storage**, and enable R2 when asked.
3. Copy your **Account ID** from the R2 overview page (right-hand side).
4. Create the token Terraform will use: **My Profile, API Tokens, Create Token, Create Custom Token**.
   - Permissions: **Account**, **Workers R2 Storage**, **Edit**.
   - Account resources: include your account.
   - Create it and copy the token value (shown once). Call it the *Terraform R2 token*.

The S3 keys the API itself uses are made in step 6, after the bucket exists.

## 2. Neon account and API key

1. Sign up at <https://console.neon.tech>. The free plan is enough.
2. Open **Account settings, API keys, Create new API key**. Name it `cliplite-terraform` and copy the key (shown once).

Terraform creates the project, database and role. Do not create them by hand.

## 3. Fly.io account and app

1. Sign up at <https://fly.io/app/sign-up> (a card is required) and log in: `fly auth login`.
2. Create the app. This only reserves the name; nothing runs yet:

   ```powershell
   fly apps create <app>
   ```

3. Create a deploy-scoped token for GitHub Actions (it can only deploy this one app, unlike a personal token) and keep it for step 7:

   ```powershell
   fly tokens create deploy -a <app>
   ```

## 4. GitHub OAuth app (dashboard sign-in)

1. Go to <https://github.com/settings/developers>, **OAuth Apps, New OAuth App**.
2. Fill in:
   - Application name: `ClipLite diagnostics`
   - Homepage URL: `https://<app>.fly.dev`
   - Authorization callback URL: `https://<app>.fly.dev/auth/callback`
3. Register it, then **Generate a new client secret**. Copy the Client ID and the secret (shown once).

## 5. Terraform: R2 bucket and Neon database

From the repo root:

```powershell
cd infra\terraform
$env:TF_VAR_cloudflare_api_token  = "<Terraform R2 token from step 1>"
$env:TF_VAR_cloudflare_account_id = "<Account ID from step 1>"
$env:TF_VAR_neon_api_key          = "<Neon API key from step 2>"
terraform init
terraform plan        # read it: 1 bucket, 1 lifecycle rule, 1 Neon project, 1 role, 1 database
terraform apply
```

Then collect the values you need for step 6:

```powershell
terraform output r2_endpoint                 # R2_ENDPOINT
terraform output -raw database_url           # DATABASE_URL (a secret: do not paste it anywhere public)
```

Commit the `.terraform.lock.hcl` file that `terraform init` created. Do **not** commit `terraform.tfstate` (it contains the database password; it is git-ignored). Back it up somewhere private.

## 6. R2 S3 keys, then `fly secrets set`

1. In the Cloudflare dashboard open **R2 object storage, API, Manage API tokens, Create Account API token** (or *Create API token*).
   - Permission: **Object Read & Write**.
   - Specify bucket: `cliplite-diagnostics` only.
   - Create it and copy the **Access Key ID** and **Secret Access Key** (shown once). Ignore the other token values.
2. Generate the session signing key (at least 32 bytes). With Git Bash or WSL:

   ```bash
   openssl rand -base64 48
   ```

   or in PowerShell, using the cryptographic random generator:

   ```powershell
   $b = New-Object byte[] 48; [Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($b); [Convert]::ToBase64String($b)
   ```

   Don't use `Get-Random` for this: it isn't cryptographically secure, and a guessable key lets someone forge your dashboard login. Rotating this key later signs everyone out.
3. Set every secret. `--stage` stores them without trying to deploy (there is nothing to deploy to yet):

   ```powershell
   fly secrets set --stage -a <app> `
     DATABASE_URL="<terraform output -raw database_url>" `
     R2_ENDPOINT="<terraform output r2_endpoint>" `
     R2_BUCKET="cliplite-diagnostics" `
     R2_ACCESS_KEY_ID="<R2 Access Key ID>" `
     R2_SECRET_ACCESS_KEY="<R2 Secret Access Key>" `
     PUBLIC_BASE_URL="https://<app>.fly.dev" `
     SESSION_KEY="<the openssl output>" `
     GITHUB_CLIENT_ID="<OAuth Client ID>" `
     GITHUB_CLIENT_SECRET="<OAuth client secret>"
   ```

Optional variables the API also reads: `PORT` (default 8080, matches `fly.toml`), `DASHBOARD_DIR` (set in the image) and `TRUST_FLY_CLIENT_IP`. The last one defaults to **on** when running on Fly (the platform sets `FLY_APP_NAME`), which is what you want: the per-IP rate limit then uses the `Fly-Client-IP` header that Fly's proxy overwrites. Leave it unset.

## 7. GitHub Actions secrets

In the repo: **Settings, Secrets and variables, Actions, New repository secret** (or `gh secret set <NAME>`).

| Secret | Value | Used by |
|---|---|---|
| `FLY_API_TOKEN` | the deploy token from step 3 | the `deploy` job in `.github/workflows/diagnostics-api.yml`. Until it exists, that job is skipped, not failed. |
| `CLIPLITE_DIAG_URL` | `https://<app>.fly.dev` | desktop release builds (see below) |

**Protect the deploy with an environment.** The `deploy` job runs in a GitHub environment named `production`. Create it first: **Settings, Environments, New environment**, name `production`, tick **Required reviewers** and add yourself (and optionally restrict **Deployment branches** to `main`). Then store `FLY_API_TOKEN` as an *environment* secret there (or as a repository secret) so only approved runs of that job can read it. Each deploy then waits for your approval. If the environment doesn't exist GitHub creates it with no protection, so do this before adding the token. Note that once the environment requires a reviewer, every push to `main` that touches the service waits for your approval, even before `FLY_API_TOKEN` is set (the job then skips). Also check once that the pinned `superfly/flyctl-actions` commit in `.github/workflows/diagnostics-api.yml` matches the release tag in its comment.

**Desktop build note.** The desktop app reads `CLIPLITE_DIAG_URL` at compile time (`option_env!`). An empty or missing value means this build never uploads anything and consent is moot, so a build made without it is a normal ClipLite with the feature switched off. The endpoint is fixed per build and is not a secret (it is the public API address). There is no release workflow in this repo yet, so for now a local installer build sets it by hand:

```powershell
$env:CLIPLITE_DIAG_URL = "https://<app>.fly.dev"
$env:CLIPLITE_GIT_SHA  = (git rev-parse --short HEAD)    # shown in reports
cd apps\desktop
npm run bundle
```

When a release workflow is added, it should pass `CLIPLITE_DIAG_URL: ${{ secrets.CLIPLITE_DIAG_URL }}` and `CLIPLITE_GIT_SHA: ${{ github.sha }}` to the build step.

## 8. Your numeric GitHub id

The dashboard only admits GitHub accounts on an allowlist of numeric ids. If the list is empty, nobody can sign in.

```powershell
gh api user --jq .id
fly secrets set --stage -a <app> DASHBOARD_GITHUB_USER_IDS="<that number>"
```

Several people: comma-separated, `123,456`. The allowlist is read at startup, so a change applies after the machine restarts; `fly secrets set` (without `--stage`) restarts it for you.

## 9. Deploy and log in

From the repo root:

```powershell
fly deploy --config services/diagnostics-api/fly.toml --dockerfile services/diagnostics-api/Dockerfile --remote-only
```

(The context must be the repo root; see the `Dockerfile` header.) The first deploy builds the Rust server and the dashboard on Fly's builder and takes several minutes. Database migrations run when the server starts. This first deploy is also the first real Docker build of the image: if it fails with something like `docs/privacy.md: No such file`, the `.dockerignore` allowlist needs adjusting. After this, every merge to `main` that touches the service deploys automatically (when `FLY_API_TOKEN` is set).

Then open `https://<app>.fly.dev/login` and sign in with GitHub.

## Post-deploy checks

1. **Health:** `curl https://<app>.fly.dev/healthz` returns `ok` (HTTP 200). `fly status -a <app>` shows one machine, passing check.
2. **Login:** `https://<app>.fly.dev/login` shows the privacy notice and a GitHub button; signing in with your account reaches the (empty) Groups view. Sign in with a different GitHub account (a private window) and confirm it is rejected.
3. **A real report:** build the desktop app with `CLIPLITE_DIAG_URL` as above, accept the consent screen, then **Settings, Diagnostics, Send a report now**. It should appear on the dashboard within a minute. Download the bundle and check that it contains no Windows user name, machine name or audio device names.
4. **R2 enforces the signed content length** (open item from the API work). The API signs `content-length` into the upload URL so a client cannot upload a bigger file than it declared. The local stand-in rejects a mismatch; whether R2 does is not yet proven. The repo's S3 smoke test asserts exactly this (a body longer than the signed length must be refused). Run it against R2 with a *temporary* R2 token that has **Admin Read & Write** (it creates and deletes a throwaway bucket), then delete that token:

   ```powershell
   cd services\diagnostics-api
   $env:S3_TEST_ENDPOINT   = "<terraform output r2_endpoint>"
   $env:S3_TEST_ACCESS_KEY = "<temporary admin key id>"
   $env:S3_TEST_SECRET_KEY = "<temporary admin secret>"
   cargo test --test s3_smoke -- --nocapture
   ```

   If it fails at "a body longer than the signed length was accepted", R2 is not enforcing the length. In that case the API's own size checks on `complete` (HEAD of the object) are the backstop; tell the maintainer before relying on the 5 MB cap at upload time.
5. **Retention:** `terraform plan` shows no changes, and in the R2 bucket's **Settings, Object lifecycle rules** there is a rule deleting objects 90 days after upload.

## Costs and cleanup

- Fly: one `shared-cpu-1x` with 512 MB, always on (about $3 to $4 a month).
- R2: free up to 10 GB, no egress fees. Neon: free plan.
- To tear everything down: `fly apps destroy <app>`, then `terraform destroy` in `infra/terraform` (the bucket must be empty first).
