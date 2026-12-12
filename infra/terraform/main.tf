# ClipLite diagnostics backend on Google Cloud. One dedicated project; the
# budget kill switch (budget.tf) detaches billing from it when the budget is hit.
#
# Secrets: Terraform creates the Secret Manager secrets EMPTY and never reads or
# writes their values, so nothing secret lands in state. The values, the GCS
# HMAC key and the Cloud Scheduler reaper job (its header carries REAPER_TOKEN)
# are created out-of-band with gcloud; see README.md.

data "google_project" "this" {
  project_id = var.project_id
}

locals {
  bucket_name = var.bucket_name != "" ? var.bucket_name : "${var.project_id}-diag-bundles"

  # Cloud Run's deterministic default URL.
  public_base_url = var.public_base_url != "" ? var.public_base_url : "https://${var.service_name}-${data.google_project.this.number}.${var.region}.run.app"

  services = toset([
    "artifactregistry.googleapis.com",
    "billingbudgets.googleapis.com",
    "cloudbilling.googleapis.com",
    "cloudbuild.googleapis.com",
    "cloudfunctions.googleapis.com",
    "cloudresourcemanager.googleapis.com",
    "cloudscheduler.googleapis.com",
    "eventarc.googleapis.com",
    "iam.googleapis.com",
    "iamcredentials.googleapis.com",
    "logging.googleapis.com",
    "monitoring.googleapis.com",
    "pubsub.googleapis.com",
    "run.googleapis.com",
    "secretmanager.googleapis.com",
    "storage.googleapis.com",
    "sts.googleapis.com",
  ])
}

resource "google_project_service" "enabled" {
  for_each = local.services

  project = var.project_id
  service = each.value

  # Destroying this configuration must not switch APIs off underneath anything else.
  disable_on_destroy = false
}

# ---------------------------------------------------------------------------
# Artifact Registry: the service image
# ---------------------------------------------------------------------------

resource "google_artifact_registry_repository" "cliplite" {
  project       = var.project_id
  location      = var.region
  repository_id = "cliplite"
  format        = "DOCKER"
  description   = "ClipLite diagnostics API images (pushed by GitHub Actions)."

  # Stay inside the free 0.5 GB: keep only the newest few images.
  cleanup_policy_dry_run = false
  cleanup_policies {
    id     = "keep-recent"
    action = "KEEP"
    most_recent_versions {
      keep_count = 5
    }
  }
  cleanup_policies {
    id     = "delete-old"
    action = "DELETE"
    condition {
      tag_state  = "ANY"
      older_than = "604800s" # 7 days; the KEEP rule wins for the newest 5
    }
  }

  depends_on = [google_project_service.enabled]
}

# ---------------------------------------------------------------------------
# Cloud Storage: report bundles (S3-compatible XML API with an HMAC key)
# ---------------------------------------------------------------------------

resource "google_storage_bucket" "bundles" {
  project  = var.project_id
  name     = local.bucket_name
  location = upper(var.region)

  uniform_bucket_level_access = true
  public_access_prevention    = "enforced"
  force_destroy               = false

  # A deleted bundle is gone at once: no billed soft-delete copies.
  soft_delete_policy {
    retention_duration_seconds = 0
  }

  # Retention: bundles (and abandoned uploads/) expire 90 days after upload.
  lifecycle_rule {
    condition {
      age = var.bundle_retention_days
    }
    action {
      type = "Delete"
    }
  }

  lifecycle_rule {
    condition {
      age = 1
    }
    action {
      type = "AbortIncompleteMultipartUpload"
    }
  }

  # No CORS on purpose: uploads are presigned PUTs from the desktop app's native
  # HTTP client (no Origin, no preflight) and downloads are plain navigations.

  depends_on = [google_project_service.enabled]
}

# The identity behind the HMAC key the API signs S3 requests with. Its only role
# anywhere is objectAdmin on this one bucket.
resource "google_service_account" "storage" {
  project      = var.project_id
  account_id   = "diag-storage"
  display_name = "ClipLite diagnostics: bucket access (HMAC key owner)"

  depends_on = [google_project_service.enabled]
}

resource "google_storage_bucket_iam_member" "storage_object_admin" {
  bucket = google_storage_bucket.bundles.name
  role   = "roles/storage.objectAdmin"
  member = google_service_account.storage.member
}

# The HMAC key itself is NOT a Terraform resource: google_storage_hmac_key would
# keep the secret in state. It is created with `gcloud storage hmac create` and
# piped straight into the S3_ACCESS_KEY_ID and S3_SECRET_ACCESS_KEY secrets.

# ---------------------------------------------------------------------------
# Secret Manager: created empty; values are added with gcloud from a pipe
# ---------------------------------------------------------------------------

locals {
  # Secret id = the env var name the service reads.
  secret_ids = toset([
    "DATABASE_URL",
    "SESSION_KEY",
    "GITHUB_CLIENT_ID",
    "GITHUB_CLIENT_SECRET",
    "S3_ACCESS_KEY_ID",
    "S3_SECRET_ACCESS_KEY",
    "REAPER_TOKEN",
    "DASHBOARD_GITHUB_USER_IDS",
  ])

  # Agent loop: the model gateway key, the GitHub App that opens issues, and the
  # token the workflow's preflight and publish jobs use for the ledger. Always
  # created (with their IAM), but mounted on Cloud Run only when
  # var.agent_loop_enabled is true (run.tf): a revision cannot start while a
  # mounted secret has no version.
  agent_secret_ids = toset([
    "FUELIX_API_KEY",
    "GITHUB_APP_ID",
    "GITHUB_APP_INSTALLATION_ID",
    "GITHUB_APP_PRIVATE_KEY",
    "AGENT_LEDGER_TOKEN",
  ])

  all_secret_ids = setunion(local.secret_ids, local.agent_secret_ids)
}

resource "google_secret_manager_secret" "app" {
  for_each = local.all_secret_ids

  project   = var.project_id
  secret_id = each.value

  replication {
    auto {}
  }

  depends_on = [google_project_service.enabled]
}
