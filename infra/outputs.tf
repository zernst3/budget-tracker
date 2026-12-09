###############################################################################
# Outputs. The connection string is intentionally NOT output (it lives only in
# Key Vault). Non-secret references for the interactive first deploy.
###############################################################################

output "resource_group_name" {
  description = "Azure resource group holding all resources."
  value       = azurerm_resource_group.main.name
}

output "container_app_fqdn" {
  description = "Public FQDN of the Container App."
  value       = azurerm_container_app.main.ingress[0].fqdn
}

output "key_vault_uri" {
  description = "Key Vault URI the app reads secret references from."
  value       = azurerm_key_vault.main.vault_uri
}

output "managed_identity_client_id" {
  description = "Client ID of the user-assigned identity the app authenticates with."
  value       = azurerm_user_assigned_identity.app.client_id
}

output "custom_domain_verification_id" {
  description = "Value of the asuid TXT record (`terraform output -raw custom_domain_verification_id`)."
  value       = azurerm_container_app.main.custom_domain_verification_id
  sensitive   = true
}

output "dns_records" {
  description = "The two records to add at the DNS host (Squarespace) before setting custom_domain_dns_ready = true."
  value = {
    cname = {
      host  = split(".", var.custom_domain)[0]
      value = azurerm_container_app.main.ingress[0].fqdn
    }
    txt = {
      host  = "asuid.${split(".", var.custom_domain)[0]}"
      value = "terraform output -raw custom_domain_verification_id"
    }
  }
}

output "app_url" {
  description = "Where the app lives once the domain is bound."
  value       = "https://${var.custom_domain}"
}
