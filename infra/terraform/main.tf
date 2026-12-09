# ---------------------------------------------------------------------------
# Cloudflare R2: report bundles
# ---------------------------------------------------------------------------

resource "cloudflare_r2_bucket" "diagnostics" {
  account_id = var.cloudflare_account_id
  name       = var.r2_bucket_name
  location   = var.r2_location
}

# Retention: bundles are deleted 90 days after upload (spec goal 12); orphaned
# multipart uploads are cleaned up after a day. Metadata lives in Postgres and
# is pruned by the API's reaper.
resource "cloudflare_r2_bucket_lifecycle" "diagnostics" {
  account_id  = var.cloudflare_account_id
  bucket_name = cloudflare_r2_bucket.diagnostics.name

  rules = [
    {
      id      = "expire-bundles"
      enabled = true

      # Empty prefix = the whole bucket, so abandoned uploads/ objects expire too,
      # not just finished reports/.
      conditions = {
        prefix = ""
      }

      delete_objects_transition = {
        condition = {
          type    = "Age"
          max_age = var.bundle_retention_days * 24 * 60 * 60
        }
      }

      abort_multipart_uploads_transition = {
        condition = {
          type    = "Age"
          max_age = 24 * 60 * 60
        }
      }
    }
  ]
}

# No CORS configuration on purpose. Uploads are presigned PUTs sent by the desktop
# app's native HTTP client, which sends no Origin header and does no preflight.
# Dashboard downloads are plain navigations to a presigned GET, not fetch() calls.
# Browsers never make a cross-origin request to the bucket, so CORS would only
# widen the surface. Add a cloudflare_r2_bucket_cors resource if that changes.

# ---------------------------------------------------------------------------
# Neon: Postgres for report and group metadata
# ---------------------------------------------------------------------------

resource "neon_project" "diagnostics" {
  name       = "cliplite-diagnostics"
  region_id  = var.neon_region_id
  pg_version = var.neon_pg_version
}

resource "neon_role" "api" {
  project_id = neon_project.diagnostics.id
  branch_id  = neon_project.diagnostics.default_branch_id
  name       = var.neon_role_name
}

resource "neon_database" "diagnostics" {
  project_id = neon_project.diagnostics.id
  branch_id  = neon_project.diagnostics.default_branch_id
  name       = var.neon_database_name
  owner_name = neon_role.api.name
}
