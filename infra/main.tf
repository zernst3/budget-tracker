###############################################################################
# Core infrastructure for the budget tracker (SPEC.md §8), Agora infra pattern
# shrunk to a single-user app:
#
#   Neon Postgres (Free plan, AWS us-east-1), project lingering-snow-93393908,
#   created with the Neon CLI outside Terraform. Neon's Azure Native
#   integration (Neon.Postgres/organizations) was retired in March 2026, so it
#   is no longer provisioned here (docs/AZURE_CONSOLIDATION.md).
#       |
#       v  connection URIs stored once, out of band, as Key Vault secrets
#   Azure Key Vault  database-url (pooled, for the app)
#                    database-url-direct (for scripts/transfer-db.sh)
#       |
#       v  secret reference (Key Vault -> Container App secret)
#   Azure Container App  (scale-to-zero monolith, image from GHCR)
#
#   + Log Analytics (free tier) -> Container Apps environment
#   + User-assigned managed identity with Key Vault access (Get/List secrets)
#
# No secret values are committed or held in Terraform state: the database URL
# and Plaid credentials are written to Key Vault out of band, and the Container
# App references each by its vault URI.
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

# ---- Database URL (Key Vault, set out of band) ------------------------------
# The Neon CLI wrote the URIs to the vault (docs/DEPLOYMENT.md), so Terraform
# never sees or stores them. The Container App points at the secret by its
# versionless URI and always resolves the latest version.
locals {
  database_url_secret_id    = "${azurerm_key_vault.main.vault_uri}secrets/database-url"
  plaid_client_id_secret_id = "${azurerm_key_vault.main.vault_uri}secrets/plaid-client-id"
  plaid_secret_secret_id    = "${azurerm_key_vault.main.vault_uri}secrets/plaid-secret"
}

# ---- Container Apps environment ---------------------------------------------

resource "azurerm_container_app_environment" "main" {
  name                       = "${local.name_prefix}-cae"
  resource_group_name        = azurerm_resource_group.main.name
  location                   = azurerm_resource_group.main.location
  log_analytics_workspace_id = azurerm_log_analytics_workspace.main.id
  tags                       = local.tags

  # Azure gave this environment the built-in Consumption workload profile.
  # Declared here so Terraform stops planning to remove it from the live app.
  workload_profile {
    name                  = "Consumption"
    workload_profile_type = "Consumption"
  }
}

# ---- Container App (one always-on replica) -----------------------------------
# One replica stays up (owner decision 2026-12-10): Mailgun gives a forwarded
# Amazon email about 10 seconds to be accepted, and a cold start from zero can
# take longer. Month init is still lazy (SPEC.md §4.6 /
# BUDGET-IDEMPOTENT-MONTH-INIT-1); it never depended on scaling to zero.
# The idle replica must not keep Neon awake (Free: compute sleeps after 5
# idle minutes; 100 CU-hours a month, then suspended until the next month), so
# nothing touches the database unless a request does: the auto-backup timer is
# off (BACKUP_INTERVAL_SECS = 0 below; it wrote to the container's own disk,
# which is wiped on restart) and idle pool connections close after 60 seconds
# (crates/budget-ui/src/server.rs). The image is pulled from
# GHCR; the database URL is injected as a Key Vault secret reference, resolved
# by the managed identity.

