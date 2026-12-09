variable "cloudflare_api_token" {
  type        = string
  description = "Cloudflare API token that may edit R2 on the account (permission: Workers R2 Storage, Edit)."
  sensitive   = true
}

variable "cloudflare_account_id" {
  type        = string
  description = "Cloudflare account id (dashboard sidebar, or the R2 overview page)."
}

variable "neon_api_key" {
  type        = string
  description = "Neon API key (Account settings, API keys)."
  sensitive   = true
}

variable "r2_bucket_name" {
  type        = string
  description = "Name of the R2 bucket that holds report bundles."
  default     = "cliplite-diagnostics"
}

variable "r2_location" {
  type        = string
  description = "R2 location hint (honored only when the bucket is first created). enam is closest to the Fly iad region."
  default     = "enam"
}

variable "bundle_retention_days" {
  type        = number
  description = "Report bundles are deleted this many days after upload."
  default     = 90
}

variable "neon_region_id" {
  type        = string
  description = "Neon region. aws-us-east-2 is close to the Fly iad region."
  default     = "aws-us-east-2"
}

variable "neon_pg_version" {
  type        = number
  description = "Postgres major version for the Neon project."
  default     = 16
}

variable "neon_role_name" {
  type        = string
  description = "Role the API connects as (it owns the database and runs the migrations)."
  default     = "cliplite_api"
}

variable "neon_database_name" {
  type        = string
  description = "Database the API uses."
  default     = "cliplite_diagnostics"
}
