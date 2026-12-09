# Azure consolidation: rust-portfolio, itinerary-app, budget-tracker

> **Decided 2026-12-09:** no shared infrastructure repo; budget-tracker's database is Neon's Free plan (project `lingering-snow-93393908`, AWS us-east-1); rust-portfolio was resized to 0.25 vCPU / 0.5 GiB, still always on (applied the same day). Still open: shared remote Terraform state and one GitHub OIDC app.

Investigated 2026-12-09. The question: would one shared infrastructure repo, with shared compute and a shared database, cost less than each repo provisioning its own?

**Short answer: consolidation itself saves about $0/month.** Azure already shares, or doesn't charge for, the pieces that would be merged. The real money is in two settings and one database choice, and none of them needs a shared repo.

## What runs today

| | rust-portfolio | itinerary-app | budget-tracker |
|---|---|---|---|
| Compute | Container App, 0.5 vCPU / 1 GiB, **always on** (min 1) | Container App, 0.25 vCPU / 0.5 GiB, **always on** (min 1) | not deployed (planned: 0.25 / 0.5 GiB, scale to zero) |
| Environment | own, Consumption only | own, Consumption only | planned own |
| Database | none | JSON file on Azure Files (1 GiB share) | local Docker Postgres 16 (9.3 MB) |
| Key Vault | own (1 secret) | own (7-8 secrets) | own, already created (purge protection on) |
| Logs | own Log Analytics | own Log Analytics | planned own |
| Registry | GHCR (public) | GHCR | GHCR |
| Terraform state | local file | local file | local file |
| CI login to Azure | OIDC | OIDC | was a stored credential, now OIDC |
| Region | eastus | eastus | eastus |

MyPortfolioSite and MyPortfolioSiteFunctions are not on Azure (Netlify and an AWS Lambda). rust-portfolio replaced them. Whether they still serve traffic, and cost anything, cannot be told from the repos.

## Prices used (Microsoft retail price API, East US, 2026-12-09)

| Meter | Price |
|---|---|
| Container Apps vCPU, active / idle | $0.000024 / $0.000003 per vCPU-second |
| Container Apps memory, active and idle | $0.000003 per GiB-second |
| Container Apps free grant (per subscription, per month) | 180,000 vCPU-s, 360,000 GiB-s, 2M requests |
| Consumption-only environment | no charge (the $0.10/h fee is for workload-profile environments) |
| Postgres Flexible Server B1ms | $0.017/h, about $12.41/month, plus storage (about $3.68 for 32 GB, third-party figure) |
| VM B2ats v2 (2 vCPU, 1 GiB) | $0.0094/h, about $6.86/month, plus disk and public IP |
| Key Vault Standard | $0.03 per 10,000 operations (no per-vault fee) |
| Log Analytics | first 5 GB/month free per billing account, then $2.30/GB |

A month is 2,628,000 seconds. An always-on replica that sits idle costs (vCPU × $0.000003 + GiB × $0.000003) per second.

## Where the money goes

| Item | Monthly |
|---|---|
| rust-portfolio, 0.5 vCPU / 1 GiB, always on | about $11.83 |
| itinerary-app, 0.25 vCPU / 0.5 GiB, always on | about $5.91 |
| Free grant (shared by all apps in the subscription) | about -$1.60 to -$5.40 |
| Key Vaults, logs, the 1 GiB file share | cents |
| **Today, roughly** | **$12-16** |

