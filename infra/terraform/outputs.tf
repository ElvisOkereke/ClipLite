output "project_number" {
  description = "Project number (part of the default run.app URL)."
  value       = data.google_project.this.number
}

output "service_url" {
  description = "PUBLIC_BASE_URL the service was configured with. Register <this>/auth/callback in the GitHub OAuth app."
  value       = local.public_base_url
}

output "bucket" {
  description = "Report bundle bucket (the service's S3_BUCKET)."
  value       = google_storage_bucket.bundles.name
}

output "storage_service_account" {
  description = "Create the HMAC key for this account (README.md)."
  value       = google_service_account.storage.email
}

output "run_service_account" {
  description = "Cloud Run runtime identity."
  value       = google_service_account.run.email
}

output "artifact_repository" {
  description = "Docker repository the deploy job pushes to."
  value       = "${var.region}-docker.pkg.dev/${var.project_id}/${google_artifact_registry_repository.cliplite.repository_id}"
}

output "github_variables" {
  description = "Repository variables (not secrets) for the deploy job: Settings > Secrets and variables > Actions > Variables."
  value = {
    GCP_PROJECT      = var.project_id
    GCP_REGION       = var.region
    GCP_WIF_PROVIDER = google_iam_workload_identity_pool_provider.github.name
    GCP_DEPLOYER_SA  = google_service_account.deployer.email
  }
}

output "killswitch_function" {
  description = "Kill-switch function name (logs: gcloud functions logs read <name> --region <region>)."
  value       = google_cloudfunctions2_function.killswitch.name
}

output "budget_topic" {
  description = "Pub/Sub topic the budget publishes to (publish a test message here for the dry-run check)."
  value       = google_pubsub_topic.budget.id
}
