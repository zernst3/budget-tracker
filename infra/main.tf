###############################################################################
# Core infrastructure for the budget tracker (SPEC.md §8), Agora infra pattern
# shrunk to a single-user app:
#
#   Neon Serverless Postgres, provisioned as an Azure Native ISV resource
#   (Neon.Postgres/organizations -> project -> branch -> role -> database),
#   scale-to-zero, ~$0 single-user, billed on the Azure invoice.
#       |
#       v  connection URI retrieved post-provision (Neon does not expose the
#          role password as a Terraform attribute — see docs/AZURE_DEPLOYMENT_DB.md)
#          and supplied as var.database_url
#   Azure Key Vault secret  (database-url)
#       |
#       v  secret reference (Key Vault -> Container App secret)
#   Azure Container App  (scale-to-zero monolith, image from GHCR)
#
#   + Log Analytics (free tier) -> Container Apps environment
#   + User-assigned managed identity with Key Vault access (Get/List secrets)
#
# No secret values are committed; everything secret comes from variables.tf.
###############################################################################

locals {
  name_prefix = "${var.project}-${var.environment}"

  # Tags applied to every Azure resource for cost attribution / cleanup.
  tags = {
    project     = var.project
    environment = var.environment
    managed_by  = "terraform"
  }
}

# ---- Resource group ---------------------------------------------------------

resource "azurerm_resource_group" "main" {
  name     = "${local.name_prefix}-rg"
  location = var.location
  tags     = local.tags
}

# ---- Log Analytics (free-tier-friendly) -------------------------------------
# PerGB2018 SKU; keep ingestion non-verbose to stay under 5 GB/mo (SPEC.md §8).

resource "azurerm_log_analytics_workspace" "main" {
  name                = "${local.name_prefix}-law"
  resource_group_name = azurerm_resource_group.main.name
  location            = azurerm_resource_group.main.location
  sku                 = "PerGB2018"
  retention_in_days   = var.log_retention_days
  tags                = local.tags
}

# ---- User-assigned managed identity -----------------------------------------
# The Container App authenticates to Key Vault with this identity to resolve
# the secret references (no secrets in app config / image).

resource "azurerm_user_assigned_identity" "app" {
  name                = "${local.name_prefix}-id"
  resource_group_name = azurerm_resource_group.main.name
  location            = azurerm_resource_group.main.location
  tags                = local.tags
}

# ---- Key Vault --------------------------------------------------------------
# Holds the Neon connection string + Plaid + auth secrets. The Plaid ACCESS
# TOKEN is written at runtime by the app, never by Terraform
# (BUDGET-PLAID-TOKEN-VAULT-1). RBAC-authorization model.

data "azurerm_client_config" "current" {}

resource "azurerm_key_vault" "main" {
  name                       = substr(replace("${local.name_prefix}-kv", "-", ""), 0, 24)
  resource_group_name        = azurerm_resource_group.main.name
  location                   = azurerm_resource_group.main.location
  tenant_id                  = data.azurerm_client_config.current.tenant_id
  sku_name                   = "standard"
  rbac_authorization_enabled = true
  purge_protection_enabled   = true
  soft_delete_retention_days = 90
  tags                       = local.tags
}

# The deploying principal needs to write secrets during apply.
resource "azurerm_role_assignment" "deployer_kv_admin" {
  scope                = azurerm_key_vault.main.id
  role_definition_name = "Key Vault Secrets Officer"
  principal_id         = data.azurerm_client_config.current.object_id
}

# The Container App's managed identity needs to read secrets at runtime.
resource "azurerm_role_assignment" "app_kv_reader" {
  scope                = azurerm_key_vault.main.id
  role_definition_name = "Key Vault Secrets User"
  principal_id         = azurerm_user_assigned_identity.app.principal_id
}

