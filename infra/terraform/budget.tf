# ---------------------------------------------------------------------------
# Cost guardrail: $5 budget with alerts, and a kill switch at 100%
# ---------------------------------------------------------------------------
#
# The budget emails at 50%, 90% and 100% of actual spend and publishes every
# status update to a Pub/Sub topic. The kill-switch function (infra/killswitch)
# reads each update and, once actual cost >= budget, detaches the billing
# account from THIS project only. Everything in the project then stops until
# billing is re-linked by hand. It starts in DRY_RUN mode (var.killswitch_dry_run).

resource "google_pubsub_topic" "budget" {
  project = var.project_id
  name    = "budget-alerts"

  depends_on = [google_project_service.enabled]
}

# Cloud Billing publishes budget notifications as this Google-managed account.
resource "google_pubsub_topic_iam_member" "budget_publisher" {
  project = var.project_id
  topic   = google_pubsub_topic.budget.name
  role    = "roles/pubsub.publisher"
  member  = "serviceAccount:billing-budget-alert@system.gserviceaccount.com"
}

resource "google_monitoring_notification_channel" "budget_email" {
  count = var.alert_email != "" ? 1 : 0

  project      = var.project_id
  display_name = "ClipLite diagnostics budget"
  type         = "email"
  labels = {
    email_address = var.alert_email
  }

  depends_on = [google_project_service.enabled]
}

resource "google_billing_budget" "monthly" {
  billing_account = var.billing_account
  display_name    = "cliplite-diagnostics monthly"

  budget_filter {
    projects        = ["projects/${data.google_project.this.number}"]
    calendar_period = "MONTH"
  }

  # No currency_code: the amount is in the billing account's own currency.
  amount {
    specified_amount {
      units = tostring(var.budget_usd)
    }
  }

  threshold_rules {
    threshold_percent = 0.5
    spend_basis       = "CURRENT_SPEND"
  }
  threshold_rules {
    threshold_percent = 0.9
    spend_basis       = "CURRENT_SPEND"
  }
  threshold_rules {
    threshold_percent = 1.0
    spend_basis       = "CURRENT_SPEND"
  }

  all_updates_rule {
    pubsub_topic                     = google_pubsub_topic.budget.id
    schema_version                   = "1.0"
    monitoring_notification_channels = google_monitoring_notification_channel.budget_email[*].id
    # Billing account admins and users keep getting the emails too.
    disable_default_iam_recipients = false
  }

  depends_on = [
    google_project_service.enabled,
    google_pubsub_topic_iam_member.budget_publisher,
  ]
}

# ---------------------------------------------------------------------------
# Kill-switch function (Cloud Functions 2nd gen, Python 3.12)
# ---------------------------------------------------------------------------

# Runtime identity. Project Billing Manager on this project lets it remove this
# project's billing link, and nothing on any other project or on the billing
# account. Browser (read-only project metadata: resourcemanager.projects.get)
# lets it read the billing state first; getBillingInfo needs projects.get.
resource "google_service_account" "killswitch" {
  project      = var.project_id
  account_id   = "budget-killswitch"
  display_name = "ClipLite diagnostics: budget kill switch"

  depends_on = [google_project_service.enabled]
}

resource "google_project_iam_member" "killswitch_billing" {
  project = var.project_id
  role    = "roles/billing.projectManager"
  member  = google_service_account.killswitch.member
}

resource "google_project_iam_member" "killswitch_browser" {
  project = var.project_id
  role    = "roles/browser"
  member  = google_service_account.killswitch.member
}

# Identity Eventarc uses to push Pub/Sub messages to the function.
resource "google_service_account" "killswitch_trigger" {
  project      = var.project_id
  account_id   = "budget-killswitch-trigger"
  display_name = "ClipLite diagnostics: kill-switch trigger (invoker only)"

  depends_on = [google_project_service.enabled]
}

resource "google_cloud_run_v2_service_iam_member" "killswitch_invoker" {
  project  = var.project_id
  location = google_cloudfunctions2_function.killswitch.location
  # A 2nd gen function's Cloud Run service has the function's name.
  name   = google_cloudfunctions2_function.killswitch.name
  role   = "roles/run.invoker"
  member = google_service_account.killswitch_trigger.member
}

# Build identity (instead of the default compute account): write build logs,
# read the source zip, push the function image to its own repository.
resource "google_service_account" "killswitch_build" {
  project      = var.project_id
  account_id   = "budget-killswitch-build"
  display_name = "ClipLite diagnostics: kill-switch build"

  depends_on = [google_project_service.enabled]
}

