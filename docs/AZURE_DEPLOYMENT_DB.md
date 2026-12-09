> **Retired (2026-12-09).** Microsoft retired the Neon Azure Native Integration on
> March 13, 2026, and Neon deprecated its Azure regions on April 7, 2026, so the
> `azapi_resource.neon` path below can no longer be created. The database host is
> being re-decided; see `docs/AZURE_CONSOLIDATION.md` and `docs/DEPLOYMENT.md`.
> This page is kept for history only.

# Database deployment — Neon Serverless Postgres as an Azure Native resource

The database is **Neon Serverless Postgres provisioned as an Azure Native ISV
resource** (`Neon.Postgres/organizations`), not the third-party `kislerdm/neon`
Terraform provider it used to be. This keeps the database **billed on the Azure
invoice and managed in the Azure portal** ("entirely in Azure") while preserving
Neon's **scale-to-zero free tier (~$0 idle)**.

Terraform manages the resource (`infra/main.tf`, `azapi_resource.neon`); Terraform
does **not** manage the connection secret's value — Neon on Azure does not expose
the role password as a Terraform attribute, so the connection URI is retrieved
once, post-provision, and supplied back. This matches the project's standing
"Terraform writes resources, Zach supplies secrets at deploy" contract (SPEC §12).

## One-time prerequisite: subscribe to the Neon Marketplace offer

Before the first `terraform apply`, subscribe to the **Neon Serverless Postgres**
SaaS offer once in Azure Marketplace. This registers the `Neon.Postgres` resource
provider on the subscription and is what the `marketplaceDetails.offerDetails`
block in Terraform refers to.

Then **verify the offer identifiers** against the live offer page and set them in
your `*.tfvars` if they differ from the defaults in `infra/variables.tf`:

- `neon_offer_id`
- `neon_plan_id` (the **free** plan)
- `neon_publisher_id`

The defaults are best-known values and are offer-version specific; a mismatch
fails the apply with a Marketplace error, not silently. Retrieve current values
from the offer's "Plans" tab in the portal, or:

```bash
az term list --query "[?contains(productDisplayName, 'Neon')]" -o table
```

## Two-phase apply

The org/project must exist before a connection URI exists, so the first apply
runs without `database_url` and the Container App comes up without a DB env; the
second apply wires the retrieved URI through Key Vault.

**Phase 1 — create the Neon org + project (+ the rest of the stack):**

```bash
cd infra
terraform apply   # database_url is "" → no Key Vault DB secret, no DATABASE_URL env yet
```

**Retrieve the connection URI:**

```bash
az neon postgres project get-connection-uri \
  --resource-group   "$(terraform output -raw resource_group_name)" \
  --organization-name "$(terraform output -raw neon_organization_name)" \
  --database-name budget \
  --role-name     budget_app
# (add --project-id / --endpoint-id if prompted; list them with
#  `az neon postgres project list` / `... endpoint list`)
```

**Phase 2 — supply the URI so it lands in Key Vault and the app env:**

```bash
terraform apply -var "database_url=postgresql://budget_app:<pw>@<host>/budget?sslmode=require"
# or export TF_VAR_database_url=... ; or set the `database-url` Key Vault secret directly
```

After phase 2 the Container App has `DATABASE_URL` sourced from the
`database-url` Key Vault secret via the managed identity, exactly as before.

## Cost

Neon's free tier is **~$0/mo idle** (scale-to-zero; 0.5 GB storage; autoscale to
2 CU), which is ample for this single-user app. The Terraform floor is 1 CU
(the minimum the Azure resource accepts as an int) with scale-to-zero
suspension. If usage ever exceeds the free tier, upgrade the Marketplace plan;
no Terraform topology change is required.

## Rollback / notes

- The old `kislerdm/neon` provider, `neon_api_key`, and `neon_role_password`
  variables were removed. Auth to Neon is now the Azure subscription itself.
- `.terraform.lock.hcl` now pins `Azure/azapi` instead of `kislerdm/neon`.
- App code is unchanged — it reads a standard `DATABASE_URL`; the migration is
  Terraform-only.