# ---- Neon Serverless Postgres (Azure Native ISV resource) -------------------
# Provisioned through the first-party AzAPI provider as an Azure resource
# (Neon.Postgres/organizations) so it is billed on the Azure invoice and managed
# in the Azure portal, while keeping Neon's scale-to-zero free tier (~$0 idle).
#
# The organization embeds a single project -> branch -> role -> database and a
# read_write endpoint. The autoscaling floor of 1 CU (the min the Azure resource
# accepts as an int) with scale-to-zero suspension keeps single-user cost at ~$0.
#
# marketplaceDetails.offerDetails identifies the Neon SaaS offer that must be
# subscribed to ONCE in Azure Marketplace before apply (registers the
# Neon.Postgres RP on the subscription). The offer/plan/publisher IDs are inputs
# because they are offer-version specific — VERIFY them against the current
# "Neon Serverless Postgres" offer (docs/AZURE_DEPLOYMENT_DB.md) before apply.
resource "azapi_resource" "neon" {
  type      = "Neon.Postgres/organizations@2025-03-01"
  name      = local.name_prefix
  parent_id = azurerm_resource_group.main.id
  location  = azurerm_resource_group.main.location
  tags      = local.tags

  body = {
    properties = {
      companyDetails = {
        companyName = var.neon_company_name
        country     = var.neon_company_country
      }

      marketplaceDetails = {
        offerDetails = {
          offerId     = var.neon_offer_id
          planId      = var.neon_plan_id
          publisherId = var.neon_publisher_id
        }
        subscriptionStatus = "Subscribed"
      }

      userDetails = {
        emailAddress = var.neon_user_email
        firstName    = var.neon_user_first_name
        lastName     = var.neon_user_last_name
      }

      # Single project -> branch -> role -> database, scale-to-zero endpoint.
      projectProperties = {
        regionId = var.neon_region_id
        defaultEndpointSettings = {
          autoscalingLimitMinCu = 1
          autoscalingLimitMaxCu = 1
        }
        branch = {
          databases = [
            {
              databaseName = "budget"
              ownerName    = "budget_app"
            }
          ]
          roles = [
            {
              roleName = "budget_app"
            }
          ]
        }
      }
    }
  }

  # The role password / connection URI is NOT surfaced as a stable Terraform
  # attribute by the Azure Native resource; it is retrieved post-provision (see
  # below + docs/AZURE_DEPLOYMENT_DB.md). Keep the whole body change-tolerant so
  # apply does not churn on server-populated fields.
  schema_validation_enabled = false
  ignore_missing_property   = true
}

# ---- Neon connection URI -> Key Vault secret --------------------------------
# Unlike the previous community-provider path, the Azure Native Neon resource
# does not expose the role password as a Terraform output, so the URL cannot be
# assembled in HCL. It is retrieved ONCE after the org/project exists:
#
#   az neon postgres project get-connection-uri \
#     --resource-group <rg> --organization-name <org> \
#     --project-id <id> --database-name budget --role-name budget_app
#
# and supplied as var.database_url (sensitive, no default) on a second apply, or
# set directly in Key Vault. This matches the "Terraform writes resources, Zach
# supplies secrets at deploy" contract (SPEC.md §12). The Container App reads it
# only from Key Vault; the URL never lives in app config, the image, or git.

resource "azurerm_key_vault_secret" "database_url" {
  count        = var.database_url != "" ? 1 : 0
  name         = "database-url"
  value        = var.database_url
  key_vault_id = azurerm_key_vault.main.id

  depends_on = [azurerm_role_assignment.deployer_kv_admin]
}

resource "azurerm_key_vault_secret" "plaid_client_id" {
  count        = var.plaid_client_id != "" ? 1 : 0
  name         = "plaid-client-id"
  value        = var.plaid_client_id
  key_vault_id = azurerm_key_vault.main.id

  depends_on = [azurerm_role_assignment.deployer_kv_admin]
}

