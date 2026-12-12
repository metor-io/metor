provider "mci" {
  endpoint = var.endpoint
  token    = var.token
}

data "mci_server_info" "this" {}

# This repository's project, so its jobs, specs and webhook stay apart from metor-io/ci's.
resource "mci_project" "metor" {
  name        = var.project
  description = "CI for metor-io/metor"

  metadata_json = jsonencode({
    "git.repo" = "https://github.com/metor-io/metor"
  })
}

# Fetches the pushed commit and creates its .ci/main.toml, which runs .ci/pipeline.py.
resource "mci_job_spec" "github" {
  project     = mci_project.metor.name
  name        = "github"
  description = "Runs CI for pushes to metor-io/metor"
  program     = file("${path.module}/github.star")
}

# Verifies GitHub's HMAC-SHA256 signature, filters to branch pushes of metor-io/metor, and runs
# the `github` spec. Its secret is its own, apart from metor-io/ci's webhook.
resource "mci_webhook" "github" {
  project     = mci_project.metor.name
  name        = "github"
  spec_id     = mci_job_spec.github.id
  body_format = "json"

  verify = {
    github = {}
  }

  when = trimspace(file("${path.module}/webhook_when.star"))
  args = trimspace(file("${path.module}/webhook_args.star"))

  secret_wo         = var.github_webhook_secret
  secret_wo_version = var.github_webhook_secret_version
}
