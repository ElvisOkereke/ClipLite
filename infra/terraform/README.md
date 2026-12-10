# ClipLite diagnostics infrastructure

Terraform for the pieces the diagnostics API needs besides the app itself:

| Resource | Purpose |
|---|---|
| `cloudflare_r2_bucket.diagnostics` | Report bundles (`cliplite-diagnostics`) |
| `cloudflare_r2_bucket_lifecycle.diagnostics` | Deletes bundles after 90 days; aborts stale multipart uploads |
| `neon_project.diagnostics`, `neon_role.api`, `neon_database.diagnostics` | Postgres for report and group metadata |

The Fly app is not managed here (Fly's Terraform provider is deprecated); it lives in `services/diagnostics-api/fly.toml` and is deployed by GitHub Actions.

There is deliberately no CORS rule: the desktop app uploads with a native HTTP client (no `Origin`, no preflight) and dashboard downloads are plain links. See the comment in `main.tf`.

## Use

The full walkthrough, including creating the tokens, is [docs/diagnostics-setup.md](../../docs/diagnostics-setup.md).

```powershell
$env:TF_VAR_cloudflare_api_token  = "<R2 edit token>"
$env:TF_VAR_neon_api_key          = "<Neon API key>"
$env:TF_VAR_cloudflare_account_id = "<account id>"
terraform init
terraform plan
terraform apply
terraform output -raw database_url      # the API's DATABASE_URL (sensitive)
terraform output r2_endpoint
```

## State

State is local and git-ignored (`*.tfstate*`); it contains the Neon role password. Keep `terraform.tfstate` somewhere backed up and private, or add a remote backend before sharing the project with anyone. Never commit `*.tfvars`.

## Validation

CI runs `terraform fmt -check` and `terraform validate` (`.github/workflows/terraform.yml`, `init -backend=false`, so no credentials). Commit the `.terraform.lock.hcl` that your first `terraform init` creates.