resource "azurerm_key_vault_secret" "plaid_secret" {
  count        = var.plaid_secret != "" ? 1 : 0
  name         = "plaid-secret"
  value        = var.plaid_secret
  key_vault_id = azurerm_key_vault.main.id

  depends_on = [azurerm_role_assignment.deployer_kv_admin]
}

resource "azurerm_key_vault_secret" "app_auth_secret" {
  count        = var.app_auth_secret != "" ? 1 : 0
  name         = "app-auth-secret"
  value        = var.app_auth_secret
  key_vault_id = azurerm_key_vault.main.id

  depends_on = [azurerm_role_assignment.deployer_kv_admin]
}

# ---- Container Apps environment ---------------------------------------------

resource "azurerm_container_app_environment" "main" {
  name                       = "${local.name_prefix}-cae"
  resource_group_name        = azurerm_resource_group.main.name
  location                   = azurerm_resource_group.main.location
  log_analytics_workspace_id = azurerm_log_analytics_workspace.main.id
  tags                       = local.tags
}

# ---- Container App (scale-to-zero monolith) ---------------------------------
# min_replicas = 0 is the scale-to-zero behavior the lazy-init design relies on
# (SPEC.md §4.6 / BUDGET-IDEMPOTENT-MONTH-INIT-1). The image is pulled from
# GHCR; the Neon URL is injected as a Key Vault secret reference, resolved by
# the managed identity.

resource "azurerm_container_app" "main" {
  name                         = "${local.name_prefix}-app"
  resource_group_name          = azurerm_resource_group.main.name
  container_app_environment_id = azurerm_container_app_environment.main.id
  revision_mode                = "Single"
  tags                         = local.tags

  identity {
    type         = "UserAssigned"
    identity_ids = [azurerm_user_assigned_identity.app.id]
  }

  # GHCR pull credential. The token is a secret value; only the reference name
  # is used in the registry block.
  dynamic "registry" {
    for_each = var.ghcr_pull_token != "" ? [1] : []
    content {
      server               = "ghcr.io"
      username             = var.ghcr_username
      password_secret_name = "ghcr-pull-token"
    }
  }

  dynamic "secret" {
    for_each = var.ghcr_pull_token != "" ? [1] : []
    content {
      name  = "ghcr-pull-token"
      value = var.ghcr_pull_token
    }
  }

  # Key Vault secret reference: Key Vault -> Container App secret -> env var.
  # Present only once the connection URI has been supplied (var.database_url),
  # so the FIRST apply can create the Neon org before the URI exists (two-phase
  # deploy, docs/AZURE_DEPLOYMENT_DB.md). The paired DATABASE_URL env is likewise
  # conditional so the app config never references a missing secret.
  dynamic "secret" {
    for_each = var.database_url != "" ? [1] : []
    content {
      name                = "database-url"
      key_vault_secret_id = azurerm_key_vault_secret.database_url[0].versionless_id
      identity            = azurerm_user_assigned_identity.app.id
    }
  }

  ingress {
    external_enabled = true
    target_port      = var.container_target_port
    transport        = "auto"

    traffic_weight {
      latest_revision = true
      percentage      = 100
    }
  }

  template {
    min_replicas = 0 # scale-to-zero (SPEC.md §8)
    max_replicas = 1 # single-user app

    container {
      name   = var.project
      image  = var.container_image
      cpu    = var.container_cpu
      memory = var.container_memory

      # DATABASE_URL comes from the Key Vault secret reference above, once the
      # connection URI has been supplied (var.database_url). Conditional to match
      # the two-phase deploy — the container secret only exists in phase two.
      dynamic "env" {
        for_each = var.database_url != "" ? [1] : []
        content {
          name        = "DATABASE_URL"
          secret_name = "database-url"
        }
      }

      env {
        name  = "TZ"
        value = "America/New_York" # D2 home TZ for month membership
      }

      env {
        name  = "KEY_VAULT_URL"
        value = azurerm_key_vault.main.vault_uri
      }
    }
  }

  depends_on = [
    azurerm_role_assignment.app_kv_reader,
  ]
}
