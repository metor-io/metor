output "webhook_path" {
  value       = mci_webhook.github.hook_path
  description = "Relative delivery path for the GitHub webhook."
}

output "webhook_url" {
  value = (
    data.mci_server_info.this.public_url != null
    ? "${trimsuffix(data.mci_server_info.this.public_url, "/")}${mci_webhook.github.hook_path}"
    : null
  )
  description = "Full GitHub webhook Payload URL (when the server has `public_url` configured)."
}