resource "azurerm_container_app" "main" {
  name                         = "${local.name_prefix}-app"
  resource_group_name          = azurerm_resource_group.main.name
  container_app_environment_id = azurerm_container_app_environment.main.id
  revision_mode                = "Single"
  workload_profile_name        = "Consumption"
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
  # The database-url secret must exist before this app is created
  # (docs/DEPLOYMENT.md); a missing secret fails the revision, never the data.
  secret {
    name                = "database-url"
    key_vault_secret_id = local.database_url_secret_id
    identity            = azurerm_user_assigned_identity.app.id
  }

  # Plaid credentials, by vault URI, once var.plaid_enabled says they exist.
  dynamic "secret" {
    for_each = var.plaid_enabled ? {
      "plaid-client-id" = local.plaid_client_id_secret_id
      "plaid-secret"    = local.plaid_secret_secret_id
    } : {}
    content {
      name                = secret.key
      key_vault_secret_id = secret.value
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
    min_replicas = 1 # always on, for Mailgun's ~10 s delivery limit (see above)
    max_replicas = 1 # single-user app

    container {
      name   = var.project
      image  = var.container_image
      cpu    = var.container_cpu
      memory = var.container_memory

      # DATABASE_URL comes from the Key Vault secret reference above.
      env {
        name        = "DATABASE_URL"
        secret_name = "database-url"
      }

      # The app's Key Vault client must name the USER-assigned identity: without
      # its client id the credential asks for a system-assigned identity, which
      # this app does not have, and every vault read fails
      # (crates/budget-infrastructure/src/auth/key_vault.rs).
      env {
        name  = "AZURE_CLIENT_ID"
        value = azurerm_user_assigned_identity.app.client_id
      }

      env {
        name  = "TZ"
        value = "America/New_York" # D2 home TZ for month membership
      }

      # No auto-backup timer in the cloud: its 5-minute database check would
      # keep Neon awake around the clock under the always-on replica, and its
      # dumps landed on the container's ephemeral disk anyway. Back up with
      # pg_dump (or "Back up now" on /account) instead.
      env {
        name  = "BACKUP_INTERVAL_SECS"
        value = "0"
      }

      env {
        name  = "KEY_VAULT_URL"
        value = azurerm_key_vault.main.vault_uri
      }

      # Single-user binding and sign-in. Passkeys are bound to the RP ID, so
      # it is the custom domain from the first deploy, never the default
      # *.azurecontainerapps.io name (that would orphan every passkey later).
      env {
        name  = "BUDGET_USER_EMAIL"
        value = var.budget_user_email
      }

      # Two-step sign-in: each code is emailed from budget@<MAILGUN_DOMAIN> to
      # the one address picked at sign-in. The API key (mailgun-api-key) lives
      # in the shared vault (shared-infra repo), which the app identity can read.
      env {
        name  = "LOGIN_CODE_EMAILS"
        value = join(",", var.login_code_emails)
      }

      env {
        name  = "MAILGUN_DOMAIN"
        value = var.mailgun_domain
      }

      env {
        name  = "MAILGUN_KEY_VAULT_URL"
        value = var.mailgun_key_vault_url
      }

      env {
        name  = "WEBAUTHN_RP_ID"
        value = var.custom_domain
      }

      env {
        name  = "WEBAUTHN_RP_ORIGIN"
        value = "https://${var.custom_domain}"
      }

      env {
        name  = "PLAID_ENV"
        value = var.plaid_environment
      }

      dynamic "env" {
        for_each = var.plaid_token_refs != "" ? [var.plaid_token_refs] : []
        content {
          name  = "PLAID_TOKEN_REFS"
          value = env.value
        }
      }

      dynamic "env" {
        for_each = var.plaid_enabled ? {
          PLAID_CLIENT_ID = "plaid-client-id"
          PLAID_SECRET    = "plaid-secret"
        } : {}
        content {
          name        = env.key
          secret_name = env.value
        }
      }

      # Forwarded Amazon emails (docs/AMAZON_EMAIL_INGEST.md): set only when
      # configured, so an empty value leaves the route unmounted.
      dynamic "env" {
        for_each = {
          for k, v in {
            AMAZON_EMAIL_FORWARDER  = var.amazon_email_forwarder
            AMAZON_EMAIL_ACCOUNT_ID = var.amazon_email_account_id
          } : k => v if v != ""
        }
        content {
          name  = env.key
          value = env.value
        }
      }

      dynamic "env" {
        for_each = var.gemini_model_ids != "" ? [var.gemini_model_ids] : []
        content {
          name  = "GEMINI_MODEL_IDS"
          value = env.value
        }
      }
    }
  }

  # CI deploys new images (`az containerapp update --image`); Terraform owns
  # everything else and must not roll the image back.
  lifecycle {
    ignore_changes = [template[0].container[0].image]
  }

  depends_on = [
    azurerm_role_assignment.app_kv_reader,
  ]
}

# ---- Custom domain + free managed certificate ---------------------------------
# Runs once DNS exists (var.custom_domain_dns_ready). Azure first verifies the
# asuid TXT record (hostname add), then issues a managed certificate by CNAME
# validation and binds it with SNI (hostname bind), the same two commands
# rust-portfolio and itinerary-app were bound with. In azurerm the managed
# certificate depends on the domain, and the domain's binding would depend on
# the certificate, a cycle; the CLI does both in one step. The bound domain
# shows up as the app's computed ingress.custom_domain, so plans stay clean.
resource "terraform_data" "custom_domain" {
  count = var.custom_domain_dns_ready ? 1 : 0

  triggers_replace = [azurerm_container_app.main.id, var.custom_domain]

  provisioner "local-exec" {
    command     = <<-EOT
      set -euo pipefail
      az containerapp hostname add \
        --resource-group '${azurerm_resource_group.main.name}' \
        --name '${azurerm_container_app.main.name}' \
        --hostname '${var.custom_domain}'
      az containerapp hostname bind \
        --resource-group '${azurerm_resource_group.main.name}' \
        --name '${azurerm_container_app.main.name}' \
        --environment '${azurerm_container_app_environment.main.name}' \
        --hostname '${var.custom_domain}' \
        --validation-method CNAME
    EOT
    interpreter = ["/bin/bash", "-c"]
  }
}
