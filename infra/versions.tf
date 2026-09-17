###############################################################################
# Terraform + provider version constraints, and the remote-state backend stub.
#
# Single source of truth for the whole stack (SPEC.md §8): the Container Apps
# environment + app, Key Vault, Log Analytics, the managed identity, and the
# Neon Serverless Postgres organization/project — the LATTER now provisioned as
# an Azure Native ISV resource (Neon.Postgres/*) through the first-party AzAPI
# provider, NOT the third-party kislerdm/neon provider. This keeps the database
# billed on the Azure invoice and managed in the Azure portal ("entirely in
# Azure") while preserving Neon's scale-to-zero / free tier (~$0 idle).
#
# No secret VALUES live in this config. Every secret is a variable
# (see variables.tf) sourced at apply time from a .tfvars file or TF_VAR_*
# environment variables. Zach provisions the accounts and supplies the values;
# the routine writes only the code (SPEC.md §12, Phase-2 build setup).
#
# One-time prerequisite (manual, portal): the Neon "Serverless Postgres" SaaS
# offer must be subscribed to once in Azure Marketplace so the
# Neon.Postgres resource provider is available on the subscription. See
# docs/AZURE_DEPLOYMENT_DB.md for the offer/plan IDs and the connection-URI
# retrieval step.
###############################################################################

terraform {
  required_version = ">= 1.9.0"

  required_providers {
    azurerm = {
      source  = "hashicorp/azurerm"
      version = "~> 4.0"
    }
    # First-party Azure provider for typed access to any ARM resource, used here
    # for the Azure Native Neon resource type (Neon.Postgres/organizations).
    # https://registry.terraform.io/providers/Azure/azapi/latest
    azapi = {
      source  = "Azure/azapi"
      version = "~> 2.0"
    }
    github = {
      source  = "integrations/github"
      version = "~> 6.0"
    }
  }

  # Remote-state backend stub. Uncomment and fill in once the state storage
  # account exists (Zach provisions it during the first interactive deploy).
  # Until then, Terraform uses local state. State is NOT committed (.gitignore
  # excludes *.tfstate). The backend block cannot reference variables, so these
  # values are supplied via `terraform init -backend-config=...` or filled in
  # directly when the storage account is created.
  #
  # backend "azurerm" {
  #   resource_group_name  = "budget-tracker-tfstate-rg"
  #   storage_account_name = "budgettrackertfstate"
  #   container_name       = "tfstate"
  #   key                  = "budget-tracker.tfstate"
  # }
}

provider "azurerm" {
  features {}

  subscription_id = var.azure_subscription_id
  tenant_id       = var.azure_tenant_id
}

provider "azapi" {
  subscription_id = var.azure_subscription_id
  tenant_id       = var.azure_tenant_id
}

provider "github" {
  # GITHUB_TOKEN env var or token = var.github_token.
  token = var.github_token
  owner = var.github_owner
}
