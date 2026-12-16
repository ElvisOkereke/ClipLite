# ---------------------------------------------------------------------------
# Cloud Run: the diagnostics API
# ---------------------------------------------------------------------------

# Runtime identity: reads its own secrets and nothing else. Storage goes through
# the diag-storage HMAC key, so this account has no bucket role.
resource "google_service_account" "run" {
  project      = var.project_id
  account_id   = "diag-run"
  display_name = "ClipLite diagnostics: Cloud Run runtime"

  depends_on = [google_project_service.enabled]
}

resource "google_secret_manager_secret_iam_member" "run_access" {
  for_each = google_secret_manager_secret.app

  project   = var.project_id
  secret_id = each.value.secret_id
  role      = "roles/secretmanager.secretAccessor"
  member    = google_service_account.run.member
}

resource "google_cloud_run_v2_service" "api" {
  project  = var.project_id
  name     = var.service_name
  location = var.region
  ingress  = "INGRESS_TRAFFIC_ALL"

  template {
    service_account = google_service_account.run.email
    # 900 s: the model proxy streams a response through this service, and a long
    # generation outlives the old 120 s limit.
    timeout                          = "900s"
    max_instance_request_concurrency = 40

    # Max 1 is a hard ceiling on compute and keeps the in-memory rate limiter
    # correct; min 0 scales to zero between reports. Keep it at 1: startup
    # recovery of agent run reservations assumes a single instance. Max 1 is per
    # revision, so it does NOT stop a rollout overlapping the old revision: the
    # new instance's recovery then charges in-flight reservations (spend is
    # over-counted, never under). Don't deploy while an agent run is in flight
    # (docs/agent-loop.md, Known limits).
    scaling {
      min_instance_count = 0
      max_instance_count = 1
    }

    containers {
      # Placeholder for the first apply; CI deploys the real image (ignored below).
      image = var.image

      resources {
        limits = {
          cpu    = "1"
          memory = "512Mi"
        }
        # Request-based billing: CPU is allocated only while a request is in flight.
        cpu_idle          = true
        startup_cpu_boost = true
      }

      # PORT is set by Cloud Run (8080); the server and the Dockerfile honour it.

      env {
        name  = "S3_ENDPOINT"
        value = "https://storage.googleapis.com"
      }
      env {
        name  = "S3_BUCKET"
        value = google_storage_bucket.bundles.name
      }
      env {
        name  = "PUBLIC_BASE_URL"
        value = local.public_base_url
      }
      env {
        # Also inferred from K_SERVICE; explicit so it cannot silently change.
        name  = "CLIENT_IP_SOURCE"
        value = "cloud_run"
      }
      env {
        name  = "GLOBAL_CREATES_PER_HOUR"
        value = tostring(var.global_creates_per_hour)
      }
      env {
        # Instances sleep, so Cloud Scheduler drives the reaper (POST /internal/reap).
        name  = "REAPER_MODE"
        value = "external"
      }
      # Agent loop settings (read by services/diagnostics-api/src/config.rs).
      # An issue opens only when a problem is seen on at least this many
      # installs AND in at least this many reports (both must hold).
      env {
        name  = "TRIAGE_MIN_INSTALLS"
        value = "2"
      }
      env {
        name  = "TRIAGE_MIN_REPORTS"
        value = "3"
      }
      env {
        name  = "AGENT_MIN_CONSENT_VERSION"
        value = "2"
      }
      env {
        name  = "AGENT_MONTHLY_CAP_USD"
        value = "50"
      }
      env {
        name  = "GITHUB_REPO"
        value = "ElvisOkereke/ClipLite"
      }
      env {
        name  = "GITHUB_REPOSITORY_ID"
        value = "1226809013"
      }
      env {
        name  = "FUELIX_BASE_URL"
        value = "https://api.fuelix.ai"
      }
      # OIDC_AUDIENCE is left unset: it defaults to PUBLIC_BASE_URL, which is
      # the audience the workflow requests.
      env {
        name  = "RUST_LOG"
        value = "info"
      }

      # Secrets by `latest` version. A revision cannot start until every one of
      # them has a version: add them (README.md) before the first real deploy.
      dynamic "env" {
        for_each = { for k, v in google_secret_manager_secret.app : k => v if contains(local.secret_ids, k) }
        content {
          name = env.key
          value_source {
            secret_key_ref {
              secret  = env.value.secret_id
              version = "latest"
            }
          }
        }
      }

      # Agent-loop secrets, mounted only with agent_loop_enabled = true (README.md,
      # "Agent loop setup"). Unset, the server starts with every agent feature off.
      dynamic "env" {
        for_each = { for k, v in google_secret_manager_secret.app : k => v if var.agent_loop_enabled && contains(local.agent_secret_ids, k) }
        content {
          name = env.key
          value_source {
            secret_key_ref {
              secret  = env.value.secret_id
              version = "latest"
            }
          }
        }
      }

      startup_probe {
        http_get {
          path = "/health"
        }
        initial_delay_seconds = 0
        period_seconds        = 3
        timeout_seconds       = 2
        failure_threshold     = 20
      }
    }
  }

  lifecycle {
    # `gcloud run deploy` in CI owns the image and stamps the client fields.
    ignore_changes = [
      template[0].containers[0].image,
      client,
      client_version,
    ]
  }

  depends_on = [
    google_project_service.enabled,
    google_secret_manager_secret_iam_member.run_access,
  ]
}

# The API is public (desktop clients, dashboard sign-in); the app authenticates
# its own callers.
resource "google_cloud_run_v2_service_iam_member" "public" {
  project  = var.project_id
  location = google_cloud_run_v2_service.api.location
  name     = google_cloud_run_v2_service.api.name
  role     = "roles/run.invoker"
  member   = "allUsers"
}

# ---------------------------------------------------------------------------
# Cloud Scheduler: hourly POST /internal/reap and /internal/triage (created with
# gcloud, not here)
# ---------------------------------------------------------------------------
#
# The endpoint authenticates with `Authorization: Bearer <REAPER_TOKEN>`.
# OIDC does not fit: the service is public (allUsers invoker), so Cloud Run
# would not check an OIDC token, and the app only knows the shared token.
# A google_cloud_scheduler_job would carry the token in its headers, which puts
# it in state (a refresh reads the headers back even with ignore_changes). So
# the job is created once with gcloud from Secret Manager (README.md), and
# Terraform only enables the Cloud Scheduler API. diag-triage (POST
# /internal/triage) is created the same way and uses the same token.

# Cloud Run writes a request log per request (client IP, user agent, full URL
# with the install id) to Cloud Logging. docs/privacy.md says the server keeps
# no IPs, so those entries are dropped before storage. Application stdout logs
# (no IPs) are not matched and stay.
resource "google_logging_project_exclusion" "run_request_logs" {
  project     = var.project_id
  name        = "drop-cloud-run-request-logs"
  description = "Do not store Cloud Run request logs (they carry client IPs and install ids)."
  filter      = "resource.type=\"cloud_run_revision\" AND resource.labels.service_name=\"${var.service_name}\" AND log_name=\"projects/${var.project_id}/logs/run.googleapis.com%2Frequests\""

  depends_on = [google_project_service.enabled]
}
