output "r2_bucket" {
  description = "R2 bucket name (the API's R2_BUCKET)."
  value       = cloudflare_r2_bucket.diagnostics.name
}

output "r2_endpoint" {
  description = "S3 API endpoint of the account (the API's R2_ENDPOINT)."
  value       = "https://${var.cloudflare_account_id}.r2.cloudflarestorage.com"
}

output "neon_host" {
  description = "Direct (unpooled) Neon host."
  value       = neon_project.diagnostics.database_host
}

# Direct host, not the pooler: sqlx migrations take session-level advisory locks,
# which PgBouncer's transaction pooling does not support.
output "database_url" {
  description = "The API's DATABASE_URL. Sensitive: read it with `terraform output -raw database_url`."
  value       = "postgres://${neon_role.api.name}:${urlencode(neon_role.api.password)}@${neon_project.diagnostics.database_host}/${neon_database.diagnostics.name}?sslmode=require"
  sensitive   = true
}
