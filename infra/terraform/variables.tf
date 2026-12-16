variable "project_id" {
  type        = string
  description = "The dedicated GCP project for the diagnostics backend (it must already exist and be linked to billing)."
}

variable "billing_account" {
  type        = string
  description = "Billing account id (XXXXXX-XXXXXX-XXXXXX) that pays for the project; the budget is created on it."

  validation {
    condition     = can(regex("^[0-9A-F]{6}-[0-9A-F]{6}-[0-9A-F]{6}$", var.billing_account))
    error_message = "billing_account must look like 000000-000000-000000 (no \"billingAccounts/\" prefix)."
  }
}

variable "region" {
  type        = string
  description = "Region for Cloud Run, the bucket, Artifact Registry and the kill switch. us-east4 is close to Neon's aws-us-east-1."
  default     = "us-east4"
}

variable "github_repository_id" {
  type        = string
  description = "Immutable numeric id of the GitHub repository allowed to deploy (OIDC claim repository_id; ElvisOkereke/ClipLite). Ids survive renames and are never reused, unlike owner/name."
  default     = "1226809013"
}

variable "github_repository_owner_id" {
  type        = string
  description = "Immutable numeric id of the repository owner (OIDC claim repository_owner_id)."
  default     = "57872669"
}

variable "budget_usd" {
  type        = number
  description = "Monthly budget. When actual cost reaches it, the kill switch detaches billing from the project. Interpreted in the billing account's currency."
  default     = 5

  validation {
    condition     = var.budget_usd >= 1 && floor(var.budget_usd) == var.budget_usd
    error_message = "budget_usd must be a whole number, at least 1."
  }
}

variable "alert_email" {
  type        = string
  description = "Extra address for budget alert emails (50/90/100%). Empty: only the billing account's admins and users get them."
  default     = ""
}

variable "service_name" {
  type        = string
  description = "Cloud Run service name (the deploy workflow uses the same name)."
  default     = "cliplite-diagnostics"
}

variable "image" {
  type        = string
  description = "Container image for the first apply only. CI deploys the real image with `gcloud run deploy`, and Terraform ignores later image changes."
  default     = "us-docker.pkg.dev/cloudrun/container/hello"
}

variable "bucket_name" {
  type        = string
  description = "Bucket for report bundles. Empty: <project_id>-diag-bundles."
  default     = ""
}

variable "public_base_url" {
  type        = string
  description = "PUBLIC_BASE_URL of the service. Empty: the default run.app URL (https://<service>-<project number>.<region>.run.app)."
  default     = ""
}

variable "bundle_retention_days" {
  type        = number
  description = "Report bundles are deleted this many days after upload."
  default     = 90
}

variable "global_creates_per_hour" {
  type        = number
  description = "GLOBAL_CREATES_PER_HOUR: new reports accepted per hour across all clients. The server refuses to start unless it is at least 5 x PER_IP_CREATES_PER_HOUR (default 6)."
  default     = 30

  validation {
    condition     = var.global_creates_per_hour >= 30 && floor(var.global_creates_per_hour) == var.global_creates_per_hour
    error_message = "global_creates_per_hour must be a whole number, at least 30 (5 x the server's default PER_IP_CREATES_PER_HOUR of 6)."
  }
}

variable "killswitch_dry_run" {
  type        = bool
  description = "When true the kill switch only logs what it would do. Set false only after the dry-run test passes (infra/terraform/README.md, section The kill switch)."
  default     = true
}

variable "agent_loop_enabled" {
  type        = bool
  description = "Mount the five agent-loop secrets (FUELIX_API_KEY, GITHUB_APP_ID, GITHUB_APP_INSTALLATION_ID, GITHUB_APP_PRIVATE_KEY, AGENT_LEDGER_TOKEN) on Cloud Run. The secrets and their IAM are always created; set true only after every one of them has a version (README.md, Agent loop setup)."
  default     = false
}
