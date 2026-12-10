# ---------------------------------------------------------------------------
# Keyless deploys: GitHub Actions OIDC -> Workload Identity Federation
# ---------------------------------------------------------------------------
#
# No service-account keys exist. The deploy job in .github/workflows/
# diagnostics-api.yml exchanges its GitHub OIDC token for a short-lived token
# that impersonates diag-deployer.

resource "google_iam_workload_identity_pool" "github" {
  project                   = var.project_id
  workload_identity_pool_id = "github"
  display_name              = "GitHub Actions"
  description               = "OIDC tokens from GitHub Actions (deploys of the diagnostics API)."

  depends_on = [google_project_service.enabled]
}

resource "google_iam_workload_identity_pool_provider" "github" {
  project                            = var.project_id
  workload_identity_pool_id          = google_iam_workload_identity_pool.github.workload_identity_pool_id
  workload_identity_pool_provider_id = "github-actions"
  display_name                       = "GitHub Actions OIDC"

  oidc {
    issuer_uri = "https://token.actions.githubusercontent.com"
  }

  attribute_mapping = {
    "google.subject"                = "assertion.sub"
    "attribute.repository"          = "assertion.repository"
    "attribute.repository_id"       = "assertion.repository_id"
    "attribute.repository_owner_id" = "assertion.repository_owner_id"
    "attribute.environment"         = "assertion.environment"
    "attribute.ref"                 = "assertion.ref"
  }

  # Only jobs of this repository (pinned by its immutable repository and owner
  # ids, not the renameable owner/name) that run on refs/heads/main in the
  # protected `production` environment (owner approval required) can exchange a
  # token. Forks, pull requests, other branches and jobs without that
  # environment are rejected here.
  attribute_condition = join(" && ", [
    "assertion.repository_id=='${var.github_repository_id}'",
    "assertion.repository_owner_id=='${var.github_repository_owner_id}'",
    "assertion.environment=='production'",
    "assertion.ref=='refs/heads/main'",
  ])
}

# Deploy identity: push images to one repository, deploy one service, and run it
# as diag-run. Nothing else.
resource "google_service_account" "deployer" {
  project      = var.project_id
  account_id   = "diag-deployer"
  display_name = "ClipLite diagnostics: GitHub Actions deployer"

  depends_on = [google_project_service.enabled]
}

resource "google_service_account_iam_member" "deployer_wif" {
  service_account_id = google_service_account.deployer.name
  role               = "roles/iam.workloadIdentityUser"
  member             = "principalSet://iam.googleapis.com/${google_iam_workload_identity_pool.github.name}/attribute.repository_id/${var.github_repository_id}"
}

resource "google_artifact_registry_repository_iam_member" "deployer_push" {
  project    = var.project_id
  location   = google_artifact_registry_repository.cliplite.location
  repository = google_artifact_registry_repository.cliplite.name
  role       = "roles/artifactregistry.writer"
  member     = google_service_account.deployer.member
}

resource "google_cloud_run_v2_service_iam_member" "deployer_deploy" {
  project  = var.project_id
  location = google_cloud_run_v2_service.api.location
  name     = google_cloud_run_v2_service.api.name
  role     = "roles/run.developer"
  member   = google_service_account.deployer.member
}

# Deploying a revision that runs as diag-run requires actAs on diag-run.
resource "google_service_account_iam_member" "deployer_act_as_run" {
  service_account_id = google_service_account.run.name
  role               = "roles/iam.serviceAccountUser"
  member             = google_service_account.deployer.member
}
