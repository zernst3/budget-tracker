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

output "neon_organization_id" {
  description = "Azure resource ID of the Neon.Postgres organization (use with `az neon postgres project` to retrieve the connection URI)."
  value       = azapi_resource.neon.id
}

output "neon_organization_name" {
  description = "Neon organization name — the --organization-name arg for `az neon postgres project get-connection-uri`."
  value       = azapi_resource.neon.name
}