(itinerary-app's docs estimate $3-5 for itself; with memory billed at the rate above it is about $5.91.)

## What consolidation would save

- **One Container Apps environment instead of three:** $0. Consumption-only environments are free, and the free grant is per subscription already. Moving an existing app to another environment means recreating its Container App and rebinding its custom domain.
- **One Key Vault instead of three:** $0. Billed per operation, not per vault. budget-tracker's vault has purge protection, so deleting it reserves its name for 90 days.
- **One Log Analytics workspace:** $0. The 5 GB free allowance is per billing account, already shared.
- **One shared Postgres server:** costs money, not saves it. Only budget-tracker uses Postgres. A shared Azure server would add about $16/month that nothing else needs.
- **One small VM for all three apps plus Postgres:** about $6.86 + $2.66 disk + about $3.65 public IP ≈ $13/month. That is no cheaper than today, with 1 GiB of RAM for three servers and a database, and you take on OS patching, TLS certificates and backups yourself.

## The levers that do save money

1. **Right-size rust-portfolio to 0.25 vCPU / 0.5 GiB:** saves about $5.91/month, stays always on, no cold start. itinerary-app already runs the same kind of Rust server in that size.
2. **Let rust-portfolio scale to zero:** saves about another $5.91/month, but the first visitor after a quiet spell waits a few seconds while a replica starts. Its `main.tf` keeps it warm on purpose, "no cold start for recruiters". Your call.
3. **Keep itinerary-app always on:** Mailgun's 10-second webhook timeout is why it is warm (`docs/MAILGUN_COLDSTART_HANDOFF.md`). That document's free Cloudflare Worker alternative would save about $5.91/month at the cost of another moving part.
4. **budget-tracker scales to zero:** you are its only user, so it costs only while you use it, about $1-2/month.
5. **budget-tracker's database:** see below. This is the biggest single choice: $0 or about $16/month.

## budget-tracker's database: the planned option is gone

The Terraform in `infra/main.tf` provisions Neon through its Azure Native Integration. **Microsoft retired that integration on March 13, 2026, and Neon deprecated its Azure regions on April 7, 2026.** That resource cannot be created. The two realistic options:

| | Neon, signed up directly (AWS us-east) | Azure Postgres Flexible Server B1ms |
|---|---|---|
| Cost | $0 on the Free plan: 1 GB storage per project (the database is 9.3 MB), 100 compute-hours per month, scales to zero after 5 minutes idle | about $16/month (compute $12.41 + storage); stopping it pauses compute, but Azure restarts it after 7 days |
| Where | AWS us-east, a few milliseconds from Azure eastus, over TLS on the internet | inside Azure, same region |
| Cold start | the first query after 5 idle minutes waits for the database to wake | none |
| Risk | vendor terms can change (the Azure exit shows it happens); free compute is suspended, not billed, if you exceed it | Azure-managed backups and point-in-time restore |
| Terraform | Neon's own provider or one manual sign-up; the URL goes in Key Vault either way | `azurerm_postgresql_flexible_server` |

Either way, `scripts/transfer-db.sh` copies the data, and `scripts/backup.sh` can keep a nightly `pg_dump` of the cloud database on your Drive.

## Recommendation

1. **Don't move the three apps into one infrastructure repo.** It saves nothing, couples three independent deploys to one `terraform apply`, and costs a migration of live resources (state moves, a domain rebind each).
2. **Do take the shared things that save effort, not money**, if you want them: one remote Terraform state storage account (pennies a month), so state stops living in local files on one laptop; and one Entra app for GitHub OIDC, with a federated credential per repo. That can live in a small `personal-platform` repo, or be added to rust-portfolio's Terraform.
3. **Right-size rust-portfolio to 0.25 vCPU / 0.5 GiB** (about $5.91/month).
4. **Host budget-tracker's database on Neon's Free plan directly**, keeping a nightly `pg_dump` backup. Choose Azure Postgres instead if you would rather pay about $16/month for Azure-managed backups and no cold start.
5. Deploy budget-tracker into its own resource group and scale-to-zero Container App, as `infra/` already lays out. Rough total afterwards: **about $8-12/month for all three apps**, down from about $12-16 for two today.

Sources: Microsoft retail price API (`prices.azure.com/api/retail/prices`); [Azure Container Apps billing](https://learn.microsoft.com/en-us/azure/container-apps/billing); [Neon Azure Native Integration retirement](https://github.com/azure/azure-sdk-for-js/issues/37613); [Neon Azure regions deprecation](https://neon.com/docs/import/azure-regions-deprecation); [Neon Free plan limits](https://neon.com/faqs/free-plan-limits-and-quotas); [Postgres flexible server stop/start](https://learn.microsoft.com/en-us/azure/postgresql/flexible-server/how-to-stop-start-server-portal); [B1ms storage example](https://www.bytebase.com/dbcost/azure-flexible/instance/B1ms/).