resource "google_project_iam_member" "killswitch_build_logs" {
  project = var.project_id
  role    = "roles/logging.logWriter"
  member  = google_service_account.killswitch_build.member
}

resource "google_artifact_registry_repository" "killswitch" {
  project       = var.project_id
  location      = var.region
  repository_id = "killswitch-build"
  format        = "DOCKER"
  description   = "Build output of the budget kill-switch function."

  cleanup_policy_dry_run = false
  cleanup_policies {
    id     = "keep-recent"
    action = "KEEP"
    most_recent_versions {
      keep_count = 2
    }
  }
  cleanup_policies {
    id     = "delete-old"
    action = "DELETE"
    condition {
      tag_state  = "ANY"
      older_than = "604800s"
    }
  }

  depends_on = [google_project_service.enabled]
}

resource "google_artifact_registry_repository_iam_member" "killswitch_build_push" {
  project    = var.project_id
  location   = google_artifact_registry_repository.killswitch.location
  repository = google_artifact_registry_repository.killswitch.name
  role       = "roles/artifactregistry.writer"
  member     = google_service_account.killswitch_build.member
}

# Function source: a small private bucket holding the zipped infra/killswitch.
resource "google_storage_bucket" "killswitch_source" {
  project  = var.project_id
  name     = "${var.project_id}-killswitch-src"
  location = upper(var.region)

  uniform_bucket_level_access = true
  public_access_prevention    = "enforced"
  force_destroy               = true

  soft_delete_policy {
    retention_duration_seconds = 0
  }

  depends_on = [google_project_service.enabled]
}

resource "google_storage_bucket_iam_member" "killswitch_build_read" {
  bucket = google_storage_bucket.killswitch_source.name
  role   = "roles/storage.objectViewer"
  member = google_service_account.killswitch_build.member
}

data "archive_file" "killswitch" {
  type        = "zip"
  source_dir  = "${path.module}/../killswitch"
  output_path = "${path.module}/.build/killswitch.zip"
  excludes = [
    "test_main.py",
    "requirements-dev.txt",
    "__pycache__/**",
    ".pytest_cache/**",
    ".venv/**",
    ".gitignore",
  ]
}

resource "google_storage_bucket_object" "killswitch" {
  # Content-addressed name, so a code change redeploys the function.
  name   = "killswitch-${data.archive_file.killswitch.output_md5}.zip"
  bucket = google_storage_bucket.killswitch_source.name
  source = data.archive_file.killswitch.output_path
}

resource "google_cloudfunctions2_function" "killswitch" {
  project     = var.project_id
  name        = "budget-killswitch"
  location    = var.region
  description = "Detaches billing from ${var.project_id} when actual cost reaches the budget."

  build_config {
    runtime           = "python312"
    entry_point       = "on_budget_alert"
    service_account   = google_service_account.killswitch_build.id
    docker_repository = google_artifact_registry_repository.killswitch.id

    source {
      storage_source {
        bucket = google_storage_bucket.killswitch_source.name
        object = google_storage_bucket_object.killswitch.name
      }
    }
  }

  service_config {
    min_instance_count             = 0
    max_instance_count             = 1
    available_memory               = "256M"
    timeout_seconds                = 60
    ingress_settings               = "ALLOW_INTERNAL_ONLY"
    all_traffic_on_latest_revision = true
    service_account_email          = google_service_account.killswitch.email

    environment_variables = {
      # The only project the function will ever touch; never read from the message.
      TARGET_PROJECT_ID = var.project_id
      DRY_RUN           = var.killswitch_dry_run ? "true" : "false"
    }
  }

  event_trigger {
    trigger_region        = var.region
    event_type            = "google.cloud.pubsub.topic.v1.messagePublished"
    pubsub_topic          = google_pubsub_topic.budget.id
    service_account_email = google_service_account.killswitch_trigger.email
    # API failures are redelivered; the handler is idempotent and acks garbage.
    retry_policy = "RETRY_POLICY_RETRY"
  }

  depends_on = [
    google_project_service.enabled,
    google_project_iam_member.killswitch_build_logs,
    google_artifact_registry_repository_iam_member.killswitch_build_push,
    google_storage_bucket_iam_member.killswitch_build_read,
    google_project_iam_member.killswitch_billing,
    google_project_iam_member.killswitch_browser,
  ]
}
