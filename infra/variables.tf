###############################################################################
# Input variables. SECRETS HAVE NO DEFAULTS and NO VALUES committed here —
# they are supplied at apply time (TF_VAR_* env vars or an untracked
# *.tfvars file; .gitignore excludes *.tfvars). Non-secret naming/sizing
# knobs carry sensible defaults.
###############################################################################

# ---- Project / naming -------------------------------------------------------

variable "project" {
  description = "Project name prefix used in all resource names."
  type        = string
  default     = "budget-tracker"
}

variable "environment" {
  description = "Deployment environment (e.g. prod). Single-user app, one env."
  type        = string
  default     = "prod"
}

variable "location" {
  description = "Azure region for the Azure-managed resources (RG, Key Vault, Container App, Log Analytics)."
  type        = string
  default     = "eastus"
}

# ---- Azure auth (secrets: no defaults) --------------------------------------

variable "azure_subscription_id" {
  description = "Azure subscription ID."
  type        = string
}

variable "azure_tenant_id" {
  description = "Azure AD tenant ID."
  type        = string
}

# ---- Application image / container -------------------------------------------

variable "container_image" {
  description = "Fully-qualified GHCR image reference for the monolith (e.g. ghcr.io/zernst3/budget-tracker:latest). The CI workflow builds + pushes this."
  type        = string
  default     = "ghcr.io/zernst3/budget-tracker:latest"
}

variable "ghcr_username" {
  description = "GHCR username (usually the GitHub owner) for the Container App registry pull credential."
  type        = string
  default     = "zernst3"
}

variable "ghcr_pull_token" {
  description = "GHCR pull token (PAT with read:packages) for the Container App to pull the private image. Secret: no default."
  type        = string
  sensitive   = true
  default     = ""
}

variable "container_cpu" {
  description = "vCPU per replica. 0.25 is the smallest Consumption-plan size."
  type        = number
  default     = 0.25
}

variable "container_memory" {
  description = "Memory per replica. Must pair with container_cpu per Container Apps allowed combos."
  type        = string
  default     = "0.5Gi"
}

variable "container_target_port" {
  description = "Port the monolith listens on inside the container."
  type        = number
  default     = 8080
}

# ---- Application secrets (no defaults) ---------------------------------------
# These are written into Key Vault and referenced by the Container App. The
# Plaid access token itself is NOT here — it is exchanged at runtime and stored
# as a Key Vault secret reference by the app (BUDGET-PLAID-TOKEN-VAULT-1).

variable "plaid_environment" {
  description = "Plaid environment (sandbox | development | production)."
  type        = string
  default     = "sandbox"
}

# ---- Log Analytics ----------------------------------------------------------

variable "log_retention_days" {
  description = "Log Analytics retention. Keep low; stay under the 5 GB/mo free tier (SPEC.md §8)."
  type        = number
  default     = 30
}

# ---- App identity and domain ------------------------------------------------

variable "budget_user_email" {
  description = "The single user's email (BUDGET_USER_EMAIL); must match the account in the database. Set in terraform.tfvars (gitignored)."
  type        = string
}

variable "login_code_emails" {
  description = "Mailboxes a sign-in code may go to (LOGIN_CODE_EMAILS); you pick one at each sign-in. Set in terraform.tfvars (gitignored). Required: the emailed code is the only second sign-in step, and the app refuses to start without it."
  type        = list(string)

  validation {
    condition     = length(var.login_code_emails) > 0
    error_message = "Set at least one address in login_code_emails."
  }
}

variable "mailgun_domain" {
  description = "Mailgun sending domain for sign-in codes (MAILGUN_DOMAIN); they come from budget@<domain>. Its API key is the Key Vault secret mailgun-api-key."
  type        = string
  default     = "mg.zachary-ernst.dev"
}

variable "mailgun_key_vault_url" {
  description = "Vault holding the mailgun-api-key secret (MAILGUN_KEY_VAULT_URL): the shared vault from the shared-infra repo (its vault_uri output), which grants this app's identity Key Vault Secrets User. Rotating the key there covers every app."
  type        = string
  default     = "https://kvsharedupp3t9.vault.azure.net/"
}

variable "amazon_email_forwarder" {
  description = "The owner's Gmail address that forwards Amazon's order emails (AMAZON_EMAIL_FORWARDER, docs/AMAZON_EMAIL_INGEST.md). Empty leaves POST /api/ingest/amazon unmounted. The Mailgun webhook signing key is the secret mailgun-webhook-signing-key in mailgun_key_vault_url. Set in terraform.tfvars (gitignored)."
  type        = string
  default     = ""
}

variable "amazon_email_account_id" {
  description = "Optional ledger account id (UUID) of the Amazon Store Card; email rows land on it (AMAZON_EMAIL_ACCOUNT_ID). Empty: rows carry no account."
  type        = string
  default     = ""
}

variable "custom_domain" {
  description = "Public host name. Passkeys (WebAuthn RP ID) and cookies are bound to it, so it must not change once passkeys exist."
  type        = string
  default     = "budget.zachary-ernst.dev"
}

variable "custom_domain_dns_ready" {
  description = <<-EOT
    Set to true only after both DNS records exist (outputs dns_records):
    the CNAME to the app's FQDN and the asuid TXT verification record. Azure
    refuses to add the host name, and the free managed certificate cannot be
    issued, before they resolve.
  EOT
  type        = bool
  default     = false
}

# ---- Plaid -------------------------------------------------------------------
# Plaid's client id and secret live in Key Vault as plaid-client-id and
# plaid-secret, written there out of band (docs/DEPLOYMENT.md), never through
# Terraform, so they never enter state. The access tokens are separate vault
# secrets named by plaid_token_refs (docs/PLAID_TOKEN_RUNBOOK.md).

variable "plaid_enabled" {
  description = "Wire PLAID_CLIENT_ID / PLAID_SECRET from Key Vault. Turn on only after both secrets exist in the vault; a reference to a missing secret fails the revision."
  type        = bool
  default     = false
}

variable "plaid_token_refs" {
  description = "PLAID_TOKEN_REFS: comma-separated slug:product:vault-secret-name entries (names only, no tokens). Empty until Items are linked."
  type        = string
  default     = ""
}

# ---- AI ------------------------------------------------------------------------
# AI_MODE is left unset: the production path reads gemini-api-key and
# finnhub-api-key from Key Vault when a feature needs them.

variable "gemini_model_ids" {
  description = "Optional GEMINI_MODEL_IDS override; empty uses the app's built-in allow-list."
  type        = string
  default     = ""
}
