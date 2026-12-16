variable "endpoint" {
  type        = string
  default     = null
  description = "metor-ci API base URL (e.g. http://127.0.0.1 or https://ci.metor.io). Defaults to METOR_CI_API_URL."
}

variable "token" {
  type        = string
  default     = null
  sensitive   = true
  description = "Admin Biscuit token (creating a project needs admin). Defaults to METOR_CI_TOKEN."
}

variable "project" {
  type        = string
  default     = "metor"
  description = "metor-ci project for this repository's spec, webhook and jobs."
}

variable "github_webhook_secret" {
  type        = string
  default     = null
  ephemeral   = true
  description = "Shared secret configured in metor-io/metor's GitHub webhook settings. Write-only; never written to Terraform state."
}

variable "github_webhook_secret_version" {
  type        = number
  default     = null
  description = "Set to 1 (and increment to rotate) when providing `github_webhook_secret`. Leave both unset to keep the secret the server holds; unsetting the version after setting it clears the secret."
}
